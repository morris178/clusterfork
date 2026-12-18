//! The daemon's state and the one path every change takes: into the log, then onto disk, then to
//! the agents and subscribers it concerns.

use crate::agents::{Agent, Copy, Harness, Issue, Item, Know, Pending};
use crate::code;
use crate::health::Apps;
use crate::json;
use crate::kinds;
use crate::landing::Waiting;
use crate::measure::Measure;
use crate::model::{self, Change, Done, Model};
use crate::names;
use crate::relay::CFORK;
use crate::repo::Repo;
use crate::shell::{self, Evidence, Shell};
use crate::shells::{Seen, Shells};
use crate::store::{Meta, Store};
use crate::tree::{Found, Replaced, State, Tree};
use crate::users::Users;
use crate::util;
use anyhow::{Context, Result};
use cfork_core::{Actor, At, FileId, Id, Kind, Role, View};
use serde::Serialize;
use std::collections::{BTreeMap, BTreeSet, HashSet, VecDeque};
use std::sync::Arc;
use std::sync::mpsc::{Receiver, Sender, channel};

pub const UNATTRIBUTED: &str = "unattributed";
pub const UPSTREAM: &str = "upstream";

pub struct Core {
    pub repo: Repo,
    pub model: Model,
    /// The project folder: merged.
    pub tree: Tree,
    /// Directories of hidden branches, where their agents go on working.
    pub private: BTreeMap<String, Tree>,
    pub agents: BTreeMap<String, Agent>,
    pub shells: Vec<Shell>,
    /// Commands that have ended, and files that somebody was still writing then. Once these can be
    /// read, the commands are as likely as those that run by then.
    pub ended: Vec<(Shell, BTreeSet<String>)>,
    /// Edits harness tools are making right now, by path; two agents may be at the same file.
    pub pending: BTreeMap<String, Vec<Pending>>,
    /// Which agent made an MCP call, by tool-call id: MCP itself does not tell subagents apart.
    pub calls: VecDeque<(String, String)>,
    pub human: String,
    /// Clashes the sides have been told of: loser and winners.
    pub open: BTreeMap<Id, Vec<Id>>,
    /// Files that could not be written, with the reason.
    pub stuck: BTreeMap<String, String>,
    /// Files that a Git or shell command is probably still writing. They are looked at again soon.
    pub later: BTreeSet<String>,
    /// The index when no Git command was halfway through.
    index: Option<(i64, i64, u64, u64)>,
    /// What each branch's own files import and mention, to find users of a changed definition.
    pub users: Users,
    subscribers: Vec<(ViewName, At, Sender<Batch>)>,
    batches: u64,
    /// Suppress one compiler diagnostic echoed by several live views.
    pub dev_notes: BTreeMap<(String, String), i64>,
    /// What is broken now, by a key that stays the same as long as the cause does.
    pub issues: BTreeMap<String, Issue>,
    /// What running servers say of the app.
    pub apps: Apps,
    /// Last observation, never used to approve a different tree.
    pub last_validation: Option<serde_json::Value>,
    pub titles: Vec<crate::titles::Ask>,
    /// T3 Code's threads to be found for agents that don't know theirs.
    pub threads: Vec<crate::titles::Ask>,
    pub silence: crate::trust::Silence,
    /// Sessions that have done nothing so far and leave no trace, with their prompts.
    pub aside: Vec<(String, String)>,
    /// The shells of sessions whose commands don't say whose they are.
    pub seen: Arc<Shells>,
    /// Whom we told when that somebody else's unfinished work stops their build.
    pub hinted: BTreeMap<(String, String), i64>,
    /// Only a live foreground test can reserve a commit. Never saved with the queue.
    pub testing: Option<crate::landing::Reservation>,
    /// The tested commit a second worker may build on. Only a prediction.
    pub candidate: Option<crate::landing::Candidate>,
    /// Landings waiting for a turn, a commit or a handover.
    pub waiting: Vec<Waiting>,
    dirty_agents: BTreeSet<String>,
    dirty_knows: BTreeSet<(String, String)>,
    pub last_request: i64,
    pub measures: Vec<Measure>,
    /// While `cfork init` puts in the log what lay in the folder before, and its own changes.
    pub opening: bool,
    pub stopping: bool,
}

/// A view that can be watched or turned into a directory.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum ViewName {
    Merged,
    LastGood,
    /// The latest commit plus the branch's work and what that builds on.
    Branch(String),
}

#[derive(Clone, Debug, Serialize)]
pub struct FileChange {
    pub path: String,
    /// `None` if the file is gone.
    #[serde(skip)]
    pub now: Option<State>,
    pub removed: bool,
}

/// Files whose bytes changed in one view because of one thing that happened.
#[derive(Clone, Debug, Serialize)]
pub struct Batch {
    pub number: u64,
    #[serde(skip)]
    pub at: At,
    #[serde(skip)]
    pub from: Id,
    pub view: String,
    /// Who caused it: an author, or whoever ran the command.
    pub by: String,
    pub files: Vec<FileChange>,
}

/// Whose change it is, as far as that can be told.
#[derive(Clone, Debug)]
pub struct Source {
    pub actor: Actor,
    pub key: Option<String>,
    pub how: &'static str,
    pub detail: Option<String>,
    pub call: Option<String>,
    pub guess: bool,
    /// Names of the agents it may have been, if that cannot be told.
    pub may: Vec<String>,
    /// Versions before this time cannot be what the writer worked from.
    pub since: i64,
}

impl Source {
    fn meta(&self) -> Meta {
        Meta {
            how: self.how.into(),
            detail: self.detail.clone(),
            call: self.call.clone(),
            guess: self.guess,
            may: self.may.clone(),
            ..Meta::default()
        }
    }
}

impl Core {
    pub fn open(repo: Repo, create: bool) -> Result<Core> {
        let dir = repo.state();
        std::fs::create_dir_all(dir.join("tmp"))?;
        let mut store = Store::open(&dir)?;
        let epoch = store.epoch()?;
        let fresh = epoch.is_none();
        let mut stale = false;
        let mut model = match epoch {
            None if create => Model::create(&repo, store, 0)?,
            None => anyhow::bail!("Clusterfork is not set up here; run `{CFORK} init`"),
            Some(epoch) if epoch.current => Model::load(&repo, store)?,
            Some(epoch) => match Model::load(&repo, store) {
                Ok(model) if same_as_written(&model)? => {
                    model.store.accept_rules()?;
                    model
                }
                // Under the engine's new rules the old log gives other files. What is in the
                // folder counts, so that goes into a new log.
                _ => {
                    eprintln!("the rules changed: a new log starts from what is in the folder");
                    stale = true;
                    let mut store = Store::open(&dir)?;
                    store.epoch()?;
                    let events = store.count_events()?;
                    store.forget_disk()?;
                    store.forget_all("know:")?;
                    Model::create(&repo, store, epoch.first + events)?
                }
            },
        };
        let mut agents: BTreeMap<String, Agent> = BTreeMap::new();
        for mut a in model.store.load::<Agent>("agent:")? {
            if stale {
                a.shown.clear();
                a.watch.clear();
                a.inbox.retain(|i| !matches!(i, Item::Clash { .. }));
            }
            // Until 0.1.3 subagents had no branch of their own.
            if a.sub.is_some() && a.branch != a.name && !model.is_hidden(&a.branch) {
                a.branch.clone_from(&a.name);
                (a.introduced, a.doing) = (false, String::new());
                model.store.save(&format!("agent:{}", a.key), &a)?;
            }
            agents.insert(a.key.clone(), a);
        }
        let quiet = agents.values().all(|a| a.ended || util::now_ms() - a.last > 3600 * 1000);
        if !fresh && quiet && model.is_clean() && repo.head()? == model.head {
            // Everything has landed: start a short log on the new commit.
            let first = model.next_first();
            model.store.forget_all("agent:")?;
            model.store.forget_all("know:")?;
            agents.clear();
            model = Model::create(&repo, model.into_store(), first)?;
        }
        for (key, path, know) in model.store.load::<(String, String, Know)>("know:")? {
            if let Some(a) = agents.get_mut(&key)
                && know.copies().all(|c| c.at.pos <= model.pos())
            {
                a.knows.insert(path, know);
            }
        }
        let mut calls =
            model.store.load::<VecDeque<(String, String)>>("mcp_calls")?.pop().unwrap_or_default();
        calls.retain(|(_, key)| agents.contains_key(key));
        let mut shells = model.store.load::<Vec<Shell>>("commands")?.pop().unwrap_or_default();
        // Older daemons kept those that had long ended, and nothing to tell them by.
        let codex = |s: &Shell| agents.get(&s.agent).is_some_and(|a| a.harness == Harness::Codex);
        shells.retain(|s| !s.background || s.running.is_some() || codex(s));
        let seen = model.store.load::<Vec<Seen>>("shells")?.pop().unwrap_or_default();
        let pending = model.store.load::<BTreeMap<String, Vec<Pending>>>("edits")?.pop();
        let issues = model.store.load::<BTreeMap<String, Issue>>("issues")?.pop();
        let mut tree = Tree::new(&repo.root, &repo.git, dir.join("tmp"))?;
        let checkpoint = model.store.disk_position()?;
        let saved = model.store.disk()?;
        if saved.is_empty() && checkpoint.is_none() {
            // Before the first checkpoint only the base is known to have been on disk.
            // In particular a logged create may not have reached the folder yet.
            let base = At::merged(0);
            for (path, file) in model.files(&base) {
                tree.expect(&path, model.hash(&base, &path, file), model.exec(file));
                tree.unsaved.insert(path);
            }
        }
        for (path, hash, exec) in saved {
            tree.expect(&path, hash, exec);
        }
        // Older daemons saved no position. Keep their disk state and allow normal offline edits.
        let interrupted = resume_disk(&model, &mut tree, checkpoint.unwrap_or(model.pos()));
        let human = repo.user();
        let mut core = Core {
            repo,
            model,
            tree,
            private: BTreeMap::new(),
            agents,
            shells,
            ended: vec![],
            pending: pending.unwrap_or_default(),
            calls,
            human,
            open: BTreeMap::new(),
            stuck: BTreeMap::new(),
            later: BTreeSet::new(),
            index: None,
            users: Users::default(),
            subscribers: vec![],
            batches: 0,
            dev_notes: BTreeMap::new(),
            issues: issues.unwrap_or_default(),
            apps: Apps::default(),
            last_validation: None,
            titles: vec![],
            threads: vec![],
            silence: Default::default(),
            aside: vec![],
            seen: Shells::new(seen),
            hinted: BTreeMap::new(),
            testing: None,
            candidate: None,
            waiting: vec![],
            dirty_agents: BTreeSet::new(),
            dirty_knows: BTreeSet::new(),
            last_request: util::now_ms(),
            measures: vec![],
            opening: fresh || stale,
            stopping: false,
        };
        core.load_waiting(stale)?;
        core.recover_leftovers()?;
        let old = core.tree.sweep()?;
        for replaced in old {
            if interrupted.contains(&replaced.found) {
                replaced.recorded();
            } else {
                core.record_replaced(replaced);
            }
        }
        core.open = core.model.clashes().into_iter().map(|c| (c.loser, c.winners)).collect();
        let files = core.model.files(&core.model.merged());
        let paths: BTreeMap<FileId, String> = files.into_iter().map(|(p, f)| (f, p)).collect();
        for branch in core.model.branches().cloned().collect::<Vec<_>>() {
            for e in core.model.unlanded(&branch) {
                let path = core.model.edit(e).and_then(|(e, _)| paths.get(&e.file).cloned());
                let path = path.unwrap_or_else(|| core.model.path_of_edit(e));
                core.learn_words(e, &path);
            }
        }
        // A private attempt can be hidden before its very first edit.
        // Queued hooks must see the same routing as live ones.
        let branches = core.agents.values().map(|a| a.branch.clone()).collect::<BTreeSet<_>>();
        for branch in branches {
            if core.model.is_hidden(&branch) {
                core.open_private(&branch)?;
            }
        }
        // First what hooks could not deliver, then what changed while nobody was looking, then
        // whatever we had not written yet.
        let over = core.ended_commands();
        core.hear_waiting(0);
        core.sync();
        core.opening = false;
        core.shells.retain(|s| !over.contains(&s.call));
        let all: BTreeSet<String> = core.model.files(&core.model.merged()).into_keys().collect();
        let all = all.union(&core.tree.paths().cloned().collect()).cloned().collect();
        core.settle(core.model.pos(), all, "start");
        core.save();
        Ok(core)
    }

