//! The adapter between the engine and the rest: the only module that calls `cfork_core::Engine`.
//!
//! Adds what the engine leaves to its host: durability, large and binary files, the executable
//! bit, and which edits have landed in Git.

use crate::relay::CFORK;
use crate::repo::Repo;
use crate::store::{BaseFile, Entry, Meta, Store};
use crate::util;
use anyhow::{Context, Result, anyhow, bail};
use cfork_core::{
    Actor, At, AuditIssue, Clash, Edit, Engine, Event, FileId, Id, Kind, Role, Target, View, Why,
};
use serde::{Deserialize, Serialize};
use std::cell::RefCell;
use std::collections::{BTreeMap, BTreeSet, HashMap, HashSet, VecDeque};
use std::panic::{AssertUnwindSafe, catch_unwind};

/// The engine keeps every line in memory and diffs by line, which suits neither binary nor very
/// large files. It gets a stand-in with their hash instead and treats them as a whole.
pub(crate) const STAND_IN: &[u8] = b"\0cfork:";
const MAX_TEXT: usize = 1 << 20;

pub struct Model {
    engine: Engine,
    pub store: Store,
    meta: Vec<Meta>,
    calls: HashSet<String>,
    first: Id,
    pub head: Option<String>,
    pub landed: BTreeSet<Id>,
    /// The edits of each, by who wrote them.
    branches: BTreeMap<String, BTreeSet<Id>>,
    /// Edits that were handed over, and whose work they are now.
    given: BTreeMap<Id, String>,
    exec: HashMap<FileId, bool>,
    /// Hash of each base file, by file number. Files without edits are still that, in every view,
    /// and asking the engine for thousands of them takes seconds.
    base: Vec<String>,
    edited: HashSet<FileId>,
    /// The last files written that merged never had in that form: path, copy, bytes.
    raw: VecDeque<(String, At, Vec<u8>)>,
    /// Where each file of merged is, at a position. Asked for every edit of a large branch, it took
    /// a second to find out each time anew.
    paths: RefCell<(Id, HashMap<FileId, String>)>,
    /// Where edits were made whose file merged doesn't have.
    was: RefCell<HashMap<Id, String>>,
    /// The files of the views that were asked for last, at a position. One question goes through the
    /// same few views again and again, and in a large project each costs milliseconds.
    listed: RefCell<(Id, VecDeque<(At, Files)>)>,
}

type Files = BTreeMap<String, FileId>;
/// Of so many views.
const LISTED: usize = 8;

pub struct Reader<'a> {
    model: &'a Model,
    view: cfork_core::Reader<'a>,
}

impl Reader<'_> {
    pub fn content(&self, path: &str) -> Option<Vec<u8>> {
        self.view.text(path).map(|t| self.model.decode(t))
    }

    pub fn text(&self, path: &str) -> Option<String> {
        self.content(path).map(|t| String::from_utf8_lossy(&t).into_owned())
    }

    /// The content, and where each of its lines comes from.
    pub fn blame(&self, path: &str) -> Option<(Vec<u8>, Vec<Why>)> {
        self.view.blame(path).map(|(text, why)| (self.model.decode(text), why))
    }
}

/// One change to make. `seen` is the copy its author worked from, `None` if they had none.
pub enum Change<'a> {
    Write { path: &'a str, bytes: &'a [u8], exec: Option<bool> },
    Delete { path: &'a str },
    Rename { from: &'a str, to: &'a str },
}

pub struct Done {
    pub edits: Vec<Id>,
    pub next: At,
    pub clashes: Vec<Clash>,
    /// Where the engine's result is not what the author wrote, in words. Never expected.
    pub wrong: Vec<String>,
}

impl Model {
    /// Starts a log on the current commit.
    pub fn create(repo: &Repo, mut store: Store, first: Id) -> Result<Model> {
        let head = repo.head()?;
        let files = head.as_deref().map_or(Ok(vec![]), |h| repo.files(h))?;
        let oids: Vec<String> = files.iter().map(|f| f.oid.clone()).collect();
        let blobs = if oids.is_empty() { vec![] } else { repo.blobs(&oids)? };
        let dirty: BTreeSet<String> = match &head {
            Some(_) => {
                let out = repo.run(&[
                    "diff",
                    "--name-only",
                    "-z",
                    "--no-renames",
                    "--no-ext-diff",
                    "HEAD",
                ])?;
                let paths = out.split(|&b| b == 0);
                paths.filter_map(|p| String::from_utf8(p.to_vec()).ok()).collect()
            }
            None => BTreeSet::new(),
        };
        let mut base = Vec::new();
        for (f, bytes) in files.into_iter().zip(blobs) {
            // Line-ending conversion and the like: what is on disk is the file, if Git says it
            // is unchanged.
            let disk =
                (!dirty.contains(&f.path)).then(|| std::fs::read(repo.root.join(&f.path)).ok());
            let other = disk.flatten().filter(|d| *d != bytes);
            let blob = other.as_deref().map(util::hash);
            base.push((BaseFile { path: f.path, oid: Some(f.oid), blob, exec: f.exec }, other));
        }
        if let Some(head) = &head {
            // Keeps the base from being garbage-collected after a rebase.
            repo.run(&["update-ref", "refs/cfork/base", head])?;
        }
        store.begin_epoch(first, head.as_deref(), &base)?;
        Model::load(repo, store)
    }