    /// Hook calls that found no daemon, or gave up waiting for an answer. Those younger than
    /// `age` may still get one.
    pub fn hear_waiting(&mut self, age: i64) {
        let dir = self.repo.state().join("waiting");
        let Ok(entries) = std::fs::read_dir(&dir) else { return };
        let due = |name: &String| {
            let made = name.split('-').next().and_then(|t| t.parse::<i64>().ok()).unwrap_or(0);
            !name.ends_with(".half") && made + age <= util::now_ms()
        };
        let names = entries.flatten().filter_map(|e| e.file_name().into_string().ok());
        let mut names: Vec<String> = names.filter(due).collect();
        names.sort();
        for name in names {
            // Keep the original until the edit has committed. A second
            // crash during replay is no reason to discard the only copy.
            let file = dir.join(&name);
            let Ok(bytes) = std::fs::read(&file) else { continue };
            let call = serde_json::from_slice::<serde_json::Value>(&bytes).ok();
            if let Some(call) = call {
                self.missed(&call["args"], &call["env"]);
            }
            let _ = std::fs::remove_file(&file);
        }
    }

    /// Temporary files left by a crash. A known version can go; anything else is somebody's.
    fn recover_leftovers(&mut self) -> Result<()> {
        for entry in std::fs::read_dir(self.repo.state().join("tmp"))?.flatten() {
            if !entry.file_type()?.is_file() {
                continue;
            }
            let Ok(bytes) = std::fs::read(entry.path()) else { continue };
            if self.model.store.blob(&util::hash(&bytes)).is_err() && self.is_unknown(&bytes) {
                let keep = self.repo.state().join("recovered");
                std::fs::create_dir_all(&keep)?;
                std::fs::rename(entry.path(), keep.join(util::hash(&bytes)))?;
                eprintln!("kept unknown bytes from an interrupted write in {}", keep.display());
            } else {
                std::fs::remove_file(entry.path())?;
            }
        }
        Ok(())
    }

    fn is_unknown(&self, bytes: &[u8]) -> bool {
        let hash = util::hash(bytes);
        let merged = self.model.merged();
        !self.tree.paths().any(|p| self.tree.known(p).is_some_and(|k| k.0 == hash))
            && !self
                .model
                .files(&merged)
                .iter()
                .any(|(p, f)| self.model.hash(&merged, p, *f) == hash)
    }

    /// Records a change. If the engine's result is not what was written, the author gets to know
    /// and the bytes are kept beside the log.
    pub fn apply(
        &mut self,
        key: Option<&str>,
        by: &Actor,
        change: Change,
        seen: Option<&At>,
        meta: Meta,
    ) -> Result<Done> {
        let home = self.model.home(&by.branch);
        let by_keys = self.merge_json(&change, seen, &home)?;
        let (change, seen) = match (&by_keys, change) {
            (Some(text), Change::Write { path, exec, .. }) => {
                (Change::Write { path, bytes: text, exec }, Some(&home))
            }
            (_, change) => (change, seen),
        };
        let bytes = match &change {
            Change::Write { path, bytes, .. } => Some((path.to_string(), bytes.to_vec())),
            _ => None,
        };
        let shown: Vec<Id> = key
            .and_then(|k| self.agents.get(k))
            .map(|a| a.shown.iter().copied().collect())
            .unwrap_or_default();
        let done = self.model.apply(by, change, seen, &shown, meta)?;
        if !done.wrong.is_empty() {
            let id = done.edits.last().map_or("edit".into(), |&e| self.model.label(e));
            eprintln!("{id} by {} was recorded wrongly: {}", by.author, done.wrong.join("; "));
            let mut text = format!(
                "Clusterfork did not record your edit {id} exactly as you made it ({}). Check the \
                 file.",
                done.wrong.join("; ")
            );
            if let Some((path, bytes)) = bytes {
                let dir = self.repo.state().join("recovered");
                let file = dir.join(format!("{id}-{}", path.replace('/', "_")));
                std::fs::create_dir_all(&dir)?;
                std::fs::write(&file, bytes)?;
                text.push_str(&format!(" Your version is in {}.", file.display()));
            }
            self.measure(Measure::new("wrong", &by.author).detail(&text));
            if let Some(agent) = key.and_then(|k| self.agents.get_mut(k)) {
                agent.push(Item::Todo(text));
            }
        }
        Ok(done)
    }

    /// What an outdated write to a JSON file comes to when its keys are merged.
    fn merge_json(&self, change: &Change, seen: Option<&At>, home: &At) -> Result<Option<Vec<u8>>> {
        let (Change::Write { path, bytes, .. }, Some(seen)) = (change, seen) else {
            return Ok(None);
        };
        if !json::is_json(path) || bytes.len() > 1 << 20 {
            return Ok(None);
        }
        let (Some(base), Some(now)) =
            (self.model.content(seen, path), self.model.content(home, path))
        else {
            return Ok(None);
        };
        if base == now || base == *bytes {
            return Ok(None);
        }
        let merged = json::merge(&base, bytes, &now);
        if merged.is_some() {
            // The log gets the result, so the write itself is kept here.
            let keep = self.repo.state().join("recovered");
            std::fs::create_dir_all(&keep)?;
            std::fs::write(keep.join(format!("{}.json", util::hash(bytes))), bytes)?;
        }
        Ok(merged)
    }

    // ---- from disk to the log ----

    /// Looks at the whole folder and records what changed.
    pub fn sync(&mut self) {
        // A writer may have just closed an inode we displaced. A status
        // or a stop must include its save even before the next timer tick.
        if let Err(e) = self.sweep() {
            eprintln!("checking displaced files: {e:#}");
        }
        let found = self.tree.scan();
        self.absorb(found);
    }

    pub fn sync_paths(&mut self, paths: &BTreeSet<String>) {
        let mut found = self.tree.check(paths);
        // Half of a move, perhaps. The other half is there, but nobody has told us yet.
        if found.iter().any(|f| f.now.is_none()) {
            found = self.tree.scan();
        } else {
            let from = |f: &Found| {
                let hash = util::hash(&f.now.as_ref()?.0);
                let new = self.tree.known(&f.path).is_none();
                new.then(|| self.tree.paths_with(&hash)).filter(|p| !p.is_empty())
            };
            let from: BTreeSet<String> = found.iter().filter_map(from).flatten().collect();
            found.extend(self.tree.check(&from).into_iter().filter(|f| f.now.is_none()));
        }
        self.absorb(found);
    }

    pub fn absorb(&mut self, mut found: Vec<Found>) {
        let from = self.model.pos();
        let mut written: BTreeSet<String> = BTreeSet::new();
        if let Err(e) = self.follow_git(&mut found, &mut written) {
            eprintln!("following Git: {e:#}");
        }
        // An edit that a harness tool is making. Its hook will tell us more, unless this is
        // plainly the result, or it never comes: the person may have stopped the agent.
        let now = util::now_ms();
        self.pending.retain(|_, calls| {
            calls.retain(|p| now - p.since < 60_000);
            !calls.is_empty()
        });
        let mut rest = Vec::new();
        for f in found {
            if self.record_expected(&f, false) {
                written.insert(f.path);
                continue;
            }
            if self.pending.contains_key(&f.path) {
                continue;
            }
            if self.half_written(&f) {
                self.later.insert(f.path);
                continue;
            }
            rest.push(f);
        }
        for (a, b) in moves(&mut rest, &self.tree) {
            let source = self.source(&b.path, None);
            let merged = self.model.merged();
            let done = self.apply(
                source.key.as_deref(),
                &source.actor,
                Change::Rename { from: &a.path, to: &b.path },
                Some(&merged),
                source.meta(),
            );
            match done {
                Ok(_) => {
                    let known = self.tree.known(&a.path).map(|(h, e)| (h.to_string(), e));
                    self.tree.adopt(&a.path, None);
                    self.tree.adopt(&b.path, known);
                    written.extend([a.path, b.path.clone()]);
                    rest.push(b);
                }
                Err(e) => {
                    eprintln!("{e:#}");
                    rest.extend([a, b]);
                }
            }
        }
        // Deletions first, so that a directory can take a file's place and the reverse.
        rest.sort_by_key(|f| f.now.is_some());
        for f in rest {
            let source = self.source(&f.path, f.now.as_ref().map(|n| &n.0[..]));
            self.silence.heard |= source.how == "disk" || source.actor.author == UNATTRIBUTED;
            written.insert(f.path.clone());
            if let Err(e) = self.record(&source, &f) {
                eprintln!("{}: {e:#}", f.path);
                self.stuck.insert(f.path.clone(), format!("{e:#}"));
                written.remove(&f.path);
            }
        }
        let (busy, later) = (&self.tree.busy, &self.later);
        let is_open = |p: &String| !written.contains(p) && (busy.contains(p) || later.contains(p));
        self.ended.iter_mut().for_each(|(_, paths)| paths.retain(is_open));
        self.ended.retain(|(_, paths)| !paths.is_empty());
        if self.model.pos() > from || !written.is_empty() {
            self.settle(from, written, "");
        }
    }

    /// Keeps a command that has ended for the files that can't be read yet.
    pub fn keep_for_open_files(&mut self, shell: &Shell) {
        /// Somebody may have a file open for hours.
        const MOST: usize = 64;
        let paths: BTreeSet<String> = self.tree.busy.union(&self.later).cloned().collect();
        if !paths.is_empty() {
            self.ended.push((shell.clone(), paths));
            let more = self.ended.len().saturating_sub(MOST);
            self.ended.drain(..more);
        }
    }

    /// Ends the background commands that do not run any more, so that nothing that happens from
    /// now on counts as theirs.
    pub fn end_commands(&mut self) {
        let over = self.ended_commands();
        if over.is_empty() {
            return;
        }
        self.shells.iter_mut().filter(|s| over.contains(&s.call)).for_each(|s| s.done = true);
        // The last thing they wrote.
        self.sync();
        for shell in self.shells.extract_if(.., |s| over.contains(&s.call)).collect::<Vec<_>>() {
            self.keep_for_open_files(&shell);
        }
    }

    fn ended_commands(&mut self) -> BTreeSet<String> {
        let now = util::now_ms();
        let mut over = BTreeSet::new();
        for i in 0..self.shells.len() {
            let Some(mut running) = self.shells[i].running.take() else { continue };
            let others = self.shells.iter().filter_map(|s| s.running.as_ref());
            let taken = others.flat_map(|r| r.sessions()).collect();
            let shell = &mut self.shells[i];
            let agent = self.agents.get(&shell.agent).map_or("", |a| &a.session);
            if running.look(agent, shell.since, &taken, now) == Some(false) {
                over.insert(shell.call.clone());
            }
            shell.running = Some(running);
        }
        over
    }

    /// Whether somebody is in the middle of writing the file. On a busy machine that takes a
    /// while.
    fn half_written(&self, f: &Found) -> bool {
        let Some((bytes, _)) = &f.now else { return false };
        let root = &self.repo.root;
        let mut shells = self.shells.iter().filter(|s| !s.done && !s.confined);
        if shells.any(|s| s.is_writing(root, &f.path, bytes)) {
            return true;
        }
        let young = || {
            let time = std::fs::metadata(root.join(&f.path)).and_then(|m| m.modified());
            time.is_ok_and(|t| t.elapsed().unwrap_or_default().as_secs() < 2)
        };
        bytes.is_empty() && self.tree.known(&f.path).is_some() && young()
    }

    /// Looks again at files that somebody was still writing.
    pub fn again(&mut self) {
        let paths = std::mem::take(&mut self.later);
        self.sync_paths(&paths);
        if !self.stuck.is_empty() && !self.repo.index_locked() {
            self.settle(self.model.pos(), BTreeSet::new(), "");
        }
    }

    /// Records one file found changed on disk.
    fn record(&mut self, source: &Source, f: &Found) -> Result<()> {
        self.record_at(source, f, self.model.pos())
    }

    fn record_at(&mut self, source: &Source, f: &Found, through: Id) -> Result<()> {
        let path = f.path.as_str();
        let merged = self.model.merged();
        let Some((bytes, exec)) = &f.now else {
            self.tree.adopt(path, None);
            if self.model.files(&merged).contains_key(path) {
                let key = source.key.as_deref();
                let change = Change::Delete { path };
                self.apply(key, &source.actor, change, Some(&merged), source.meta())?;
            }
            return Ok(());
        };
        let hash = util::hash(bytes);
        let file = self.model.files(&merged).get(path).copied();
        let right = file.is_some_and(|f| self.model.hash(&merged, path, f) == hash);
        if right || self.tree.known(path).is_some_and(|k| k.0 == hash) {
            self.model.set_exec(&source.actor.author, &merged, path, *exec)?;
        } else {
            let seen = self.copy_for(source, path, bytes, through);
            let change = Change::Write { path, bytes, exec: Some(*exec) };
            let key = source.key.as_deref();
            let done = self.apply(key, &source.actor, change, Some(&seen), source.meta())?;
            if kinds::is_lock(path) {
                self.check_lock(source, path);
            }
            // From an old version: its author knows what it wrote, not what that was merged with.
            let old = (seen != merged).then_some(("Write", &serde_json::Value::Null));
            self.after_write(source.key.as_deref(), path, &done, old);
        }
        self.tree.adopt(path, Some((hash, *exec)));
        Ok(())
    }

    /// A package manager that started before another one was done may have written a lockfile
    /// without the other's packages.
    fn check_lock(&mut self, source: &Source, path: &str) {
        let Some(key) = &source.key else { return };
        let file = self.model.files(&self.model.merged()).get(path).copied();
        let other = (1..=self.model.pos()).rev().find_map(|p| {
            let (e, meta) = self.model.edit(p)?;
            let recent = meta.time >= source.since && Some(e.file) == file;
            (recent && e.by != source.actor).then(|| e.by.author.clone())
        });
        let Some(other) = other else { return };
        let text = format!(
            "{path} was also written by {} while your command ran, so packages may be missing \
             from it. Run the install once more.",
            self.who(&other)
        );
        if let Some(agent) = self.agents.get_mut(key) {
            agent.push(Item::Todo(text));
        }
    }

    /// The version a write was most likely based on, where nobody says which.
    ///
    /// A process that read the file a moment ago may write back an old version of other people's
    /// lines. Of the versions it can have read, the one closest to the result is taken. Exactly
    /// an old version is different: somebody put it back on purpose. And whoever keeps lines that
    /// came later than a version, or has saved the file since, was not looking at that version.
    fn copy_for(&self, source: &Source, path: &str, bytes: &[u8], through: Id) -> At {
        let merged = At::merged(through);
        if bytes.len() > 1 << 20 || kinds::is_lock(path) {
            return merged;
        }
        let of = |p: &Id| self.model.edit(*p).is_some() && self.model.path_of_edit(*p) == path;
        if !self.model.files(&merged).contains_key(path)
            && let Some(last) = (1..=through).rev().find(of)
            && self.model.edit(last).is_some_and(|(e, _)| e.by == source.actor)
        {
            // Whoever deleted it makes a new one, also if that is much like the old one.
            return merged;
        }
        let versions = self.model.versions_at(path, 8, through);
        if versions.iter().any(|(_, text)| text == bytes) {
            return merged;
        }
        // The version at `pos` was current until the next event.
        let in_time =
            |pos: Id| self.model.event(pos + 1).is_none_or(|(_, meta)| meta.time >= source.since);
        let result: HashSet<&[u8]> = util::lines(bytes).into_iter().collect();
        let mut later: HashSet<Vec<u8>> = HashSet::new();
        let mut copies: Vec<(At, Vec<u8>)> = Vec::new();
        let by_keys = json::is_json(path);
        let mut since = 0;
        for (at, text) in versions {
            let own = at.pos < through
                && self.model.edit(at.pos + 1).is_some_and(|(e, _)| e.by == source.actor);
            let lines: HashSet<&[u8]> = util::lines(&text).into_iter().collect();
            let kept = later.iter().any(|l| !lines.contains(&l[..]) && result.contains(&l[..]));
            if !in_time(at.pos) || own || kept && !by_keys {
                since = if own { at.pos + 1 } else { 0 };
                break;
            }
            let fresh = lines.into_iter().filter(|l| !l.trim_ascii().is_empty());
            later.extend(fresh.map(<[u8]>::to_vec));
            copies.push((at, text));
        }
        // What one of two others had just written, before both were merged.
        copies.extend(self.model.raw(path).filter(|(at, _)| {
            in_time(at.pos)
                && at.pos >= since
                && at.plus.last().copied().unwrap_or(at.pos) <= through
        }));
        // Putting back exactly a writer's intermediate version also counts
        // as an undo, even if merged never showed that version.
        if copies.iter().any(|(_, text)| text == bytes) {
            return merged;
        }
        if by_keys {
            let far = |c: &(At, Vec<u8>)| json::distance(&c.1, bytes);
            let all: Option<Vec<usize>> = copies.iter().map(far).collect();
            if let Some(all) = all
                && let Some(i) = (0..all.len()).min_by_key(|&i| all[i])
            {
                return copies.swap_remove(i).0;
            }
        }
        // A script with the text in it may come from what the model remembers.
        if source.detail.as_ref().is_some_and(|c| c.contains("<<"))
            && let Some(know) =
                source.key.as_ref().and_then(|k| self.agents.get(k)?.knows.get(path))
        {
            let last = self.last_edit(&source.actor, path, through);
            let knows = know.copies().filter(|c| c.at.pos >= last || c.at.plus.contains(&last));
            copies.extend(knows.map(|c| (c.at.clone(), c.text.clone().into_bytes())));
        }
        self.closest(copies, path, bytes).unwrap_or(merged)
    }

    /// Somebody's own last edit of a file. They work from no version before it: what it added and
    /// is gone now was taken out.
    pub fn last_edit(&self, by: &Actor, path: &str, through: Id) -> Id {
        let file = self.model.files(&self.model.merged()).get(path).copied();
        let of = |e: &Id| {
            *e <= through
                && self.model.edit(*e).is_some_and(|(e, _)| e.by == *by && Some(e.file) == file)
        };
        self.model.edits_of(&by.branch).filter(of).max().unwrap_or(0)
    }

    /// First of the copies with the fewest lines between it and `bytes`.
    pub fn closest(&self, copies: Vec<(At, Vec<u8>)>, path: &str, bytes: &[u8]) -> Option<At> {
        if copies.len() < 2 {
            return copies.into_iter().next().map(|c| c.0);
        }
        let exact = |at: &At, text: &Vec<u8>| self.model.content(at, path).as_ref() == Some(text);
        let copies = copies.into_iter().filter(|(at, text)| exact(at, text));
        copies.min_by_key(|(_, text)| util::distance(text, bytes)).map(|c| c.0)
    }