    pub fn load(repo: &Repo, mut store: Store) -> Result<Model> {
        let epoch = store.epoch()?;
        let epoch = epoch.with_context(|| format!("no log here; run `{CFORK} init`"))?;
        let oids: Vec<String> =
            epoch.base.iter().filter(|f| f.blob.is_none()).filter_map(|f| f.oid.clone()).collect();
        let mut blobs = if oids.is_empty() { vec![] } else { repo.blobs(&oids)? }.into_iter();
        let mut base = Vec::with_capacity(epoch.base.len());
        let mut hashes = Vec::with_capacity(epoch.base.len());
        let mut stand_ins = Vec::new();
        for f in &epoch.base {
            let bytes = match &f.blob {
                Some(hash) => store.blob(hash)?,
                None => blobs.next().context("base is incomplete")?,
            };
            let (text, blob) = encode(&bytes);
            hashes.push(blob.clone().unwrap_or_else(|| util::hash(&bytes)));
            stand_ins.extend(blob.map(|h| (h, bytes)));
            base.push((f.path.clone(), text));
        }
        if !stand_ins.is_empty() {
            let blobs: Vec<_> = stand_ins.iter().map(|(h, b)| (h.clone(), &b[..])).collect();
            store.append(1, &[], &blobs)?;
        }
        let rows = store.events()?;
        let (events, meta): (Vec<Event>, Vec<Meta>) = rows.into_iter().unzip();
        let engine = replay(&store, epoch.first, base, events)?;
        let mut model = Model {
            store,
            meta,
            calls: HashSet::new(),
            first: epoch.first,
            head: epoch.commit,
            landed: BTreeSet::new(),
            branches: BTreeMap::new(),
            given: BTreeMap::new(),
            exec: HashMap::new(),
            base: hashes,
            raw: VecDeque::new(),
            edited: HashSet::new(),
            paths: RefCell::default(),
            was: RefCell::default(),
            listed: RefCell::default(),
            engine,
        };
        // Base files are numbered in path order.
        model.exec =
            epoch.base.iter().enumerate().map(|(i, f)| (FileId(i as u32), f.exec)).collect();
        // An executable bit can be set by either a content edit or a
        // standalone chmod. Replay them in the same order as live writes.
        let mut indexed = 0;
        for (after, _, entry) in model.store.journal()? {
            for pos in indexed + 1..=after.min(model.pos()) {
                model.index(pos);
                indexed = pos;
            }
            match entry {
                Entry::Landed { edits, commit, .. } => {
                    model.landed.extend(edits);
                    model.head = Some(commit);
                }
                Entry::Head { commit } => model.head = commit,
                Entry::Exec { file, exec, .. } => {
                    model.exec.insert(FileId(file), exec);
                }
                Entry::Given { edits, to, .. } => model.hand_over(&edits, &to),
                Entry::Tell { .. } => {}
            }
        }
        for pos in indexed + 1..=model.pos() {
            model.index(pos);
        }
        model.remember_raw();
        Ok(model)
    }

    fn index(&mut self, pos: Id) {
        if let Some(e) = self.engine.edit(pos) {
            if let Some(id) = self.meta[pos as usize - 1].call.as_ref().filter(|id| !id.is_empty())
            {
                self.calls.insert(id.clone());
            }
            self.branches.entry(e.by.branch.clone()).or_default().insert(pos);
            self.edited.insert(e.file);
            if let Some(exec) = self.meta[pos as usize - 1].exec {
                self.exec.insert(e.file, exec);
            }
        }
    }

    // ---- ids ----

    pub fn pos(&self) -> Id {
        self.engine.head()
    }

    /// "e12": counts on when a new log starts on a later commit.
    pub fn label(&self, pos: Id) -> String {
        if pos == 0 { "base".into() } else { format!("e{}", self.first + pos) }
    }

    pub fn parse_label(&self, text: &str) -> Option<Id> {
        let digits = text.strip_prefix(['e', 'c']).unwrap_or(text);
        let pos = digits.parse::<Id>().ok()?.checked_sub(self.first)?;
        (1..=self.pos()).contains(&pos).then_some(pos)
    }

    pub fn event(&self, pos: Id) -> Option<(&Event, &Meta)> {
        let i = (pos as usize).checked_sub(1)?;
        Some((self.engine.log().get(i)?, self.meta.get(i)?))
    }

    pub fn edit(&self, pos: Id) -> Option<(&Edit, &Meta)> {
        Some((self.engine.edit(pos)?, &self.meta[pos as usize - 1]))
    }

    /// Whether a harness's edit call is in the log. A daemon that was killed before it could
    /// answer hears of the call again.
    pub fn has_call(&self, call: &str) -> bool {
        self.calls.contains(call)
    }

    // ---- changes: in the log and synced before they return ----