    /// Who changed this file just now?
    fn source(&self, path: &str, bytes: Option<&[u8]>) -> Source {
        let now = util::now_ms();
        let human = || Source {
            actor: Actor {
                author: self.human.clone(),
                role: Role::Human,
                branch: self.human.clone(),
            },
            key: None,
            how: if self.opening { "init" } else { "disk" },
            detail: None,
            call: None,
            guess: false,
            may: vec![],
            // An editor may still hold the version from before a change it has not noticed.
            since: now - 30_000,
        };
        let by_shell = |s: &Shell, guess: bool| {
            let a = self.agents.get(&s.agent)?;
            Some(Source {
                actor: model::agent(&a.name, &a.branch),
                key: Some(a.key.clone()),
                how: "shell",
                detail: Some(s.detail()),
                call: Some(s.call.clone()),
                guess,
                may: vec![],
                since: s.since,
            })
        };
        // Agents of hidden branches work elsewhere, and some commands can't have written here.
        let ended = self.ended.iter().filter(|(_, paths)| paths.contains(path)).map(|(s, _)| s);
        let shells = self.shells.iter().chain(ended).filter(|s| {
            !s.confined
                && self.agents.get(&s.agent).is_some_and(|a| !self.model.is_hidden(&a.branch))
        });
        let old = || self.model.content(&self.model.merged(), path).unwrap_or_default();
        let text = |b: &[u8]| String::from_utf8_lossy(b).into_owned();
        let small = bytes.filter(|b| b.len() <= 1 << 20);
        let (before, after) = (text(&old()), small.map(text).unwrap_or_default());
        let formatted = small.is_some() && kinds::only_formatted(&before, &after);
        let change = shell::Change { path, bytes, before: &before, formatted };
        let root = &self.repo.root;
        // New lines that stand in one command's own text say more than any word does.
        let fresh: Vec<&str> = after
            .lines()
            .map(str::trim)
            .filter(|l| l.len() >= 12 && !before.contains(l))
            .take(400)
            .collect();
        let mut may: Vec<(Evidence, &Shell)> =
            shells.clone().filter_map(|s| Some((s.evidence(root, &change)?, s))).collect();
        if may.is_empty() {
            // The path is put together in a way that nobody can read.
            may = shells.filter(|s| s.has_lines(&fresh)).map(|s| (Evidence::Names, s)).collect();
        }
        let Some(best) = may.iter().map(|m| m.0).max() else { return human() };
        let may: Vec<&Shell> = may.into_iter().filter(|m| m.0 == best).map(|m| m.1).collect();
        // The person rarely saves a file in the few seconds an unknown command takes, but often
        // enough during a long one. Then it cannot be told.
        let late = best == Evidence::Unclear && may.iter().all(|s| now - s.since > 10_000);
        // A background command that may have ended before this: only its own text tells.
        let sure = |s: &Shell| best == Evidence::Exact || s.is_sure(now);
        if !late && may.iter().all(|s| s.agent == may[0].agent && sure(s)) {
            return by_shell(may[0], best < Evidence::Sweep).unwrap_or_else(human);
        }
        // `pnpm add zod` and `pnpm add jose` at once: whose word is in the new lines? What both
        // have, such as `add`, decides nothing.
        if small.is_some() && !late {
            let (old, new) = (&before, &after);
            let score = |s: &&Shell| {
                let lines = fresh.iter().filter(|l| s.command.contains(**l)).count();
                let others = may.iter().filter(|o| o.agent != s.agent);
                let others: BTreeSet<&str> = others.flat_map(|o| o.words()).collect();
                let more = |w: &&&str| new.matches(**w).count() > old.matches(**w).count();
                (lines, s.words().difference(&others).filter(more).count())
            };
            let scores: Vec<(usize, usize)> = may.iter().map(score).collect();
            let top = scores.iter().copied().max().unwrap_or_default();
            let mut first = may.iter().zip(&scores).filter(|(_, n)| **n == top && top > (0, 0));
            if let (Some((only, n)), None) = (first.next(), first.next())
                && (sure(only) || n.0 > 0)
            {
                return by_shell(only, true).unwrap_or_else(human);
            }
        }
        // One that has written the file already is more likely busy with what comes after that.
        let wrote = |s: &&&Shell| {
            let file = self.model.files(&self.model.merged()).get(path).copied();
            let here = |id: Id| {
                let edit = self.model.edit(id);
                edit.is_some_and(|(e, meta)| {
                    Some(e.file) == file && meta.call.as_deref() == Some(&s.call)
                })
            };
            file.is_some()
                && (1..=self.model.pos())
                    .rev()
                    .take_while(|p| self.model.event(*p).is_some_and(|(_, m)| m.time >= s.since))
                    .any(here)
        };
        if best >= Evidence::Reach {
            let mut left = may.iter().filter(|s| !wrote(s));
            if let Some(first) = left.next()
                && sure(first)
                && left.all(|s| s.agent == first.agent)
            {
                return by_shell(first, true).unwrap_or_else(human);
            }
        }
        let commands: Vec<String> = may.iter().map(|s| s.detail()).collect();
        let agents: Vec<_> = may.iter().filter_map(|s| self.agents.get(&s.agent)).collect();
        let names = agents.iter().map(|a| a.name.clone());
        // If it was one of a group, it belongs to the agent that started them.
        let branch = agents
            .first()
            .map(|a| model::lead_of(&a.branch))
            .filter(|b| !late && agents.iter().all(|a| model::lead_of(&a.branch) == *b));
        Source {
            actor: model::agent(UNATTRIBUTED, branch.unwrap_or(UNATTRIBUTED)),
            key: None,
            how: "shell",
            detail: Some(commands.join("\n")),
            call: None,
            guess: true,
            may: names.collect::<BTreeSet<_>>().into_iter().collect(),
            since: may.iter().map(|s| s.since).min().unwrap_or(now),
        }
    }

    // ---- harness edit tools ----

    /// Records the file as the work of the tool calls that are under way, if it is exactly what
    /// one of them, or several in a row, make of it.
    fn record_expected(&mut self, f: &Found, displaced: bool) -> bool {
        let Some((bytes, exec)) = &f.now else { return false };
        let Some(pending) = self.pending.get(&f.path) else { return false };
        let calls: Vec<_> =
            pending.iter().filter(|p| !self.model.has_call(&p.call)).take(5).cloned().collect();
        if calls.is_empty() {
            return false;
        }
        let new = calls.iter().find(|p| {
            p.tool == "Write" && p.input["content"].as_str().is_some_and(|c| c.as_bytes() == bytes)
        });
        if let Some(p) = new {
            self.record_tool(p, &f.path, None, bytes, *exec, None);
            return true;
        }
        let bases = self.model.bases(&f.path);
        for (_, base) in &bases {
            if let Some(p) =
                calls.iter().find(|p| apply_tool(&p.tool, &p.input, base).as_deref() == Some(bytes))
            {
                self.record_tool(p, &f.path, Some(base), bytes, *exec, None);
                return true;
            }
        }
        // Independent edits commute. Seeing both on disk tells us nothing
        // about which intermediate version another writer could have read.
        // Leave the live file alone until the hooks supply originalFile.
        if !displaced {
            return false;
        }
        // The file was displaced or is a tool's reported input. We need
        // its edits now. Mark them as a group so later hooks can identify
        // an intermediate version even if their actual order differed.
        let mut budget = 8 << 20;
        for (_, base) in bases {
            if calls.len() < 2 || budget == 0 {
                break;
            }
            let Some(steps) = chain(&base, &calls, bytes, &mut budget) else { continue };
            let first = self.model.pos() + 1;
            let mut before = base;
            for (p, after) in steps {
                self.record_tool(p, &f.path, Some(&before), &after, *exec, Some(first));
                before = after;
            }
            return true;
        }
        // Somebody saved the file and the tool changed it right after, before we saw the save.
        // Without what the tool did, it is that save.
        for p in &calls {
            let Some(before) = undo_tool(&p.tool, &p.input, bytes) else { continue };
            self.record_tool(p, &f.path, Some(&before), bytes, *exec, None);
            return true;
        }
        false
    }

    /// Records an edit made by a harness tool that has written the file itself. `before` is what
    /// the tool found there, if it says.
    pub fn record_tool(
        &mut self,
        p: &Pending,
        path: &str,
        before: Option<&[u8]>,
        bytes: &[u8],
        exec: bool,
        chain: Option<Id>,
    ) {
        let hash = util::hash(bytes);
        if self.tree.known(path).is_some_and(|k| k.0 == hash) {
            return; // The watcher was faster, or nothing changed.
        }
        if self.model.has_call(&p.call) {
            return;
        }
        let Some((name, branch)) =
            self.agents.get(&p.agent).map(|a| (a.name.clone(), a.branch.clone()))
        else {
            return;
        };
        let mut seen = self.model.merged();
        let current = self.model.content(&seen, path);
        if let Some(before) = before
            && !current.as_deref().is_some_and(|c| same_text(c, before))
        {
            let old = |core: &Core| {
                core.model.bases(path).into_iter().find(|(_, t)| same_text(t, before)).map(|v| v.0)
            };
            seen = match old(self) {
                // Others' changes came in between the tool's read and its write.
                Some(at) => at,
                // Somebody saved the file before the tool read it, and we had not noticed.
                None => {
                    let f = Found { path: path.into(), now: Some((before.to_vec(), exec)) };
                    let mine = self.take_pending(&p.call);
                    if !self.record_expected(&f, true) {
                        let source = self.source(path, Some(before));
                        if let Err(e) = self.record(&source, &f) {
                            eprintln!("{path}: {e:#}");
                        }
                    }
                    if let Some(p) = mine {
                        self.pending.entry(path.into()).or_default().push(p);
                    }
                    old(self).unwrap_or_else(|| self.model.merged())
                }
            };
        } else if before.is_none() && current.is_some() && p.pos < self.model.pos() {
            // The tool says there was no file. Then that is what its author had seen.
            let then = At::merged(p.pos);
            if self.model.content(&then, path).is_none() && p.tool == "Write" {
                seen = then;
            }
        }
        // A new file that somebody else has just created: its author has not seen that one, and
        // the tool does not mind.
        if p.tool == "Write"
            && self.agents.get(&p.agent).is_some_and(|a| !a.knows.contains_key(path))
            && let Some(then) = self.before_creation(path, &branch)
        {
            seen = then;
        }
        // Edit names the text it replaces, so its author knows that text. Write does not: what it
        // leaves out may be lines its author never saw.
        let knows = self.agents.get(&p.agent).and_then(|a| a.knows.get(path));
        if p.tool == "Write" && self.settles(&p.agent, path) {
            seen = self.model.merged();
        } else if p.tool == "Write"
            && let Some(know) = knows
        {
            let text = self.model.content(&seen, path).unwrap_or_default();
            let last = self.last_edit(&model::agent(&name, &branch), path, self.model.pos());
            let copies =
                know.bases(bytes).filter(|c| c.at.pos >= last || c.at.plus.contains(&last));
            let copies = copies.map(|c| (c.at.clone(), c.text.clone().into_bytes()));
            let copies = std::iter::once((seen.clone(), text)).chain(copies).collect();
            seen = self.closest(copies, path, bytes).unwrap_or(seen);
        }
        let meta = Meta {
            how: p.tool.to_lowercase(),
            call: Some(p.call.clone()),
            chain,
            ..Meta::default()
        };
        let by = model::agent(&name, &branch);
        let change = Change::Write { path, bytes, exec: Some(exec) };
        match self.apply(Some(&p.agent), &by, change, Some(&seen), meta) {
            Ok(done) => {
                self.tree.adopt(path, Some((hash, exec)));
                self.after_write(Some(&p.agent), path, &done, Some((&p.tool, &p.input)));
            }
            Err(e) => eprintln!("{path}: {e:#}"),
        }
    }

    /// The position before another branch created the file, if that is still uncommitted.
    pub fn before_creation(&self, path: &str, branch: &str) -> Option<At> {
        let file = self.model.files(&self.model.merged()).get(path).copied()?;
        let created = (1..=self.model.pos()).find(|&p| {
            self.model.edit(p).is_some_and(|(e, _)| e.file == file && e.kind == Kind::Create)
        })?;
        let (edit, _) = self.model.edit(created)?;
        let then = At::merged(created - 1);
        let others = edit.by.branch != branch && !self.model.landed.contains(&created);
        (others && self.model.content(&then, path).is_none()).then_some(then)
    }

    /// Whether an agent has been told of an open clash in this file. What it writes then is
    /// meant as the answer.
    pub fn settles(&self, key: &str, path: &str) -> bool {
        let Some(agent) = self.agents.get(key).filter(|a| !a.shown.is_empty()) else {
            return false;
        };
        self.model.clashes().iter().any(|c| c.path == path && agent.shown.contains(&c.loser))
    }

    /// Updates what the author of a write has in front of them.
    pub fn after_write(
        &mut self,
        key: Option<&str>,
        path: &str,
        done: &Done,
        tool: Option<(&str, &serde_json::Value)>,
    ) {
        for &e in &done.edits {
            self.learn_words(e, &self.model.path_of_edit(e));
        }
        let (Some(key), Some(&edit)) = (key, done.edits.last()) else { return };
        self.note_dependence(key, path, &done.edits);
        let now = self.model.merged();
        // What this imports may have changed since the agent read it. Until now that was none of
        // its business, so nobody has told it.
        let mut changed = self.imports_of(path);
        let Some(agent) = self.agents.get_mut(key) else { return };
        changed.retain(|p| {
            let know = agent.knows.get(p).filter(|k| !k.unread);
            know.is_some_and(|k| {
                self.model.content(&now, p).as_deref() != Some(k.mind.text.as_bytes())
            })
        });
        agent.watch.append(&mut changed);
        let copy = match (tool, agent.knows.get(path)) {
            // The model knows its copy and what it did to that, not what others did.
            (Some((tool @ ("Edit" | "MultiEdit" | "Patch"), input)), Some(know)) => {
                let text = apply_tool(tool, input, know.mind.text.as_bytes());
                let text = text.and_then(|t| String::from_utf8(t).ok());
                text.map(|text| Copy { at: know.mind.at.clone().plus(edit), text })
            }
            (Some(("Write", _)), _) => {
                let text = self.model.content(&done.next, path);
                let text = text.and_then(|t| String::from_utf8(t).ok());
                text.map(|text| Copy { at: done.next.clone(), text })
            }
            _ => None,
        };
        let current = || {
            let text = String::from_utf8(self.model.content(&now, path)?).ok()?;
            Some(Copy { at: now.clone(), text })
        };
        let Some(copy) = copy.or_else(current).filter(|c| c.text.len() <= 1 << 20) else {
            agent.knows.remove(path);
            return;
        };
        match agent.knows.get_mut(path) {
            Some(know) => {
                know.update(copy);
                know.unread = false;
            }
            None => {
                agent.knows.insert(path.into(), Know::new(copy));
            }
        }
        // Whatever else is new in this file is worth a line now.
        agent.watch.insert(path.into());
        self.touch(key);
        self.dirty_knows.insert((key.into(), path.into()));
    }

    /// Notes that an agent has read a version of a file.
    pub fn after_read(&mut self, key: &str, path: &str, copy: Copy, whole: bool) {
        let Some(agent) = self.agents.get_mut(key) else { return };
        // What it was going to be told of a file it had never seen, it has seen now.
        agent.knows.retain(|p, know| p != path || !know.unread);
        match agent.knows.get_mut(path) {
            Some(know) if whole => {
                know.update(copy);
                agent.watch.remove(path);
            }
            // Part of the file: a version to consider, but the rest is as it was.
            Some(know) => {
                if know.copies().all(|c| c.text != copy.text) {
                    know.older.insert(0, copy);
                    know.older.truncate(3);
                }
            }
            None => {
                agent.knows.insert(path.into(), Know::new(copy));
            }
        }
        self.dirty_knows.insert((key.into(), path.into()));
    }

    // ---- from the log to disk ----

    /// Brings everything in line with the log after the events since `from`: the project folder,
    /// private directories, notes and subscribers. `also` are paths to look at in any case.
    pub fn settle(&mut self, from: Id, also: BTreeSet<String>, by: &str) {
        let mut paths = also;
        paths.extend(std::mem::take(&mut self.stuck).into_keys());
        let mut reached = from;
        let mut changed: BTreeSet<String> = BTreeSet::new();
        // Each round can turn up bytes nobody knew of, which are recorded and merged in turn.
        for _ in 0..6 {
            paths.extend(self.model.changed(&View::Merged, reached, self.model.pos()));
            changed.append(
                &mut self
                    .model
                    .changed(&View::Merged, from, self.model.pos())
                    .into_iter()
                    .collect(),
            );
            reached = self.model.pos();
            let unknown = self.write_out(&paths);
            if unknown.is_empty() {
                break;
            }
            paths.clear();
            for old in unknown {
                if self.repo.index_locked() {
                    let mut found = vec![old.found.clone()];
                    let mut written = BTreeSet::new();
                    self.wait_for_git();
                    if let Err(e) = self.follow_head(&mut found, &mut written) {
                        eprintln!("following HEAD: {e:#}");
                    } else if found.is_empty() {
                        paths.append(&mut written);
                        old.recorded();
                        continue;
                    }
                }
                paths.insert(old.found.path.clone());
                self.record_replaced(old);
            }
        }
        self.save_disk();
        let private: Vec<String> = self.private.keys().cloned().collect();
        for branch in private {
            self.write_private(&branch);
        }
        let by = match (by, self.model.edit(self.model.pos())) {
            ("", Some((e, _))) => e.by.author.clone(),
            (by, _) => by.to_string(),
        };
        if self.model.pos() > from {
            self.tell_changes(from, &changed);
        }
        self.publish(from, &changed, &by);
    }

    // An Edit can validate on a nonempty file, read again during a truncate
    // and install a *closed* empty copy. A lease on that copy succeeds.
    // Only the tool's originalFile can distinguish it from a real empty save.
    fn awaiting_edit(&self, old: &Replaced) -> bool {
        self.pending.get(&old.found.path).is_some_and(|calls| {
            calls.iter().any(|p| {
                p.pos <= old.through
                    && p.tool == "Edit"
                    && p.input["old_string"].as_str().is_some_and(|s| !s.is_empty())
                    && !self.model.has_call(&p.call)
            })
        })
    }

    /// The saved bytes belong to the old inode. Recording them must not
    /// change what we expect to find at the path now.
    fn record_replaced(&mut self, old: Replaced) {
        let f = &old.found;
        let known = self.tree.known(&f.path).map(|(h, e)| (h.to_string(), e));
        let result = if self.record_expected(f, true) {
            Ok(())
        } else if f.now.as_ref().is_some_and(|(b, _)| b.is_empty()) && self.awaiting_edit(&old) {
            self.tree.pending_empty.push(old);
            return;
        } else {
            // The writer opened this inode before the exchange. A later
            // save, even by the same person, cannot have been its base.
            let mut source = self.source(&f.path, f.now.as_ref().map(|n| &n.0[..]));
            let through = old.through.min(self.model.pos());
            if let Some((_, meta)) = self.model.event(through) {
                source.since = source.since.min(meta.time - 30_000);
            }
            self.record_at(&source, f, through)
        };
        self.tree.adopt(&f.path, known);
        if let Err(e) = result {
            eprintln!("{}: {e:#}; kept the displaced file for recovery", f.path);
            self.stuck.insert(f.path.clone(), format!("{e:#}"));
            return;
        }
        #[cfg(test)]
        crate::recovery_tests::kill_at("recorded");
        old.recorded();
    }

    pub fn sweep(&mut self) -> Result<()> {
        let retry = self.private.iter().filter(|(_, t)| t.retry).map(|(b, _)| b.clone());
        for branch in retry.collect::<Vec<_>>() {
            self.sync_private(&branch, None);
        }
        let from = self.model.pos();
        let mut old = self.tree.sweep()?;
        // A failed, expired or unrelated tool did not explain this save.
        for r in std::mem::take(&mut self.tree.pending_empty) {
            if self.awaiting_edit(&r) {
                self.tree.pending_empty.push(r);
            } else {
                old.push(r);
            }
        }
        if !old.is_empty() {
            let paths = old.iter().map(|r| r.found.path.clone()).collect();
            for replaced in old {
                self.record_replaced(replaced);
            }
            self.settle(from, paths, "");
            self.save();
        }
        Ok(())
    }

    fn wait_for_git(&self) {
        for _ in 0..2000 {
            if !self.repo.git_at_work() {
                break;
            }
            std::thread::sleep(std::time::Duration::from_millis(5));
        }
    }