    pub fn apply(
        &mut self,
        by: &Actor,
        change: Change,
        seen: Option<&At>,
        shown: &[Id],
        mut meta: Meta,
    ) -> Result<Done> {
        meta.time = util::now_ms();
        let from = self.pos();
        let mut blobs: Vec<(String, &[u8])> = Vec::new();
        let mut text = Vec::new();
        if let Change::Write { path, bytes, exec } = &change {
            let hash = util::hash(bytes);
            meta.raw = Some(hash.clone());
            blobs.push((hash, bytes));
            text = encode(bytes).0;
            let now = self.engine.files(&self.home(&by.branch)).get(*path).map(|f| self.exec(*f));
            meta.exec = exec.filter(|&e| now != Some(e) && (e || now.is_some()));
        }
        let mut expected = self.expect(&change, &text, seen, &by.branch);
        let attempt = |engine: &mut Engine, seen: Option<&At>| {
            catch_unwind(AssertUnwindSafe(|| match &change {
                Change::Write { path, .. } => engine.write_shown(by, path, &text, seen, shown),
                Change::Delete { path } => engine.delete_shown(by, path, seen, shown),
                Change::Rename { from, to } => engine.rename_shown(by, from, to, seen, shown),
            }))
        };
        let written = match attempt(&mut self.engine, seen) {
            Ok(result) => result.map_err(|e| anyhow!("{e}"))?,
            // The engine gave up halfway. The log is intact, so start it afresh and record the
            // change as made to the current version, which needs the least of it.
            Err(_) => {
                eprintln!("engine panic on {}; retrying on the current version", describe(&change));
                let log = self.engine.log()[..from as usize].to_vec();
                self.engine = self.rebuild(log)?;
                self.paths = RefCell::default();
                self.listed = RefCell::default();
                let home = self.home(&by.branch);
                expected = self.expect(&change, &text, Some(&home), &by.branch);
                match attempt(&mut self.engine, Some(&home)) {
                    Ok(result) => result.map_err(|e| anyhow!("{e}"))?,
                    Err(_) => {
                        let log = self.engine.log()[..from as usize].to_vec();
                        self.engine = self.rebuild(log)?;
                        self.paths = RefCell::default();
                        self.listed = RefCell::default();
                        bail!("the engine cannot record {}", describe(&change));
                    }
                }
            }
        };
        self.persist(from, meta, &blobs)?;
        let wrong = if written.edits.is_empty() {
            vec![]
        } else {
            self.engine.audit_write(&written, &expected).iter().map(describe_issue).collect()
        };
        if let Change::Write { path, bytes, .. } = &change
            && bytes.len() < 1 << 20
            && self.content(&self.merged(), path).is_none_or(|c| c != *bytes)
        {
            self.raw.truncate(31);
            self.raw.push_front(((*path).into(), written.next.clone(), bytes.to_vec()));
        }
        Ok(Done { edits: written.edits, next: written.next, clashes: written.clashes, wrong })
    }

    /// The author's folder after their change, worked out without the engine's merging. Only the
    /// files a change touches need their bytes for the check; the others are there by name.
    fn expect(
        &self,
        change: &Change,
        text: &[u8],
        seen: Option<&At>,
        branch: &str,
    ) -> BTreeMap<String, Vec<u8>> {
        let copy = seen.cloned().unwrap_or_else(|| self.home(branch));
        let files = self.engine.files(&copy).into_keys();
        let mut all: BTreeMap<String, Vec<u8>> = files.map(|p| (p, Vec::new())).collect();
        match change {
            Change::Write { path, .. } => {
                all.insert((*path).into(), text.to_vec());
            }
            Change::Delete { path } => {
                all.remove(*path);
            }
            Change::Rename { from, to } => {
                all.remove(*from);
                let moved = self.engine.render(&copy, from).unwrap_or_default();
                all.insert((*to).into(), moved);
            }
        }
        all
    }

    fn rebuild(&self, log: Vec<Event>) -> Result<Engine> {
        let at = At::merged(0);
        let base = self.engine.files(&at).into_keys();
        let base = base.map(|p| (p.clone(), self.engine.render(&at, &p).unwrap_or_default()));
        Engine::replay(base.collect::<Vec<_>>(), log).map_err(|e| anyhow!("{e}"))
    }

    /// `at` is the view in which the file has this path.
    pub fn set_exec(&mut self, by: &str, at: &At, path: &str, exec: bool) -> Result<()> {
        let files = self.engine.files(at);
        let Some(&file) = files.get(path) else { return Ok(()) };
        if self.exec(file) == exec {
            return Ok(());
        }
        self.store.note(self.pos(), &Entry::Exec { file: file.0, exec, by: by.into() })?;
        self.exec.insert(file, exec);
        Ok(())
    }

    pub fn hide(&mut self, by: &str, target: Target, hide: bool) -> Result<Id> {
        let from = self.pos();
        let done = if hide { self.engine.hide(by, target) } else { self.engine.unhide(by, target) };
        let pos = done.map_err(|e| anyhow!("{e}"))?;
        self.persist(
            from,
            Meta { time: util::now_ms(), how: "cli".into(), ..Meta::default() },
            &[],
        )?;
        Ok(pos)
    }