    /// Writes files whose bytes differ from merged; returns what was there and unknown.
    fn write_out(&mut self, paths: &BTreeSet<String>) -> Vec<Replaced> {
        let merged = self.model.merged();
        let files = self.model.files(&merged);
        // Deletions first, so that a directory can take a file's place.
        let (there, gone): (Vec<&String>, Vec<&String>) =
            paths.iter().partition(|p| files.contains_key(*p));
        let mut unknown = Vec::new();
        let locked = self.repo.index_locked() && self.repo.git_at_work();
        for path in gone.into_iter().chain(there) {
            if locked || self.later.contains(path) {
                self.stuck.insert(path.clone(), "a Git command is running".into());
                self.later.insert(path.clone());
                continue;
            }
            let want =
                files.get(path).map(|&f| (self.model.hash(&merged, path, f), self.model.exec(f)));
            if want == self.tree.known(path).map(|(h, e)| (h.to_string(), e)) {
                continue;
            }
            let bytes =
                want.map(|(_, e)| (self.model.content(&merged, path).unwrap_or_default(), e));
            match self.tree.put(path, bytes.as_ref().map(|(b, e)| (&b[..], *e)), merged.pos) {
                Ok(found) => unknown.extend(found),
                Err(e) => {
                    eprintln!("{path}: {e:#}");
                    self.stuck.insert(path.clone(), format!("{e:#}"));
                }
            }
        }
        unknown
    }

    pub(crate) fn save_disk(&mut self) {
        let unsaved = std::mem::take(&mut self.tree.unsaved);
        let rows: Vec<_> = unsaved
            .into_iter()
            .map(|p| {
                let now = self.tree.known(&p).map(|(h, e)| (h.to_string(), e));
                (p, now)
            })
            .collect();
        if let Err(e) = self.model.store.set_disk(self.model.pos(), &rows) {
            self.tree.unsaved.extend(rows.into_iter().map(|(p, _)| p));
            eprintln!("saving state: {e:#}");
        }
    }

    // ---- Git ----

    /// Records what Git has done to the files, and takes out what it is still doing.
    fn follow_git(&mut self, found: &mut Vec<Found>, written: &mut BTreeSet<String>) -> Result<()> {
        loop {
            self.follow_head(found, written)?;
            if found.is_empty() {
                return Ok(());
            }
            // In this order: the lock becomes the index when Git is done with the files.
            let locked = self.repo.index_locked();
            let stamp = self.repo.index_stamp();
            // Between the lock and HEAD, files are as in the new index already.
            let halfway = if locked {
                found.iter().map(|f| f.path.clone()).collect()
            } else if stamp != self.index {
                let paths: Vec<&str> = found.iter().map(|f| &f.path[..]).collect();
                if paths.len() > 500 {
                    paths.iter().map(|p| p.to_string()).collect()
                } else {
                    self.repo.staged(&paths)?
                }
            } else {
                return Ok(());
            };
            let at_work = self.repo.git_at_work();
            // It may have come to its end while we looked.
            if self.repo.head()? != self.model.head {
                continue;
            }
            // While opening, what is in the folder counts as it is. Without a list of commands
            // a young Git folder is taken for Git at work, and opening makes it young itself.
            if !at_work || self.opening && !locked {
                if !locked {
                    self.index = stamp;
                }
                return Ok(());
            }
            let sure = |f: &Found| {
                let source = self.source(&f.path, f.now.as_ref().map(|n| &n.0[..]));
                source.key.is_some() && !source.guess || self.pending.contains_key(&f.path)
            };
            let (left, own): (Vec<Found>, Vec<Found>) = std::mem::take(found)
                .into_iter()
                .partition(|f| halfway.contains(&f.path) && !sure(f));
            self.later.extend(left.into_iter().map(|f| f.path));
            *found = own;
            return Ok(());
        }
    }

    /// If HEAD moved without us, finds out which edits it contains now.
    fn follow_head(
        &mut self,
        found: &mut Vec<Found>,
        written: &mut BTreeSet<String>,
    ) -> Result<()> {
        let head = self.repo.head()?;
        if head == self.model.head {
            return Ok(());
        }
        let paths = self.repo.between(self.model.head.as_deref(), head.as_deref())?;
        let in_commit: BTreeMap<String, Option<Vec<u8>>> = paths
            .into_iter()
            .map(|p| {
                let bytes = head.as_ref().and_then(|h| self.repo.checked_out(h, &p));
                (p, bytes)
            })
            .collect();
        // Files that Git itself put there: a pull, a checkout, a reset.
        let by_git = |f: &Found| {
            in_commit.get(&f.path).is_some_and(|c| *c == f.now.as_ref().map(|n| n.0.clone()))
        };
        // A hook checking one unrelated path can be the first to see the
        // new HEAD. Account for the rest of the checkout before advancing
        // it, or the next full scan will credit those writes to a person.
        let mut missing: BTreeSet<_> = in_commit.keys().cloned().collect();
        for f in found.iter() {
            missing.remove(&f.path);
        }
        found.extend(self.tree.check(&missing).into_iter().filter(by_git));
        let git = Source {
            actor: Actor { author: "git".into(), role: Role::Upstream, branch: UPSTREAM.into() },
            key: None,
            how: "git",
            detail: head.clone(),
            call: None,
            guess: false,
            may: vec![],
            since: i64::MAX,
        };
        for f in found.extract_if(.., |f| by_git(f)) {
            self.record(&git, &f)?;
            self.later.remove(&f.path);
            written.insert(f.path);
        }
        let mut landed = BTreeSet::new();
        let merged = self.model.merged();
        let files = self.model.files(&merged);
        let before = self.model.files(&self.model.landed_at());
        let losers: BTreeSet<Id> = self
            .model
            .clashes()
            .iter()
            .flat_map(|c| c.dependents.iter().copied().chain([c.loser]))
            .collect();
        for (path, bytes) in &in_commit {
            if self.model.content(&merged, path) != *bytes {
                continue;
            }
            let file = files.get(path).or_else(|| before.get(path)).copied();
            let branches: Vec<String> = self.model.branches().cloned().collect();
            for branch in branches.iter().filter(|b| !self.model.is_hidden(b)) {
                let of_file =
                    |e: &Id| self.model.edit(*e).is_some_and(|(e, _)| Some(e.file) == file);
                let edits = self.model.unlanded(branch);
                landed.extend(edits.into_iter().filter(of_file).filter(|e| !losers.contains(e)));
            }
        }
        match &head {
            Some(head) if !landed.is_empty() => {
                self.model.land("git", &landed, head)?;
                self.publish_landing("git");
            }
            _ => self.model.move_head(head)?,
        }
        Ok(())
    }

    // ---- hidden branches ----

    /// Where the agents of a hidden branch work. One of a subagent is not inside of another's.
    pub fn private_dir(&self, branch: &str) -> std::path::PathBuf {
        self.repo.views().join(branch.replace('/', "+"))
    }

    /// Makes the directory in which a hidden branch's agents go on.
    pub fn open_private(&mut self, branch: &str) -> Result<()> {
        let dir = self.private_dir(branch);
        let key = format!("private:{branch}:");
        // Mark a new checkout before creating it. An existing, fully
        // populated checkout can be empty because its last file was deleted.
        if !dir.try_exists()? {
            self.model.store.save(&key, &None::<At>)?;
        }
        std::fs::create_dir_all(&dir).with_context(|| dir.display().to_string())?;
        mark_origin(&self.repo)?;
        let mut tree = Tree::new(
            &dir,
            &self.repo.git,
            self.repo.views().join(".tmp").join(branch.replace('/', "+")),
        )?;
        // The current branch view can be ahead of its last materialisation.
        // In particular a kill while populating a new directory must not turn
        // all the files we had yet to write into deletions.
        let checkpoint = self.model.store.load::<Option<At>>(&key)?.pop();
        if let Some(at) = checkpoint.unwrap_or_else(|| Some(self.model.home(branch))) {
            for (path, file) in self.model.files(&at) {
                tree.expect(&path, self.model.hash(&at, &path, file), self.model.exec(file));
            }
        }
        share_dependencies(&self.repo, &dir);
        let (root, to) = (self.repo.root.clone(), dir.clone());
        std::thread::spawn(move || {
            if let Err(e) = own_modules(&root, &to) {
                eprintln!("copying node_modules: {e:#}");
            }
        });
        self.private.insert(branch.into(), tree);
        self.sync_private(branch, None);
        self.write_private(branch);
        Ok(())
    }

    fn write_private(&mut self, branch: &str) {
        let at = self.model.home(branch);
        let files = self.model.files(&at);
        let Some(tree) = self.private.get_mut(branch) else { return };
        let paths: BTreeSet<String> = files.keys().chain(tree.paths()).cloned().collect();
        let mut complete = true;
        for path in paths {
            let want =
                files.get(&path).map(|&f| (self.model.hash(&at, &path, f), self.model.exec(f)));
            if want == tree.known(&path).map(|(h, e)| (h.to_string(), e)) {
                continue;
            }
            let bytes = want.map(|(_, e)| (self.model.content(&at, &path).unwrap_or_default(), e));
            match tree.put(&path, bytes.as_ref().map(|(b, e)| (&b[..], *e)), at.pos) {
                Ok(None) => {}
                // The intent owns these bytes until sync_private commits them.
                Ok(Some(_)) => tree.retry = true,
                Err(e) => {
                    complete = false;
                    eprintln!("{path} of {branch}: {e:#}");
                }
            }
        }
        if complete && !tree.unsaved.is_empty() {
            match self.model.store.save(&format!("private:{branch}:"), &Some(at)) {
                Ok(()) => tree.unsaved.clear(),
                Err(e) => eprintln!("saving private view of {branch}: {e:#}"),
            }
        }
    }