    pub fn yield_clash(&mut self, by: &str, loser: Id) -> Result<Id> {
        let from = self.pos();
        let pos = self.engine.yield_clash(by, loser).map_err(|e| anyhow!("{e}"))?;
        self.persist(
            from,
            Meta { time: util::now_ms(), how: "cli".into(), ..Meta::default() },
            &[],
        )?;
        Ok(pos)
    }

    pub fn land(&mut self, by: &str, edits: &BTreeSet<Id>, commit: &str) -> Result<()> {
        let entry = Entry::Landed {
            edits: edits.iter().copied().collect(),
            commit: commit.into(),
            by: by.into(),
        };
        self.store.note(self.pos(), &entry)?;
        self.landed.extend(edits);
        self.head = Some(commit.into());
        Ok(())
    }

    /// Makes edits the work of another branch. Who wrote them stays as it is.
    pub fn give(&mut self, by: &str, to: &str, edits: &BTreeSet<Id>) -> Result<()> {
        let edits: Vec<Id> = edits.iter().copied().collect();
        let entry = Entry::Given { edits: edits.clone(), to: to.into(), by: by.into() };
        self.store.note(self.pos(), &entry)?;
        self.hand_over(&edits, to);
        Ok(())
    }

    fn hand_over(&mut self, edits: &[Id], to: &str) {
        self.branches.entry(to.into()).or_default();
        for &e in edits {
            let back = self.engine.edit(e).is_some_and(|edit| edit.by.branch == to);
            if back {
                self.given.remove(&e)
            } else {
                self.given.insert(e, to.into())
            };
        }
    }

    pub fn move_head(&mut self, commit: Option<String>) -> Result<()> {
        self.store.note(self.pos(), &Entry::Head { commit: commit.clone() })?;
        self.head = commit;
        Ok(())
    }

    fn persist(&mut self, from: Id, meta: Meta, blobs: &[(String, &[u8])]) -> Result<()> {
        let new = &self.engine.log()[from as usize..];
        let rows: Vec<(&Event, &Meta)> = new.iter().map(|e| (e, &meta)).collect();
        if rows.is_empty() {
            return Ok(());
        }
        if let Err(e) = self.store.append(from + 1, &rows, blobs) {
            // Memory is now ahead of the log. Nothing has reached the working tree yet, so the
            // next start finds the change there and records it again.
            eprintln!("cannot write the log: {e:#}");
            std::process::exit(3);
        }
        self.meta.resize(self.engine.log().len(), meta);
        for pos in from + 1..=self.pos() {
            self.index(pos);
        }
        Ok(())
    }

    // ---- views ----

    pub fn merged(&self) -> At {
        At::merged(self.pos())
    }

    pub fn is_hidden(&self, branch: &str) -> bool {
        matches!(self.engine.home(branch).view, View::Branch(_))
    }

    /// What a branch's agent has in front of it.
    pub fn home(&self, branch: &str) -> At {
        if self.is_hidden(branch) { self.branch_at(branch) } else { self.merged() }
    }

    /// The latest commit plus the branch's work and what that builds on.
    pub fn branch_at(&self, branch: &str) -> At {
        let edits = self.landed.iter().copied().chain(self.land_set(branch));
        At::set(edits, self.pos())
    }

    /// The latest commit, as far as Clusterfork made or recorded it.
    pub fn landed_at(&self) -> At {
        At::set(self.landed.iter().copied(), self.pos())
    }