    /// Records what changed in a hidden branch's directory. Only its own agents work there.
    pub fn sync_private(&mut self, branch: &str, key: Option<&str>) {
        let Some(mut tree) = self.private.remove(branch) else { return };
        let agent = key.and_then(|k| self.agents.get(k));
        let agent = agent.or_else(|| self.agents.values().find(|a| a.branch == branch));
        let by = model::agent(agent.map_or(branch, |a| &a.name), branch);
        let from = self.model.pos();
        let old = match tree.sweep() {
            Ok(old) => old,
            Err(e) => {
                eprintln!("recovering {branch}: {e:#}");
                tree.retry = true;
                vec![]
            }
        };
        let mut found = tree.scan();
        found.sort_by_key(|f| f.now.is_some());
        let displaced = old.into_iter().map(|r| (r.found.clone(), Some(r)));
        for (f, old) in displaced.chain(found.into_iter().map(|f| (f, None))) {
            let at = self.model.home(branch);
            let meta = Meta { how: "private".into(), ..Meta::default() };
            let (change, now) = match &f.now {
                Some((bytes, exec)) => (
                    Change::Write { path: &f.path, bytes, exec: Some(*exec) },
                    Some((util::hash(bytes), *exec)),
                ),
                None => (Change::Delete { path: &f.path }, None),
            };
            match self.apply(key, &by, change, Some(&at), meta) {
                Ok(done) => {
                    for &e in &done.edits {
                        self.learn_words(e, &self.model.path_of_edit(e));
                    }
                    if let Some(old) = old {
                        old.recorded();
                    } else {
                        tree.adopt(&f.path, now);
                    }
                }
                Err(e) => eprintln!("{} of {branch}: {e:#}", f.path),
            }
        }
        self.private.insert(branch.into(), tree);
        if self.model.pos() > from {
            self.settle(from, BTreeSet::new(), "");
        }
    }

    /// Whether a program wrote a file: going by its name, a line at its top or `.gitattributes`.
    pub fn is_generated(&self, path: &str, text: &[u8]) -> bool {
        if kinds::is_lock(path) || kinds::says_generated(path, text) {
            return true;
        }
        let merged = self.model.merged();
        let dirs = path.rmatch_indices('/').map(|(i, _)| &path[..=i]).chain([""]);
        for dir in dirs {
            let rules = self.model.content(&merged, &format!("{dir}.gitattributes"));
            let rules = rules.and_then(|r| kinds::linguist_generated(&r, &path[dir.len()..]));
            if let Some(is) = rules {
                return is;
            }
        }
        false
    }

    // ---- subscribers ----

    /// From now on, every batch of changes to this view.
    pub fn subscribe(&mut self, view: ViewName) -> Receiver<Batch> {
        let (tx, rx) = channel();
        self.subscribers.push((view.clone(), self.at(&view), tx));
        rx
    }

    pub fn at(&self, view: &ViewName) -> At {
        match view {
            ViewName::Merged | ViewName::LastGood => self.model.merged(),
            ViewName::Branch(b) => self.model.branch_at(b),
        }
    }

    /// All files of a view, for whoever starts from nothing.
    pub fn snapshot(&self, view: &ViewName) -> Result<Vec<FileChange>> {
        let all = self.model.contents(&self.repo, &self.at(view))?.into_iter();
        let file = |(path, f, bytes)| FileChange {
            path,
            now: Some((bytes, self.model.exec(f))),
            removed: false,
        };
        Ok(all.map(file).collect())
    }

    pub fn publish_landing(&mut self, by: &str) {
        self.publish(self.model.pos(), &BTreeSet::new(), by);
    }

    fn publish(&mut self, from: Id, merged: &BTreeSet<String>, by: &str) {
        if self.subscribers.is_empty() {
            return;
        }
        let subscribers = std::mem::take(&mut self.subscribers);
        self.batches += 1;
        for (view, before, tx) in subscribers {
            let at = self.at(&view);
            let paths: Vec<String> = match &view {
                ViewName::Merged | ViewName::LastGood => merged.iter().cloned().collect(),
                // A landing changes the edit set even at the same log position.
                ViewName::Branch(_) => self.model.differing(&before, &at),
            };
            let files = self.model.files(&at);
            let change = |path: String| {
                let now = files.get(&path).map(|&f| {
                    (self.model.content(&at, &path).unwrap_or_default(), self.model.exec(f))
                });
                FileChange { removed: now.is_none(), path, now }
            };
            let batch = Batch {
                number: self.batches,
                from,
                at: at.clone(),
                view: match &view {
                    ViewName::Merged => "merged".into(),
                    ViewName::LastGood => "last-good".into(),
                    ViewName::Branch(b) => b.clone(),
                },
                by: by.into(),
                files: paths.into_iter().map(change).collect(),
            };
            let needed = !batch.files.is_empty() || view == ViewName::LastGood && at.pos > from;
            if !needed || tx.send(batch).is_ok() {
                self.subscribers.push((view, at, tx));
            }
        }
    }

    // ---- notes ----

    /// Puts changes and clashes on the list of every agent they concern.
    fn tell_changes(&mut self, from: Id, paths: &BTreeSet<String>) {
        let then = At::merged(from);
        let now = self.model.merged();
        let mut authors: BTreeMap<FileId, BTreeSet<String>> = BTreeMap::new();
        for (e, _) in (from + 1..=now.pos).filter_map(|p| self.model.edit(p)) {
            authors.entry(e.file).or_default().insert(e.by.author.clone());
        }
        let files = [self.model.files(&then), self.model.files(&now)];
        // New lines of code, which may begin to import something.
        let mut added: Vec<u8> = Vec::new();
        for path in paths {
            // Who changed this file, as several agents' edits may be recorded together.
            let by: BTreeSet<&String> =
                (files.iter().filter_map(|f| authors.get(f.get(path)?))).flatten().collect();
            let (old, new) = (self.model.content(&then, path), self.model.content(&now, path));
            let (old, new) = (old.unwrap_or_default(), new.unwrap_or_default());
            if old.contains(&0) || new.contains(&0) || kinds::is_lock(path) {
                continue;
            }
            let before = String::from_utf8_lossy(&old);
            let (a, b) = (util::lines(&old), util::lines(&new));
            let hunks = util::hunks(&a, &b);
            if code::kind(path).is_some() {
                let lines = hunks.iter().flat_map(|h| &b[h.new.clone()]);
                lines.for_each(|l| added.extend(l.iter().chain(b"\n")));
            }
            // Whose lines were changed, or are right next to a change?
            let blame = self.model.blame(&then, path);
            let mut owners: BTreeSet<String> = BTreeSet::new();
            for h in &hunks {
                let near = h.old.start.saturating_sub(3)..(h.old.end + 3).min(blame.len());
                for why in blame.get(near).into_iter().flatten() {
                    let edits = why.also.iter().chain([&why.edit]);
                    let edits = edits.filter(|e| !self.model.landed.contains(e));
                    owners.extend(
                        edits.filter_map(|&e| Some(self.model.edit(e)?.0.by.author.clone())),
                    );
                }
            }
            let changed =
                hunks.iter().flat_map(|h| a[h.old.clone()].iter().chain(&b[h.new.clone()]));
            let defined: BTreeSet<String> =
                changed.filter_map(|l| names::defines(path, l)).collect();
            // Moved or deleted. That concerns everybody who has changed it or imports it.
            let gone = files[0].get(path).filter(|_| !files[1].contains_key(path)).copied();
            let importers = gone.map(|_| self.importers(path)).unwrap_or_default();
            let concerned: Vec<String> = self
                .agents
                .values()
                .filter(|a| a.live() && (by.is_empty() || by.iter().any(|n| **n != a.name)))
                // A main agent hears from its own subagents.
                .filter(|a| !by.iter().all(|n| model::is_below(n, &a.name)))
                .filter(|a| {
                    owners.contains(&a.name)
                        || !self.uses(&a.branch, path, &defined, Some(&before)).is_empty()
                        || importers.contains(&a.branch)
                        || gone.is_some_and(|f| self.has_written(a, f))
                })
                .map(|a| a.key.clone())
                .collect();
            for key in concerned {
                let agent = self.agents.get_mut(&key).expect("listed above");
                if !agent.knows.contains_key(path)
                    && let Ok(text) = String::from_utf8(old.clone())
                {
                    let mut know = Know::new(Copy { at: then.clone(), text });
                    know.unread = true;
                    agent.knows.insert(path.clone(), know);
                    self.dirty_knows.insert((key.clone(), path.clone()));
                }
                agent.watch.insert(path.clone());
                self.touch(&key);
            }
        }
        self.tell_helpers(&files[0], &String::from_utf8_lossy(&added));
        let open = self.model.clashes();
        self.measure_clashes(&open);
        for c in &open {
            if self.open.get(&c.loser) == Some(&c.winners) {
                continue;
            }
            let authors = |ids: &[Id]| -> BTreeSet<(String, String)> {
                let own = ids.iter().filter(|&&w| self.model.given_to(w).is_none());
                let edits = own.filter_map(|&w| self.model.edit(w));
                let given = ids.iter().filter_map(|&w| self.model.given_to(w));
                let given = given.map(|to| (to.to_string(), to.to_string()));
                edits
                    .map(|(e, _)| (e.by.author.clone(), e.by.branch.clone()))
                    .chain(given)
                    .collect()
            };
            let lost = authors(&[c.loser]);
            let won = authors(&c.winners);
            for (sides, lost) in [(lost, true), (won, false)] {
                for (author, branch) in sides {
                    // The author, or if it is gone whoever answers for the branch.
                    let found = self.answers_for(&author).or_else(|| self.answers_for(&branch));
                    if let Some(key) = found {
                        let agent = self.agents.get_mut(&key).expect("just found");
                        agent.push(Item::Clash { loser: c.loser, lost });
                        self.touch(&key);
                    }
                }
            }
        }
        self.open = open.into_iter().map(|c| (c.loser, c.winners)).collect();
    }

    // ---- saving ----

    pub fn touch(&mut self, key: &str) {
        self.dirty_agents.insert(key.into());
    }

    pub fn save(&mut self) {
        let store = &self.model.store;
        let save = || -> Result<()> {
            for key in &self.dirty_agents {
                if let Some(a) = self.agents.get(key) {
                    store.save(&format!("agent:{key}"), a)?;
                }
            }
            for (key, path) in &self.dirty_knows {
                let at = format!("know:{key}:{path}");
                match self.agents.get(key).and_then(|a| a.knows.get(path)) {
                    Some(know) => store.save(&at, &(key, path, know))?,
                    None => store.forget(&at)?,
                }
            }
            store.save("mcp_calls", &self.calls)?;
            store.save("commands", &self.shells)?;
            if let Some(seen) = self.seen.unsaved() {
                store.save("shells", &seen)?;
            }
            store.save("issues", &self.issues)?;
            store.save("edits", &self.pending)
        };
        if let Err(e) = store.together(save) {
            eprintln!("saving state: {e:#}");
        }
        self.dirty_agents.clear();
        self.dirty_knows.clear();
        let measures = std::mem::take(&mut self.measures);
        if let Err(e) = self.model.store.add_measures(&measures) {
            eprintln!("saving measurements: {e:#}");
        }
    }

    pub fn mark_known(&mut self, key: &str, path: &str) {
        self.dirty_knows.insert((key.into(), path.into()));
    }
}

/// The order in which some of the calls turn one text into the other, with the text after each.
fn chain<'a>(
    from: &[u8],
    calls: &'a [Pending],
    to: &[u8],
    budget: &mut usize,
) -> Option<Vec<(&'a Pending, Vec<u8>)>> {
    fn go<'a>(
        from: &[u8],
        left: &[&'a Pending],
        to: &[u8],
        steps: &mut Vec<(&'a Pending, Vec<u8>)>,
        budget: &mut usize,
    ) -> bool {
        for (i, p) in left.iter().enumerate() {
            // Across all bases, try at most 512 substitutions or scan
            // 8 MiB of text, whichever comes first.
            let cost = from.len().max(16 << 10);
            if *budget < cost {
                return false;
            }
            *budget -= cost;
            let Some(text) = apply_tool(&p.tool, &p.input, from) else { continue };
            let done = text == to;
            steps.push((p, text.clone()));
            let rest: Vec<_> = [&left[..i], &left[i + 1..]].concat();
            if done || go(&text, &rest, to, steps, budget) {
                return true;
            }
            steps.pop();
        }
        false
    }
    let mut steps = Vec::new();
    go(from, &calls.iter().collect::<Vec<_>>(), to, &mut steps, budget).then_some(steps)
}

/// What a text was before an edit tool changed it, if that can be told.
fn undo_tool(tool: &str, input: &serde_json::Value, text: &[u8]) -> Option<Vec<u8>> {
    let edits = match tool {
        "Edit" => std::slice::from_ref(input),
        "MultiEdit" => input["edits"].as_array()?,
        _ => return None,
    };
    let mut before = text.to_vec();
    for e in edits.iter().rev().filter(|e| e["replace_all"] != true) {
        let (old, new) = (e["old_string"].as_str()?, e["new_string"].as_str()?);
        // A short text may be there for other reasons.
        if new.trim().len() < 4 || old.contains(new) {
            return None;
        }
        before = util::apply_edit(&before, new.as_bytes(), old.as_bytes(), false)?;
    }
    (before != text && apply_tool(tool, input, &before)? == text).then_some(before)
}

/// What an edit tool makes of a text.
pub fn apply_tool(tool: &str, input: &serde_json::Value, text: &[u8]) -> Option<Vec<u8>> {
    let one = |text: &[u8], e: &serde_json::Value| {
        let (old, new) = (e["old_string"].as_str()?, e["new_string"].as_str()?);
        let (old, new, all) = (old.as_bytes(), new.as_bytes(), e["replace_all"] == true);
        #[cfg(feature = "relay")]
        if e["lines"] == true {
            return crate::request::replace_lines(text, old, new, all);
        }
        util::apply_edit(text, old, new, all)
    };
    match tool {
        "Edit" => one(text, input),
        "MultiEdit" => {
            let mut text = text.to_vec();
            for e in input["edits"].as_array()? {
                text = one(&text, e)?;
            }
            Some(text)
        }
        "Write" => Some(input["content"].as_str()?.as_bytes().to_vec()),
        "Patch" => crate::patch::apply(input["patch"].as_str()?, text),
        _ => None,
    }
}

/// Equal, or equal but for the line endings a harness normalises.
pub fn same_text(a: &[u8], b: &[u8]) -> bool {
    a == b || {
        let plain = |t: &[u8]| t.iter().copied().filter(|&c| c != b'\r').collect::<Vec<u8>>();
        a.contains(&b'\r') != b.contains(&b'\r') && plain(a) == plain(b)
    }
}

/// Takes pairs of a file that went and one that came out of the list, where they are the same
/// file in another place.
pub fn moves(found: &mut Vec<Found>, tree: &Tree) -> Vec<(Found, Found)> {
    let mut out = Vec::new();
    let gone: Vec<Found> = found.extract_if(.., |f| f.now.is_none()).collect();
    for g in gone {
        let was = tree.known(&g.path).map(|k| k.0.to_string());
        let is_it = |f: &Found| {
            let Some((bytes, _)) = &f.now else { return false };
            tree.known(&f.path).is_none() && !bytes.is_empty() && Some(util::hash(bytes)) == was
        };
        // The same name elsewhere is the likeliest of several equal files.
        let name = |p: &str| p.rsplit('/').next().unwrap_or(p).to_string();
        let candidates = found.iter().enumerate().filter(|(_, f)| is_it(f));
        let best = candidates.min_by_key(|(_, f)| name(&f.path) != name(&g.path)).map(|(i, _)| i);
        match best {
            Some(i) => {
                let to = found.remove(i);
                out.push((g, to));
            }
            None => found.push(g),
        }
    }
    out
}

#[derive(Default)]
struct Interrupted(BTreeMap<String, BTreeSet<Option<String>>>);

impl Interrupted {
    fn contains(&self, f: &Found) -> bool {
        self.0.get(&f.path).is_some_and(|versions| {
            versions.contains(&f.now.as_ref().map(|(bytes, _)| util::hash(bytes)))
        })
    }
}

/// A process killed between appending events and checkpointing the folder may have
/// installed any intermediate merge. A tool may also have put its unmerged input
/// there. Recognise those copies *before* a queued hook can trigger another swap.
/// Do not search further back: putting an old version back is an ordinary edit.
fn resume_disk(model: &Model, tree: &mut Tree, checkpoint: Id) -> Interrupted {
    let mut possible: BTreeMap<String, BTreeSet<Option<String>>> = BTreeMap::new();
    for pos in checkpoint + 1..=model.pos() {
        let at = At::merged(pos);
        for path in model.changed(&View::Merged, pos - 1, pos) {
            let hash = model.content(&at, &path).as_deref().map(util::hash);
            possible.entry(path).or_default().insert(hash);
        }
        if let Some((edit, meta)) = model.edit(pos)
            && let Some(hash) = &meta.raw
            && let Some((path, _)) =
                model.files(&edit.seen.clone().plus(pos)).into_iter().find(|(_, f)| *f == edit.file)
        {
            possible.entry(path).or_default().insert(Some(hash.clone()));
        }
    }
    let interrupted = Interrupted(possible);
    for f in tree.check(&interrupted.0.keys().cloned().collect()) {
        if interrupted.contains(&f) {
            tree.adopt(&f.path, f.now.map(|(bytes, exec)| (util::hash(&bytes), exec)));
        }
    }
    interrupted
}

/// Whether merged is what was last written to the folder.
fn same_as_written(model: &Model) -> Result<bool> {
    let merged = model.merged();
    let now = model.files(&merged).into_iter().map(|(p, f)| {
        let hash = model.hash(&merged, &p, f);
        (p, hash)
    });
    let now: BTreeMap<String, String> = now.collect();
    let disk = model.store.disk()?;
    Ok(now == disk.into_iter().map(|(p, hash, _)| (p, hash)).collect())
}

/// Lets `cfork` run inside a view's directory find the repository.
pub fn mark_origin(repo: &Repo) -> Result<()> {
    std::fs::create_dir_all(repo.views())?;
    std::fs::write(repo.views().join(".origin"), repo.root.as_os_str().as_encoded_bytes())?;
    Ok(())
}

/// Lets a view's directory use the project's installed dependencies.
pub fn share_dependencies(repo: &Repo, dir: &std::path::Path) {
    for name in ["node_modules", ".venv", "venv", ".env", ".env.local"] {
        let (from, to) = (repo.root.join(name), dir.join(name));
        if from.exists() && std::fs::symlink_metadata(&to).is_err() {
            let _ = std::os::unix::fs::symlink(&from, &to);
        }
    }
}

/// `ln -s` run twice leaves a link to a `node_modules` in itself. There it is harmless, but in a
/// copy it leads back to the original, and Node loads the same package twice.
pub fn drop_link_back(modules: &std::path::Path) -> std::io::Result<()> {
    let link = modules.join("node_modules");
    if link.read_link().is_ok_and(|to| to.is_absolute()) {
        std::fs::remove_file(link)?;
    }
    Ok(())
}

/// Gives a view's directory a `node_modules` of its own in place of the link. For Node the link
/// is enough, but Turbopack refuses links that lead out of a project, and what a build or an
/// install writes there is nobody else's business. Takes seconds, so not for a daemon to wait for.
pub fn own_modules(root: &std::path::Path, dir: &std::path::Path) -> Result<()> {
    let (from, to) = (root.join("node_modules"), dir.join("node_modules"));
    if !from.is_dir() {
        return Ok(());
    }
    let beside = |end: &str| {
        let mut path = dir.as_os_str().to_owned();
        path.push(end);
        std::path::PathBuf::from(path)
    };
    // Two agents may check the same view.
    let lock = std::fs::File::create(beside(".modules-lock"))?;
    rustix::fs::flock(&lock, rustix::fs::FlockOperation::LockExclusive)?;
    // Every install changes one of these.
    let marks = ["", ".modules.yaml", ".package-lock.json", ".yarn-state.yml", ".yarn-integrity"];
    let time = |f: &&str| std::fs::metadata(from.join(f)).and_then(|m| m.modified()).ok();
    let state = format!("{:?}", marks.iter().map(time).collect::<Vec<_>>());
    let is_copy = std::fs::symlink_metadata(&to).is_ok_and(|m| m.is_dir());
    if is_copy && std::fs::read_to_string(beside(".modules")).is_ok_and(|s| s == state) {
        return Ok(drop_link_back(&to)?);
    }
    let new = beside(".modules-new");
    let _ = std::fs::remove_dir_all(&new);
    let how = if cfg!(target_os = "macos") { "-c" } else { "--reflink=auto" };
    let copied =
        std::process::Command::new("cp").arg("-a").arg(how).arg(&from).arg(&new).output()?;
    if !copied.status.success() {
        let _ = std::fs::remove_dir_all(&new);
        anyhow::bail!("{}", String::from_utf8_lossy(&copied.stderr).trim());
    }
    drop_link_back(&new)?;
    if is_copy {
        std::fs::remove_dir_all(&to)?;
    } else if std::fs::symlink_metadata(&to).is_ok() {
        std::fs::remove_file(&to)?;
    }
    std::fs::rename(&new, &to)?;
    Ok(std::fs::write(beside(".modules"), state)?)
}