    /// What `content` and `blame` say, for many files of one view.
    pub fn reader(&self, at: &At) -> Reader<'_> {
        Reader { model: self, view: self.engine.reader(at) }
    }

    pub fn content(&self, at: &At, path: &str) -> Option<Vec<u8>> {
        self.engine.render(at, path).map(|t| self.decode(t))
    }

    /// Hash of what `content` would return. `file` is what `files` says is at `path`.
    pub fn hash(&self, at: &At, path: &str, file: FileId) -> String {
        match self.base.get(file.0 as usize) {
            Some(hash) if !self.edited.contains(&file) => hash.clone(),
            _ => util::hash(&self.content(at, path).unwrap_or_default()),
        }
    }

    /// Every file of a view with its bytes.
    pub fn contents(&self, repo: &Repo, at: &At) -> Result<Vec<(String, FileId, Vec<u8>)>> {
        let base = self.store.epoch_files()?;
        let oid = |f: FileId| {
            let file = base.get(f.0 as usize).filter(|b| b.blob.is_none());
            file.filter(|_| !self.edited.contains(&f)).and_then(|b| b.oid.clone())
        };
        let files: Vec<(String, FileId)> = self.files(at).into_iter().collect();
        let oids: Vec<String> = files.iter().filter_map(|(_, f)| oid(*f)).collect();
        let mut blobs = if oids.is_empty() { vec![] } else { repo.blobs(&oids)? }.into_iter();
        let all = files.into_iter().map(|(path, f)| {
            let bytes = match oid(f) {
                Some(_) => blobs.next().unwrap_or_default(),
                None => self.content(at, &path).unwrap_or_default(),
            };
            (path, f, bytes)
        });
        Ok(all.collect())
    }

    pub fn files(&self, at: &At) -> Files {
        let mut listed = self.listed.borrow_mut();
        if listed.0 != self.pos() {
            *listed = (self.pos(), VecDeque::new());
        }
        if let Some((_, files)) = listed.1.iter().find(|l| l.0 == *at) {
            return files.clone();
        }
        let files = self.engine.files(at);
        listed.1.push_front((at.clone(), files.clone()));
        listed.1.truncate(LISTED);
        files
    }

    pub fn exec(&self, file: FileId) -> bool {
        self.exec.get(&file).copied().unwrap_or(false)
    }

    pub fn changed(&self, view: &View, from: Id, to: Id) -> Vec<String> {
        if from == to { vec![] } else { self.engine.changed(view, from, to) }
    }

    /// Paths that differ between two views.
    pub fn differing(&self, a: &At, b: &At) -> Vec<String> {
        let (files_a, files_b) = (self.files(a), self.files(b));
        let paths: BTreeSet<&String> = files_a.keys().chain(files_b.keys()).collect();
        let differs = |p: &&&String| match (files_a.get(**p), files_b.get(**p)) {
            (Some(f), Some(g)) if f == g && !self.edited.contains(f) => false,
            (Some(_), Some(_)) => self.engine.render(a, p) != self.engine.render(b, p),
            _ => true,
        };
        paths.iter().filter(differs).map(|p| p.to_string()).collect()
    }

    // ---- questions ----

    pub fn branches(&self) -> impl Iterator<Item = &String> {
        self.branches.keys()
    }

    /// What a branch has written, also what it has handed over since.
    pub fn edits_of(&self, branch: &str) -> impl Iterator<Item = Id> + '_ {
        self.branches.get(branch).into_iter().flatten().copied()
    }

    /// A branch's edits that no commit contains yet, those that were handed over to it included.
    pub fn unlanded(&self, branch: &str) -> BTreeSet<Id> {
        let own = self.edits_of(branch).filter(|e| !self.given.contains_key(e));
        let got = self.given.iter().filter(|(_, to)| *to == branch).map(|(e, _)| *e);
        own.chain(got).filter(|e| !self.landed.contains(e)).collect()
    }

    /// Whose work an edit is: its author's, or of whoever it was handed over to.
    pub fn branch_of(&self, edit: Id) -> Option<&str> {
        let wrote = self.engine.edit(edit)?;
        Some(self.given_to(edit).unwrap_or(&wrote.by.branch))
    }

    pub fn given_to(&self, edit: Id) -> Option<&str> {
        self.given.get(&edit).map(String::as_str)
    }

    /// What was handed over and is not committed yet, and to whom.
    pub fn given(&self) -> impl Iterator<Item = (Id, &str)> {
        let open = self.given.iter().filter(|(e, _)| !self.landed.contains(e));
        open.map(|(&e, to)| (e, &to[..]))
    }

    /// The branch's unlanded edits and the unlanded edits of others that they build on.
    pub fn land_set(&self, branch: &str) -> BTreeSet<Id> {
        self.land_set_of(self.unlanded(branch))
    }

    pub fn land_set_of(&self, own: BTreeSet<Id>) -> BTreeSet<Id> {
        let mut all = own.clone();
        for e in own {
            all.extend(self.engine.dependencies(e).into_iter().flatten());
        }
        all.retain(|e| !self.landed.contains(e));
        all
    }

    /// The edits that this one builds on, landed or not.
    pub fn builds_on(&self, edit: Id) -> BTreeSet<Id> {
        self.engine.dependencies(edit).unwrap_or_default()
    }

    /// The edits that build on this one.
    pub fn built_on(&self, edit: Id) -> BTreeSet<Id> {
        self.engine.dependents(edit).unwrap_or_default()
    }

    pub fn clashes(&self) -> Vec<Clash> {
        self.clashes_at(&self.merged())
    }

    pub fn clashes_at(&self, at: &At) -> Vec<Clash> {
        self.engine.clashes(at)
    }

    /// A commit may need one hunk of a text edit while its other hunks lost.
    /// Require the *same* losses to have been explicitly settled against the
    /// winners in this commit, both in merged and in the proposed next commit.
    pub fn text_resolutions(&self, c: &Clash, at: &At, next: &At) -> Option<BTreeSet<Id>> {
        use cfork_core::Status;
        let edit = self.engine.edit(c.loser)?;
        if edit.kind != Kind::Text || !c.dependents.is_empty() || c.ops.is_empty() {
            return None;
        }
        let current = self.engine.status(at, c.loser).ok()?;
        if !current.contains(&Status::Applied) {
            return None;
        }
        let merged = self.merged();
        for view in [&merged, next] {
            if self.engine.path_in(view, c.file).as_ref() != Some(&c.path)
                || self.clashes_at(view).iter().any(|other| other.file == c.file)
            {
                return None;
            }
        }
        let now = self.engine.status(&merged, c.loser).ok()?;
        let then = self.engine.status(next, c.loser).ok()?;
        let mut edits = BTreeSet::new();
        for &op @ (id, index) in &c.ops {
            if id != c.loser {
                return None;
            }
            let i = index as usize;
            let Status::Lost { to } = current[i] else { return None };
            let Status::Settled { by } = now[i] else { return None };
            if then[i] != now[i] {
                return None;
            }
            let decision = self.engine.edit(by)?;
            if decision.kind != Kind::Text
                || decision.file != c.file
                || !decision.ops.iter().any(|o| {
                    o.context.as_ref().is_some_and(|cx| {
                        cx.decisions.contains(&(op, to)) && !cx.unconfirmed.contains(&op)
                    })
                })
            {
                return None;
            }
            edits.insert(by);
        }
        Some(edits)
    }

    pub fn blame(&self, at: &At, path: &str) -> Vec<Why> {
        self.engine.blame(at, path).unwrap_or_default()
    }

    pub fn would_hide(&self, target: &Target) -> Vec<Id> {
        self.engine.would_hide(target)
    }

    /// Uncommitted edits that the folder doesn't show, as they are hidden or build on what is.
    pub fn away(&self) -> BTreeSet<Id> {
        self.engine.away().into_iter().filter(|e| !self.landed.contains(e)).collect()
    }

    pub fn path_of(&self, file: FileId) -> Option<String> {
        let mut paths = self.paths.borrow_mut();
        if paths.0 != self.pos() || paths.1.is_empty() {
            let files = self.engine.files(&self.merged());
            *paths = (self.pos(), files.into_iter().map(|(p, f)| (f, p)).collect());
        }
        paths.1.get(&file).cloned()
    }

    /// A passing tree may still cover these edits after another branch
    /// changed unrelated lines in the same file. Require a continuous log
    /// of text edits, no dependence on our changes and no change of file.
    /// The client also checks both actual Git blobs against these hashes.
    pub fn independent_changes(
        &self,
        own: &BTreeSet<Id>,
        tested: Id,
    ) -> BTreeMap<String, [String; 2]> {
        if tested >= self.pos() || own.last().is_none_or(|&e| e > tested) {
            return BTreeMap::new();
        }
        let then = At::merged(tested);
        let now = self.merged();
        let mut candidates = BTreeSet::new();
        let mut unsafe_files = BTreeSet::new();
        for &id in own {
            let Some(edit) = self.engine.edit(id) else { return BTreeMap::new() };
            if edit.kind != Kind::Text
                || [&then, &now].iter().any(|at| {
                    !self.engine.status(at, id).is_ok_and(|ops| {
                        !ops.is_empty() && ops.iter().all(|op| *op == cfork_core::Status::Applied)
                    })
                })
            {
                unsafe_files.insert(edit.file);
            } else {
                candidates.insert(edit.file);
            }
        }
        let mut changed = BTreeSet::new();
        for id in tested + 1..=self.pos() {
            // Hiding, restoring and yielding can alter older edits too.
            let Some(edit) = self.engine.edit(id) else { return BTreeMap::new() };
            if !candidates.contains(&edit.file) {
                continue;
            }
            if edit.kind != Kind::Text
                || !self.engine.dependencies(id).is_ok_and(|deps| deps.is_disjoint(own))
            {
                unsafe_files.insert(edit.file);
            }
            changed.insert(edit.file);
        }
        let clashes = self.clashes_at(&then);
        changed
            .difference(&unsafe_files)
            .filter_map(|&file| {
                let path = self.engine.path_in(&then, file)?;
                if self.path_of(file)? != path
                    || clashes.iter().any(|c| c.file == file || c.path == path)
                {
                    return None;
                }
                let old = self.content(&then, &path)?;
                let new = self.content(&now, &path)?;
                Some((path, [util::hash(&old), util::hash(&new)]))
            })
            .collect()
    }

    /// Keep both sides of moves, even when somebody renamed the file again.
    pub fn touched_paths(&self, edits: &BTreeSet<Id>) -> Option<BTreeSet<String>> {
        let mut paths = BTreeSet::new();
        for &id in edits {
            let edit = self.engine.edit(id)?;
            let before = self.engine.path_in(&edit.seen, edit.file);
            let after = self.engine.path_in(&edit.seen.clone().plus(id), edit.file);
            if before.is_none() && after.is_none() {
                return None;
            }
            paths.extend(before);
            paths.extend(after);
            paths.extend(self.path_of(edit.file));
        }
        Some(paths)
    }

    /// Where an edit's file is now, or was when the edit was made.
    pub fn path_of_edit(&self, pos: Id) -> String {
        let Some(e) = self.engine.edit(pos) else { return "?".into() };
        if let Some(path) = self.path_of(e.file) {
            return path;
        }
        // What an edit was made in doesn't change any more.
        if let Some(path) = self.was.borrow().get(&pos) {
            return path.clone();
        }
        let found = self.engine.path_in(&e.seen.clone().plus(pos), e.file);
        let found = found.or_else(|| self.engine.path_in(&e.seen, e.file));
        let path = found.unwrap_or_else(|| "?".into());
        self.was.borrow_mut().insert(pos, path.clone());
        path
    }

    pub fn as_written(&self, pos: Id) -> Option<Vec<u8>> {
        self.store.blob(self.meta.get(pos as usize - 1)?.raw.as_ref()?).ok()
    }

    /// What somebody may just have read: versions of merged, and files as others wrote them, which
    /// were on disk for a moment before everything was merged.
    pub fn bases(&self, path: &str) -> Vec<(At, Vec<u8>)> {
        let mut out = self.versions(path, 8);
        out.extend(self.raw(path));
        out
    }

    /// If we had to infer several edits at once, the real intermediate
    /// copy may contain a different subset of them than the log prefixes.
    /// Only remember a copy if a tool actually reported reading its bytes.
    pub fn observe_input(&mut self, path: &str, input: &[u8], since: Id) {
        if input.len() > MAX_TEXT {
            return;
        }
        let mut file = None;
        let mut end = self.pos();
        let limit = since.max(end.saturating_sub(64));
        let mut budget = 32;
        while end > limit {
            let Some(first) = self.meta[end as usize - 1].chain else {
                end -= 1;
                continue;
            };
            let Some((edit, _)) = self.edit(first) else { break };
            let n = end - first + 1;
            end = first - 1;
            let file = file.get_or_insert_with(|| self.files(&self.merged()).get(path).copied());
            if !(2..=5).contains(&n) || *file != Some(edit.file) {
                continue;
            }
            // Independent edits commute. Look at subsets, not permutations.
            for mask in 1u32..1 << n {
                if mask & (mask + 1) == 0 {
                    continue; // An ordinary prefix is in bases already.
                }
                if budget == 0 {
                    return;
                }
                budget -= 1;
                let mut at = edit.seen.clone();
                at.plus.extend((0..n).filter(|i| mask & (1 << i) != 0).map(|i| first + i));
                if self.content(&at, path).as_deref() == Some(input) {
                    self.raw.truncate(31);
                    self.raw.push_front((path.into(), at, input.to_vec()));
                    return;
                }
            }
        }
    }

    /// Finds `raw` again after a restart.
    fn remember_raw(&mut self) {
        let mut found: Vec<(String, At, Vec<u8>)> = Vec::new();
        let mut last: Option<(Option<String>, At)> = None;
        for pos in self.pos().saturating_sub(63).max(1)..=self.pos() {
            let Some((e, meta)) = self.edit(pos) else { continue };
            if meta.time < util::now_ms() - 120_000 {
                continue;
            }
            let same = last.take().filter(|(call, _)| call.is_some() && *call == meta.call);
            let at = same.map_or_else(|| e.seen.clone(), |(_, at)| at).plus(pos);
            last = Some((meta.call.clone(), at.clone()));
            let bytes = meta.raw.as_ref().and_then(|h| self.store.blob(h).ok());
            let Some(bytes) = bytes.filter(|b| b.len() < 1 << 20) else { continue };
            let path = self.path_of_edit(pos);
            if self.content(&at, &path).is_some_and(|c| c == bytes) {
                found.push((path, at, bytes));
            }
        }
        self.raw = found.into_iter().rev().take(32).collect();
    }

    /// The file as single writers left it on disk, newest first, before merged was written there.
    pub fn raw(&self, path: &str) -> impl Iterator<Item = (At, Vec<u8>)> {
        self.raw.iter().filter(move |r| r.0 == path).map(|r| (r.1.clone(), r.2.clone()))
    }

    /// Distinct versions merged had of a file, newest first, with the position each ended at.
    pub fn versions(&self, path: &str, limit: usize) -> Vec<(At, Vec<u8>)> {
        self.versions_at(path, limit, self.pos())
    }

    pub fn versions_at(&self, path: &str, limit: usize, through: Id) -> Vec<(At, Vec<u8>)> {
        let mut out: Vec<(At, Vec<u8>)> = Vec::new();
        let file = self.engine.files(&At::merged(through)).get(path).copied();
        let mut looked = 0;
        for pos in (0..=through).rev() {
            // Only events after which the file may have been different.
            let relevant = pos == through
                || match &self.engine.log()[pos as usize] {
                    Event::Edit(e) => {
                        Some(e.file) == file || file.is_none() || e.kind == Kind::Create
                    }
                    _ => true,
                };
            if !relevant {
                continue;
            }
            looked += 1;
            if out.len() >= limit || looked > limit * 4 {
                break;
            }
            let at = At::merged(pos);
            if let Some(text) = self.content(&at, path)
                && out.iter().all(|(_, t)| *t != text)
            {
                out.push((at, text));
            }
        }
        out
    }

    fn decode(&self, text: Vec<u8>) -> Vec<u8> {
        let Some(hash) = text.strip_prefix(STAND_IN) else { return text };
        self.store.blob(&String::from_utf8_lossy(hash)).unwrap_or_else(|e| {
            eprintln!("{e:#}");
            text
        })
    }

    /// True if nothing but the commit is left, so that a new log can start from it.
    pub fn is_clean(&self) -> bool {
        self.pos() > 0
            && self.branches.keys().all(|b| self.unlanded(b).is_empty() && !self.is_hidden(b))
            && self.differing(&self.merged(), &self.landed_at()).is_empty()
    }

    pub fn next_first(&self) -> Id {
        self.first + self.pos()
    }

    pub fn into_store(self) -> Store {
        self.store
    }

    /// Compares what is in memory with a fresh replay.
    pub fn audit(&self) -> Result<()> {
        let again = self.rebuild(self.engine.log().to_vec())?;
        for at in [self.merged(), self.landed_at()] {
            let files = again.files(&at);
            if files != self.engine.files(&at) {
                bail!("a replay of the log gives other files");
            }
            for (path, _) in files.iter().filter(|(_, f)| self.edited.contains(f)) {
                if again.render(&at, path) != self.engine.render(&at, path) {
                    bail!("a replay of the log gives another {path}");
                }
            }
        }
        Ok(())
    }
}

/// What a log of 0.1.3 becomes: how many of its events had subagents on the branch of the agent
/// that started them, in which log.
#[derive(Serialize, Deserialize)]
struct Split {
    first: Id,
    through: Id,
}

/// Until 0.1.3 a subagent's edits were on the branch of the agent that started it. They move to
/// one of their own here, unless any file or clash would be another one then: if the whole branch
/// was hidden, for instance. The log itself stays as it is.
fn replay(
    store: &Store,
    first: Id,
    base: Vec<(String, Vec<u8>)>,
    events: Vec<Event>,
) -> Result<Engine> {
    let replay =
        |base, events| Engine::replay(base, events).map_err(|e| anyhow!("replaying the log: {e}"));
    let split = |events: &[Event], through: usize| {
        let mut events = events.to_vec();
        for event in events.iter_mut().take(through) {
            if let Event::Edit(e) = event
                && is_below(&e.by.author, &e.by.branch)
            {
                e.by.branch.clone_from(&e.by.author);
            }
        }
        events
    };
    let known = store.load::<Split>("split")?.pop().filter(|s| s.first == first);
    if let Some(known) = known {
        let events = split(&events, known.through as usize);
        return replay(base, events);
    }
    let all = events.len();
    let new = split(&events, all);
    let decided = |through| store.save("split", &Split { first, through });
    if new == events {
        decided(0)?;
        return replay(base, events);
    }
    let old = replay(base.clone(), events)?;
    // It may not get through at all.
    let new = catch_unwind(AssertUnwindSafe(|| replay(base, new)));
    if let Ok(Ok(new)) = new
        && same(&old, &new)
    {
        decided(all as Id)?;
        return Ok(new);
    }
    eprintln!("what subagents did before this version stays with the agents that started them");
    decided(0)?;
    Ok(old)
}

/// Whether two ways to read a log show the same files, and the same still to be settled.
fn same(a: &Engine, b: &Engine) -> bool {
    let at = At::merged(a.head());
    let files = a.files(&at);
    let open = |e: &Engine| -> BTreeSet<(Id, Vec<Id>)> {
        e.clashes(&at).into_iter().map(|c| (c.loser, c.winners)).collect()
    };
    // The others are as in the commit, and there may be thousands.
    let edited: HashSet<FileId> = a
        .log()
        .iter()
        .filter_map(|e| match e {
            Event::Edit(e) => Some(e.file),
            _ => None,
        })
        .collect();
    let edited = files.iter().filter(|(_, f)| edited.contains(f));
    files == b.files(&at)
        && edited.map(|(path, _)| path).all(|p| a.render(&at, p) == b.render(&at, p))
        && open(a) == open(b)
}

/// Whether a name is that of a subagent of another one, as "shop/helper" is of "shop".
pub fn is_below(name: &str, lead: &str) -> bool {
    name.strip_prefix(lead).is_some_and(|rest| rest.starts_with('/'))
}

/// The agent that started all of a group, by name.
pub fn lead_of(name: &str) -> &str {
    name.split('/').next().unwrap_or(name)
}

pub(crate) fn encode(bytes: &[u8]) -> (Vec<u8>, Option<String>) {
    if bytes.len() <= MAX_TEXT && !bytes.contains(&0) {
        return (bytes.to_vec(), None);
    }
    let hash = util::hash(bytes);
    ([STAND_IN, hash.as_bytes()].concat(), Some(hash))
}

fn describe_issue(issue: &AuditIssue) -> String {
    let size = |b: &Option<Vec<u8>>| match b {
        Some(b) => format!("{} bytes", b.len()),
        None => "no file".into(),
    };
    match issue {
        AuditIssue::Copy { path, expected, actual } => {
            format!("{path}: written {}, recorded {}", size(expected), size(actual))
        }
        AuditIssue::Merged { path, expected, actual } => {
            format!("{path}: written {}, in the folder {}", size(expected), size(actual))
        }
        AuditIssue::Missing { path, edit, text, .. } => {
            format!("{path}: a line of e{edit} went missing: {}", util::show(text))
        }
    }
}

fn describe(change: &Change) -> String {
    match change {
        Change::Write { path, .. } => format!("the write to {path}"),
        Change::Delete { path } => format!("the deletion of {path}"),
        Change::Rename { from, to } => format!("the move of {from} to {to}"),
    }
}

pub fn agent(author: &str, branch: &str) -> Actor {
    Actor { author: author.into(), role: Role::Agent, branch: branch.into() }
}
