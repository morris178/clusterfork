//! The log, the write rule and the queries.

use crate::event::*;
use crate::look::{Look, colliding};
use crate::text;
use crate::weave::{Fate, File, HunkIx, LineIx, Resolved, Sel, Winner};
use std::collections::{BTreeMap, BTreeSet, HashMap};
use std::fmt;

/// Base files plus a log. Everything but the log is an index that `replay` rebuilds.
#[derive(Default)]
pub struct Engine {
    log: Vec<Event>,
    pub(crate) files: Vec<File>,
    /// Every path a file ever had in any view, with the line that holds it.
    pub(crate) claims: BTreeMap<String, BTreeSet<(usize, LineIx)>>,
    /// Files that ever had a path colliding with another file's.
    pub(crate) contested: BTreeSet<usize>,
    switches: Vec<(Id, BTreeSet<Target>)>,
    // Only switch states under which someone actually wrote affect return order:
    // the switch, its state and the edits written while it was the last one.
    periods: Vec<(Id, BTreeSet<Target>, Vec<Id>)>,
    yields: Vec<Id>,
    /// Where each edit is: file, and index in that file's edits.
    edits: HashMap<Id, (usize, usize)>,
}

/// What a write did. `edits` is empty if it changed nothing; a rename onto an existing file is two:
/// the rename, then the delete.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Written {
    pub edits: Vec<Id>,
    /// What the author has in front of them now: pass it to their next write unless they re-read.
    pub next: At,
    /// Open clashes in merged that involve these edits, or that they opened or changed.
    pub clashes: Vec<Clash>,
    /// Edits to the file that are in merged and that the author had not seen.
    pub unseen: Vec<Id>,
}

/// An unresolved loss or a warning about a partial put-back or mixed binary.
/// For a warning both sides stay visible and Applied pending resolution.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Clash {
    pub loser: Id,
    /// 0 stands for a base path or base content.
    pub winners: Vec<Id>,
    /// Edits that are left out because they build on what the loser lost.
    pub dependents: Vec<Id>,
    /// The loser's file. The winner's is another one if they clash over a path.
    pub file: FileId,
    /// Disputed path, or the file's current name for a content clash.
    pub path: String,
    /// What each side put there. Empty for a deletion, and for the winner of a path.
    pub winner_lines: Vec<Line>,
    pub loser_lines: Vec<Line>,
    /// Affected ops, dependents included (edit, index of the op).
    pub ops: Vec<(Id, u32)>,
}

/// What became of one op in a view.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Status {
    /// Its edit is hidden, builds on a hidden edit, or is not part of the view.
    Absent,
    Applied,
    Lost {
        to: Id,
    },
    /// It had lost, and this edit settled the clash.
    Settled {
        by: Id,
    },
    Withdrawn,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Why {
    pub line: LineRef,
    /// 0 for base.
    pub edit: Id,
    /// Other edits that made the identical change.
    pub also: Vec<Id>,
    pub replaced: Vec<Line>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Error {
    /// The author's copy has no file at this path.
    NotFound(String),
    /// In the author's copy the path runs through a file, or is a directory.
    Blocked(String),
    /// The copy names a position or edits that do not exist.
    BadCopy,
    NoSuchEdit(Id),
    NoSuchClash,
    /// Replay: this event does not fit the log before it.
    BadEvent(Id),
}

impl fmt::Display for Error {
    fn fmt(&self, f: &mut fmt::Formatter) -> fmt::Result {
        match self {
            Error::NotFound(p) => write!(f, "no file at {p} in the copy that was read"),
            Error::Blocked(p) => {
                write!(f, "{p:?} is invalid or conflicts with a file or directory")
            }
            Error::BadCopy => write!(f, "the copy names a position or edit that does not exist"),
            Error::NoSuchEdit(id) => write!(f, "event {id} is not an edit"),
            Error::NoSuchClash => write!(f, "no such open clash"),
            Error::BadEvent(id) => write!(f, "event {id} does not fit the log before it"),
        }
    }
}

impl std::error::Error for Error {}

/// A clash in the making.
#[derive(Default)]
struct Sides {
    winners: BTreeSet<Id>,
    /// The actual slot at the time of the dispute, even if the holder moves on.
    blocked: Option<LineIx>,
    won: BTreeSet<HunkIx>,
    /// The loser's own, then those that build on them.
    lost: BTreeSet<HunkIx>,
    also: BTreeSet<HunkIx>,
}

/// Relative worktree paths only. Keep the metadata directory out at every depth.
pub fn valid_path(path: &str) -> bool {
    !path.contains('\0') && path.split('/').all(|p| !matches!(p, "" | "." | ".." | ".git"))
}

fn check_path(path: &str) -> Result<(), Error> {
    if valid_path(path) { Ok(()) } else { Err(Error::Blocked(path.to_owned())) }
}

/// A view whose files can be read one after the other.
pub struct Reader<'a>(Look<'a>);

impl Reader<'_> {
    pub fn text(&self, path: &str) -> Option<Vec<u8>> {
        self.0.locate(path).map(|(f, r)| self.0.content(f, &r))
    }

    /// The content, and where each of its lines comes from.
    pub fn blame(&self, path: &str) -> Option<(Vec<u8>, Vec<Why>)> {
        let (f, r) = self.0.locate(path)?;
        Some((self.0.content(f, &r), self.0.engine.origins(f, &r)))
    }
}

impl Engine {
    pub fn new(base: impl IntoIterator<Item = (String, Vec<u8>)>) -> Self {
        Self::try_new(base).expect("invalid base path")
    }

    pub fn try_new(base: impl IntoIterator<Item = (String, Vec<u8>)>) -> Result<Self, Error> {
        let mut engine = Engine::default();
        let mut sorted = BTreeMap::new();
        for (path, content) in base {
            check_path(&path)?;
            if colliding(&sorted, &path).next().is_some() {
                return Err(Error::Blocked(path));
            }
            sorted.insert(path, content);
        }
        for (path, content) in sorted {
            engine.files.push(File::base(&path, text::split(&content)));
            engine.claims.entry(path).or_default().insert((engine.files.len() - 1, 0));
        }
        Ok(engine)
    }

    pub fn replay(
        base: impl IntoIterator<Item = (String, Vec<u8>)>,
        log: impl IntoIterator<Item = Event>,
    ) -> Result<Self, Error> {
        let mut engine = Engine::try_new(base)?;
        for event in log {
            engine.append(event)?;
        }
        Ok(engine)
    }

    pub fn versioned_log(&self) -> VersionedLog {
        VersionedLog { rules_version: RULES_VERSION, events: self.log.clone() }
    }

    pub fn replay_versioned(
        base: impl IntoIterator<Item = (String, Vec<u8>)>,
        log: VersionedLog,
    ) -> Result<Self, Error> {
        if log.rules_version != RULES_VERSION {
            return Err(Error::BadEvent(0));
        }
        Self::replay(base, log.events)
    }

    pub fn log(&self) -> &[Event] {
        &self.log
    }

    /// The position after the last event.
    pub fn head(&self) -> Id {
        self.log.len() as Id
    }

    pub fn edit(&self, id: Id) -> Option<&Edit> {
        match self.log.get(id.checked_sub(1)? as usize)? {
            Event::Edit(e) => Some(e),
            _ => None,
        }
    }

    // ---- writing ----

    /// Records that `by` wrote `content` to `path` after reading `read` (`None`: they never did).
    pub fn write(
        &mut self,
        by: &Actor,
        path: &str,
        content: &[u8],
        read: Option<&At>,
    ) -> Result<Written, Error> {
        self.write_shown(by, path, content, read, &[])
    }

    /// Like `write`, naming the losing edits whose clashes this author was shown.
    pub fn write_shown(
        &mut self,
        by: &Actor,
        path: &str,
        content: &[u8],
        read: Option<&At>,
        shown: &[Id],
    ) -> Result<Written, Error> {
        check_path(path)?;
        let seen = self.copy(by, read)?;
        let look = self.look(&seen);
        let new = text::split(content);
        let (file, kind, ops) = if let Some((f, r)) = look.locate(path) {
            let file = &self.files[f];
            let shown = file.shown(&r);
            let old: Vec<&Line> = shown.iter().map(|&l| file.text(l)).collect();
            if text::join(&old) == content {
                return Ok(self.written(vec![], seen));
            }
            let refs = |lines: &[LineIx]| lines.iter().map(|&l| file.lines[l].id).collect();
            let blob = |l: &Line| text::is_binary(l);
            if text::is_binary(content) || old.iter().any(|l| blob(l)) {
                let op = Op { delete: refs(&shown), insert: new, ..Op::default() };
                (f, Kind::Binary, vec![op])
            } else {
                let op = |(old, new_range): (std::ops::Range<usize>, std::ops::Range<usize>)| Op {
                    after: (old.is_empty() && old.start > 0)
                        .then(|| file.lines[shown[old.start - 1]].id),
                    delete: refs(&shown[old]),
                    insert: new[new_range].to_vec(),
                    ..Op::default()
                };
                (f, Kind::Text, text::diff(&old, &new).into_iter().map(op).collect())
            }
        } else {
            self.unblocked(&look, path, None)?;
            let op = |insert| Op { delete: vec![], insert, ..Op::default() };
            let ops = vec![op(vec![path.as_bytes().into()]), op(new)];
            // The same file created twice is one file, as the same line inserted twice is one line.
            let same = |&&(f, _): &&(usize, LineIx)| {
                let r = look.file(f);
                self.files[f].recreates(&ops, &r)
            };
            let twin = self.claims.get(path).and_then(|c| c.iter().find(same));
            (twin.map_or(self.files.len(), |t| t.0), Kind::Create, ops)
        };
        self.push_edit(by, file, kind, seen, (read.is_none(), shown), ops)
    }

    pub fn delete(&mut self, by: &Actor, path: &str, read: Option<&At>) -> Result<Written, Error> {
        self.delete_shown(by, path, read, &[])
    }

    /// Like `delete`, naming the losing edits whose clashes this author was shown.
    pub fn delete_shown(
        &mut self,
        by: &Actor,
        path: &str,
        read: Option<&At>,
        shown: &[Id],
    ) -> Result<Written, Error> {
        check_path(path)?;
        let seen = self.copy(by, read)?;
        let (file, line) = self.path_ref(&seen, path)?;
        let op = Op { delete: vec![line], insert: vec![], ..Op::default() };
        self.push_edit(by, file, Kind::Delete, seen, (read.is_none(), shown), vec![op])
    }

    /// If the author's copy has a file at `to`, that file is deleted.
    pub fn rename(
        &mut self,
        by: &Actor,
        from: &str,
        to: &str,
        read: Option<&At>,
    ) -> Result<Written, Error> {
        self.rename_shown(by, from, to, read, &[])
    }

    /// Like `rename`, naming the losing edits whose clashes this author was shown.
    pub fn rename_shown(
        &mut self,
        by: &Actor,
        from: &str,
        to: &str,
        read: Option<&At>,
        shown: &[Id],
    ) -> Result<Written, Error> {
        check_path(from)?;
        check_path(to)?;
        let seen = self.copy(by, read)?;
        let (file, line) = self.path_ref(&seen, from)?;
        if from == to {
            return Ok(self.written(vec![], seen));
        }
        self.unblocked(&self.look(&seen), to, Some(file))?;
        let replaced = self.path_ref(&seen, to).ok();
        let op = Op { delete: vec![line], insert: vec![to.as_bytes().into()], ..Op::default() };
        let renamed = self.push_edit(
            by,
            file,
            Kind::Rename,
            seen.clone(),
            (read.is_none(), shown),
            vec![op],
        )?;
        let Some((old, line)) = replaced else { return Ok(renamed) };
        // Second, so that others who had lost the path to the old file do not get it in between.
        let op = Op { delete: vec![line], insert: vec![], ..Op::default() };
        let deleted =
            self.push_edit(by, old, Kind::Delete, seen, (read.is_none(), shown), vec![op])?;
        let edits = vec![renamed.edits[0], deleted.edits[0]];
        Ok(self.written(edits, renamed.next.plus(deleted.edits[0])))
    }

    /// Takes the target, and everything that builds on it, out of merged.
    pub fn hide(&mut self, by: &str, target: Target) -> Result<Id, Error> {
        self.append(Event::Hide { by: by.into(), target })
    }

    pub fn unhide(&mut self, by: &str, target: Target) -> Result<Id, Error> {
        self.append(Event::Unhide { by: by.into(), target })
    }

    /// Withdraws what `loser` lost in merged, along with what its branch had built on that.
    pub fn yield_clash(&mut self, by: &str, loser: Id) -> Result<Id, Error> {
        let clashes = self.clashes(&At::merged(self.head()));
        let clash = clashes.into_iter().find(|c| c.loser == loser);
        let Clash { mut ops, winners, .. } = clash.ok_or(Error::NoSuchClash)?;
        let branch = |id| self.edit(id).map(|e| &e.by.branch);
        ops.retain(|&(id, _)| branch(id) == branch(loser));
        let winners = self.yield_winners(&ops, &winners);
        self.append(Event::Yield { by: by.into(), loser, winners, ops })
    }

    // One edit can lose two independent ops to different winners.
    // Hiding one of them must release just the corresponding withdrawal.
    fn yield_winners(&self, ops: &[OpRef], all: &[Id]) -> Vec<Vec<Id>> {
        let look = self.look(&At::merged(self.head()));
        ops.iter()
            .map(|&(id, n)| {
                let (f, e) = self.edits[&id];
                let file = &self.files[f];
                let r = look.file(f);
                let h = file.edits[e].hunks.start + n as usize;
                let Fate::Lost { root, to, by } = r.fate[h] else {
                    return all.to_vec(); // advisory clash
                };
                let mut winners = BTreeSet::from([to]);
                if let Winner::Hunk(_) = by
                    && let Some(v) = r.opponents.get(&root)
                {
                    winners.extend(v.iter().map(|&x| file.id_of(x)));
                }
                winners.into_iter().collect()
            })
            .collect()
    }

    /// Where a branch's author works: merged, or their own branch view while the branch is hidden.
    pub fn home(&self, branch: &str) -> At {
        let at = At::merged(self.head());
        if self.sel(&at).hidden.contains(&Target::Branch(branch.into())) {
            return At::branch(branch, self.head());
        }
        at
    }

    fn copy(&self, by: &Actor, read: Option<&At>) -> Result<At, Error> {
        let at = read.cloned().unwrap_or_else(|| self.home(&by.branch));
        let ok = at.pos <= self.head() && at.plus.iter().all(|&id| self.edit(id).is_some());
        if ok { Ok(at) } else { Err(Error::BadCopy) }
    }

    fn path_ref(&self, at: &At, path: &str) -> Result<(usize, LineRef), Error> {
        let (f, r) = self.look(at).locate(path).ok_or_else(|| Error::NotFound(path.into()))?;
        let line = self.files[f].path_line(&r).expect("located by it");
        Ok((f, self.files[f].lines[line].id))
    }

    /// On a disk this path could not be written. `moving` is a file that will be out of the way.
    fn unblocked(&self, look: &Look, path: &str, moving: Option<usize>) -> Result<(), Error> {
        let blocks = |&(f, l): &(usize, LineIx)| {
            Some(f) != moving
                && self.files[f].path_text(l) != path
                && self.files[f].path_line(&look.file(f)) == Some(l)
        };
        let blocked = colliding(&self.claims, path).flatten().any(blocks);
        if blocked { Err(Error::Blocked(path.into())) } else { Ok(()) }
    }

    fn push_edit(
        &mut self,
        by: &Actor,
        file: usize,
        kind: Kind,
        seen: At,
        (blind, shown): (bool, &[Id]),
        ops: Vec<Op>,
    ) -> Result<Written, Error> {
        let file = FileId(file as u32);
        let edit = Edit { by: by.clone(), file, kind, seen: seen.clone(), blind, ops };
        let id = self.append_shown(Event::Edit(edit), shown)?;
        Ok(self.written(vec![id], seen.plus(id)))
    }

    fn written(&self, edits: Vec<Id>, next: At) -> Written {
        let merged = self.look(&At::merged(self.head()));
        let files: BTreeSet<usize> = edits.iter().map(|id| self.edits[id].0).collect();
        let copy = self.sel(&next);
        let unseen = files.iter().flat_map(|&f| {
            let file = &self.files[f];
            let (now, seen) = (file.active(&merged.sel), file.active(&copy));
            let unseen = move |&e: &usize| now[e] && !seen[e];
            (0..file.edits.len()).filter(unseen).map(|e| file.edits[e].id)
        });
        let unseen = unseen.collect();
        // Files that dispute paths affect each other, and nothing else does.
        let files: Vec<usize> = if files.is_disjoint(&self.contested) {
            files.into_iter().collect()
        } else {
            files.union(&self.contested).copied().collect()
        };
        let before = edits.first().map_or(self.head(), |id| id - 1);
        let before = self.clashes_in(&self.look(&At::merged(before)), files.iter().copied());
        let mut clashes = self.clashes_in(&merged, files);
        let party = |c: &Clash| {
            let mut all = c.winners.iter().chain(&c.dependents).chain([&c.loser]);
            all.any(|id| edits.contains(id))
        };
        clashes.retain(|c| party(c) || !before.contains(c));
        Written { edits, next, clashes, unseen }
    }

    // ---- the log ----

    /// Adds one event and updates the index. The only way anything changes.
    fn append(&mut self, event: Event) -> Result<Id, Error> {
        self.append_shown(event, &[])
    }
    fn append_shown(&mut self, mut event: Event, shown: &[Id]) -> Result<Id, Error> {
        let id = self.head() + 1;
        let hide = matches!(event, Event::Hide { .. });
        match &mut event {
            Event::Edit(e) => {
                self.index_edit(id, e, shown)?;
                if let Some((time, state)) = self.switches.last() {
                    match self.periods.last_mut() {
                        Some((t, _, ids)) if t == time => ids.push(id),
                        _ => self.periods.push((*time, state.clone(), vec![id])),
                    }
                }
            }
            Event::Hide { target, .. } | Event::Unhide { target, .. } => {
                if let Target::Edit(e) = target {
                    self.edits.get(e).ok_or(Error::NoSuchEdit(*e))?;
                }

                let mut state = self.switches.last().map(|(_, s)| s.clone()).unwrap_or_default();
                if if hide { state.insert(target.clone()) } else { state.remove(target) } {
                    self.switches.push((id, state));
                }
            }
            Event::Yield { loser, winners, ops, .. } => {
                if !ops.iter().any(|(i, _)| i == loser)
                    || ops
                        .iter()
                        .any(|&(i, n)| self.edit(i).and_then(|e| e.ops.get(n as usize)).is_none())
                {
                    return Err(Error::BadEvent(id));
                }
                if winners.is_empty() {
                    // Older logs did not store the witnesses.
                    let clash = self
                        .clashes(&At::merged(id - 1))
                        .into_iter()
                        .find(|c| c.loser == *loser)
                        .ok_or(Error::BadEvent(id))?;
                    *winners = self.yield_winners(ops, &clash.winners);
                }
                if winners.len() != ops.len()
                    || winners.iter().any(Vec::is_empty)
                    || winners.iter().flatten().any(|&w| w != 0 && self.edit(w).is_none())
                {
                    return Err(Error::BadEvent(id));
                }
                self.yields.push(id);
            }
        }
        self.log.push(event);
        Ok(id)
    }

    fn index_edit(&mut self, id: Id, e: &mut Edit, shown: &[Id]) -> Result<(), Error> {
        let bad = Error::BadEvent(id);
        let counts: Vec<_> = e.ops.iter().map(|o| (o.delete.len(), o.insert.len())).collect();
        let shape = match e.kind {
            Kind::Create => matches!(counts[..], [(0, 1), (0, 1..)]),
            Kind::Delete => counts == [(1, 0)],
            Kind::Rename => counts == [(1, 1)],
            Kind::Text => !e.ops.is_empty() && !counts.contains(&(0, 0)),
            Kind::Binary => matches!(counts[..], [(_, 1..)]),
        };
        let f = e.file.0 as usize;
        let new = f == self.files.len() && e.kind == Kind::Create;
        let copy = e.seen.pos < id && e.seen.plus.iter().all(|p| self.edits.contains_key(p));
        if !shape || !copy || !new && f >= self.files.len() {
            return Err(bad);
        }
        let path = match e.kind {
            Kind::Create | Kind::Rename => Some(
                String::from_utf8(e.ops[0].insert[0].to_vec()).map_err(|_| Error::BadEvent(id))?,
            ),
            _ => None,
        };

        if path.as_deref().is_some_and(|p| !valid_path(p)) {
            return Err(Error::BadEvent(id));
        }
        // The second half of a rename onto a file: what the first half changed is not news.
        let paired = e.kind == Kind::Delete
            && matches!(self.log.last(), Some(Event::Edit(r))
                if r.kind == Kind::Rename && r.by == e.by && r.seen == e.seen && r.file != e.file
                   && self.files[f].paths.iter().any(|&l| self.files[f].lines[l].id == e.ops[0].delete[0]
                    && self.files[f].text(l) == &r.ops[0].insert[0]));
        let record = e.ops[0].context.is_none();
        let valid_op = |(i, n): OpRef| self.edit(i).is_some_and(|x| (n as usize) < x.ops.len());
        for (n, op) in e.ops.iter().enumerate() {
            if op.context.is_none() != record
                || record && (op.same.is_some() || !op.restores.is_empty())
                || e.kind != Kind::Text && !op.restores.is_empty()
            {
                return Err(bad);
            }
            if let Some(c) = &op.context
                && (c.paired.is_some_and(|m| !paired || m != id - 1)
                    || (n != 0 && !c.path_losses.is_empty())
                    || c.path_losses
                        .iter()
                        .any(|&(op, w)| !valid_op(op) || w != 0 && self.edit(w).is_none())
                    || c.decisions.iter().any(|&(_, w)| w != 0 && self.edit(w).is_none())
                    || c.unconfirmed.iter().any(|op| !c.decisions.iter().any(|d| d.0 == *op))
                    || c.concurrent.iter().any(|i| !self.edits.contains_key(i))
                    || c.saw.iter().any(|&op| !valid_op(op))
                    || !c.saw.is_sorted()
                    || !c.concurrent.is_sorted())
            {
                return Err(bad);
            }
        }
        let before = id - 1 - Id::from(paired);
        let (seen, now) = (self.look(&e.seen), self.look(&At::merged(before)));
        let mut contested = BTreeSet::new();
        for &(other, _) in path.iter().flat_map(|p| colliding(&self.claims, p)).flatten() {
            if other != f {
                contested.extend([f, other]);
            }
        }
        let mut path_losses = Vec::new();
        if record && self.contested.contains(&f) {
            for &g in &self.contested {
                let file = &self.files[g];
                for (h, fate) in seen.file(g).fate.into_iter().enumerate() {
                    if let Fate::Lost { to, by: Winner::File(w), .. } = fate
                        && w == f
                        && (file.edits[file.hunks[h].edit].branch == e.by.branch
                            || e.by.role == Role::Human
                            || shown.contains(&file.id_of(h)))
                    {
                        path_losses.push((file.op_ref(h), to));
                    }
                }
            }
        }
        let mut empty = File::default();
        let nothing = Resolved::default();
        let (s, n) = if new { (None, None) } else { (Some(seen.file(f)), Some(now.file(f))) };
        let file = if new { &mut empty } else { &mut self.files[f] };
        let first = file.hunks.len();
        file.add(id, e, s.as_ref().unwrap_or(&nothing), n.as_ref().unwrap_or(&nothing), shown)?;
        if record {
            let c = e.ops[0].context.as_mut().unwrap();
            c.path_losses = path_losses;
            if paired {
                c.paired = Some(id - 1);
            }
        }
        let place = (f, file.edits.len() - 1);
        if let Some(path) = path {
            let line = file.hunks[first].insert[0];
            self.claims.entry(path).or_default().insert((f, line));
        }
        if new {
            self.files.push(empty);
        }
        self.contested.extend(contested);
        self.edits.insert(id, place);
        Ok(())
    }

    // ---- views ----

    fn sel(&self, at: &At) -> Sel {
        let n = self.switches.partition_point(|(id, _)| *id <= at.pos);
        let last = self.switches[..n].last();
        let hidden = last.map(|(_, s)| s.clone()).unwrap_or_default();
        let mut sel = Sel { at: at.clone(), hidden, ..Sel::default() };
        if !self.yields.is_empty() {
            let merged =
                Sel { at: At::merged(at.pos), hidden: sel.hidden.clone(), ..Sel::default() };
            for &i in self.yields.iter().take_while(|&&i| i <= at.pos) {
                let Event::Yield { winners, ops, .. } = &self.log[i as usize - 1] else {
                    unreachable!()
                };
                for (&op, won) in ops.iter().zip(winners) {
                    if won.iter().any(|&w| self.participates(&merged, w)) {
                        sel.withdrawn.insert(op);
                    }
                }
            }
        }
        if matches!(at.view, View::Merged) && !self.periods.is_empty() {
            let active: Vec<Vec<bool>> = self.files.iter().map(|file| file.active(&sel)).collect();
            // A write that is hidden, or builds on what is, counts as never made. So does the
            // state it was written under, unless something written then is still in the view.
            let wrote = |ids: &[Id]| {
                ids.iter()
                    .take_while(|&&id| id <= at.pos)
                    .any(|id| self.edits.get(id).is_some_and(|&(f, e)| active[f][e]))
            };
            let mut periods: Vec<(Id, &BTreeSet<Target>)> = Vec::new();
            for (time, state, ids) in self.periods.iter().take_while(|(t, ..)| *t <= at.pos) {
                if periods.last().map_or(!state.is_empty(), |(_, prev)| *prev != state)
                    && wrote(ids)
                {
                    periods.push((*time, state));
                }
            }
            let last = last.map(|(time, state)| (*time, state));
            for (file, active) in self.files.iter().zip(&active) {
                if file.edits.is_empty() {
                    continue;
                }
                let mut past = Sel::default();
                let mut away = vec![None; active.len()];
                for &(time, state) in periods.iter().chain(&last) {
                    if past.hidden == *state {
                        continue;
                    }
                    past.hidden.clone_from(state);
                    // A branch returns behind all competing work done in its
                    // absence, even if it wrote its own change later still.
                    let then = file.restrict(&past, active);
                    for (i, e) in file.edits.iter().enumerate().filter(|(i, _)| active[*i]) {
                        if !then[i] {
                            away[i].get_or_insert(time);
                        } else if let Some(start) = away[i].take()
                            && e.id < time
                        {
                            sel.returns.entry(e.id).or_default().push(start..time);
                        }
                    }
                }
            }
        }
        sel
    }

    pub(crate) fn participates(&self, sel: &Sel, id: Id) -> bool {
        id == 0 || self.edits.get(&id).is_some_and(|&(f, e)| self.files[f].active(sel)[e])
    }

    pub(crate) fn look(&self, at: &At) -> Look<'_> {
        Look::new(self, self.sel(at))
    }

    /// For many files of one view. To begin with it takes as long as one of them.
    pub fn reader(&self, at: &At) -> Reader<'_> {
        Reader(self.look(at))
    }

    /// Where a file is in a view.
    pub fn path_in(&self, at: &At, file: FileId) -> Option<String> {
        let look = self.look(at);
        let f = self.files.get(file.0 as usize)?;
        let line = f.path_line(&look.file(file.0 as usize))?;
        Some(f.path_text(line).to_string())
    }

    /// The content of the file at `path` in a view.
    pub fn render(&self, at: &At, path: &str) -> Option<Vec<u8>> {
        let look = self.look(at);
        look.locate(path).map(|(f, r)| look.content(f, &r))
    }

    /// All files in a view.
    pub fn files(&self, at: &At) -> BTreeMap<String, FileId> {
        let tree = self.look(at).tree();
        tree.into_iter().map(|(p, f)| (p.to_string(), FileId(f as u32))).collect()
    }

    /// The paths whose bytes differ between two positions of a view, including files that came or
    /// went.
    pub fn changed(&self, view: &View, from: Id, to: Id) -> Vec<String> {
        let a = self.look(&At::new(view.clone(), from));
        let b = self.look(&At::new(view.clone(), to));
        let (tree_a, tree_b) = (a.tree(), b.tree());
        let paths: BTreeSet<&str> = tree_a.keys().chain(tree_b.keys()).copied().collect();
        let between = |id: Id| from.min(to) < id && id <= from.max(to);
        let touched = |f: usize| {
            let file = &self.files[f];
            file.edits.iter().any(|e| {
                between(e.id)
                    || a.sel.hides(e) != b.sel.hides(e)
                    || a.sel.returns.get(&e.id) != b.sel.returns.get(&e.id)
            }) || a.sel.withdrawn != b.sel.withdrawn
        };
        let differs = |path: &&str| match (tree_a.get(path), tree_b.get(path)) {
            (Some(&f), Some(&g)) => {
                (f != g || touched(f)) && a.content(f, &a.file(f)) != b.content(g, &b.file(g))
            }
            _ => true,
        };
        paths.into_iter().filter(differs).map(String::from).collect()
    }

    // ---- questions ----

    /// Edits that `id` builds on, transitively.
    pub fn dependencies(&self, id: Id) -> Result<BTreeSet<Id>, Error> {
        let &(f, e) = self.edits.get(&id).ok_or(Error::NoSuchEdit(id))?;
        let edits = &self.files[f].edits;
        let mut on = vec![false; e + 1];
        on[e] = true;
        for i in (0..=e).rev() {
            if on[i] {
                edits[i].deps.iter().for_each(|&d| on[d] = true);
            }
        }
        Ok((0..e).filter(|&i| on[i]).map(|i| edits[i].id).collect())
    }

    /// Edits that build on `id`, transitively.
    pub fn dependents(&self, id: Id) -> Result<BTreeSet<Id>, Error> {
        let &(f, e) = self.edits.get(&id).ok_or(Error::NoSuchEdit(id))?;
        let edits = &self.files[f].edits;
        let mut on = vec![false; edits.len()];
        on[e] = true;
        for i in e + 1..edits.len() {
            on[i] = edits[i].deps.iter().any(|&d| on[d]);
        }
        Ok((e + 1..edits.len()).filter(|&i| on[i]).map(|i| edits[i].id).collect())
    }

    /// Other edits that would leave merged if `target` were hidden now.
    pub fn would_hide(&self, target: &Target) -> Vec<Id> {
        let now = self.sel(&At::merged(self.head()));
        let mut then = self.sel(&At::merged(self.head()));
        then.hidden.insert(target.clone());
        let only =
            Sel { at: now.at.clone(), hidden: BTreeSet::from([target.clone()]), ..Sel::default() };
        let mut out = Vec::new();
        for file in &self.files {
            let (a, b) = (file.active(&now), file.active(&then));
            let edits = file.edits.iter().enumerate();
            let gone = edits.filter(|(i, e)| a[*i] && !b[*i] && !only.hides(e));
            out.extend(gone.map(|(_, e)| e.id));
        }
        out.sort();
        out
    }

    /// Edits that merged lacks, as they are hidden or build on what is.
    pub fn away(&self) -> Vec<Id> {
        let sel = self.sel(&At::merged(self.head()));
        if sel.hidden.is_empty() {
            return vec![];
        }
        let edited = self.files.iter().filter(|f| !f.edits.is_empty());
        let mut out: Vec<Id> = edited
            .flat_map(|f| f.edits.iter().zip(f.active(&sel)))
            .filter_map(|(e, on)| (!on).then_some(e.id))
            .collect();
        out.sort();
        out
    }

    /// Where each line of a file comes from.
    pub fn blame(&self, at: &At, path: &str) -> Option<Vec<Why>> {
        let (f, r) = self.look(at).locate(path)?;
        Some(self.origins(f, &r))
    }

    fn origins(&self, f: usize, r: &Resolved) -> Vec<Why> {
        let file = &self.files[f];
        let why = |l: LineIx| {
            let by: Vec<HunkIx> = file.lines[l].by.iter().copied().filter(|&h| r.kept(h)).collect();
            let ids: Vec<Id> = by.iter().map(|&h| file.id_of(h)).collect();
            let replaced = by.first().map_or(&[][..], |&h| &file.hunks[h].delete);
            Why {
                line: file.lines[l].id,
                edit: ids.first().copied().unwrap_or(0),
                also: ids.get(1..).unwrap_or(&[]).to_vec(),
                replaced: replaced.iter().map(|&l| file.text(l).clone()).collect(),
            }
        };
        file.shown(r).into_iter().map(why).collect()
    }

    /// Where one line, counted from 1, comes from.
    pub fn why(&self, at: &At, path: &str, line: usize) -> Option<Why> {
        self.blame(at, path)?.into_iter().nth(line.checked_sub(1)?)
    }

    /// What became of each op of an edit in a view.
    pub fn status(&self, at: &At, id: Id) -> Result<Vec<Status>, Error> {
        let &(f, e) = self.edits.get(&id).ok_or(Error::NoSuchEdit(id))?;
        let look = self.look(at);
        let (file, r) = (&self.files[f], look.file(f));
        let status = |h: HunkIx| match r.fate[h] {
            Fate::Absent => Status::Absent,
            Fate::Kept => Status::Applied,
            Fate::Lost { .. } if look.sel.withdrawn.contains(&file.op_ref(h)) => Status::Withdrawn,
            Fate::Lost { to, by: Winner::File(g), .. } => {
                match self.settled(&look, (to, g), (f, h)) {
                    Some(by) => Status::Settled { by },
                    None => Status::Lost { to },
                }
            }
            Fate::Lost { to, .. } => Status::Lost { to },
            Fate::Settled(k) => Status::Settled { by: file.id_of(k) },
            Fate::Withdrawn => Status::Withdrawn,
        };
        Ok(file.edits[e].hunks.clone().map(status).collect())
    }

    /// The content exactly as its author wrote it, whatever happened since. `None` for a delete.
    pub fn as_written(&self, id: Id) -> Result<Option<Vec<u8>>, Error> {
        let e = self.edit(id).ok_or(Error::NoSuchEdit(id))?;
        let look = self.look(&e.seen.clone().plus(id));
        let f = e.file.0 as usize;
        let r = look.file(f);
        Ok(self.files[f].path_line(&r).map(|_| look.content(f, &r)))
    }

    /// Open clashes in a view.
    pub fn clashes(&self, at: &At) -> Vec<Clash> {
        self.clashes_in(&self.look(at), 0..self.files.len())
    }

    fn clashes_in(&self, look: &Look, files: impl IntoIterator<Item = usize>) -> Vec<Clash> {
        let mut out = Vec::new();
        for f in files {
            let file = &self.files[f];
            if file.hunks.is_empty()
                || !file.disputed && !file.has_binary && !self.contested.contains(&f)
            {
                continue;
            }
            let r = look.file(f);
            let mut found: BTreeMap<Id, Sides> = BTreeMap::new();
            // A stale binary replacement cannot cut a line its author
            // never read. Keep both inputs and warn about the mixture.
            if file.has_binary && file.path_line(&r).is_some() {
                let shown = file.shown(&r);
                if let Some(blob) = file.mixed_binary(&shown) {
                    for &line in shown.iter().filter(|&&l| l != blob) {
                        let (new, old) = if file.lines[blob].by.is_empty() {
                            (line, blob)
                        } else {
                            (blob, line)
                        };
                        let owner = file.lines[old].by.iter().find(|&&x| r.kept(x));
                        for &h in file.lines[new].by.iter().filter(|&&h| r.kept(h)) {
                            let sides = found.entry(file.id_of(h)).or_default();
                            sides.lost.insert(h);
                            sides.winners.insert(owner.map_or(0, |&x| file.id_of(x)));
                        }
                    }
                }
            }
            for h in 0..file.hunks.len() {
                // A partial put-back remains the author's own text.
                // Warn if hiding its neighbouring deletion shows both
                // copies. Neither block may be silently edited or split.
                let op = &file.hunks[h];
                if r.kept(h) && !op.repeated.is_empty() && file.path_line(&r).is_some() {
                    for &old in &op.repeated {
                        if file.visible(&r, old)
                            && file.there_for(&r, old, h)
                            && op.insert.iter().any(|&l| {
                                l != old && file.text(old) == file.text(l) && file.visible(&r, l)
                            })
                        {
                            let sides = found.entry(file.id_of(h)).or_default();
                            let owner = file.lines[old].by.iter().find(|&&x| r.kept(x));
                            sides.winners.insert(owner.map_or(0, |&x| file.id_of(x)));
                            sides.lost.insert(h);
                        }
                    }
                }
                let Fate::Lost { to, by, mut root } = r.fate[h] else { continue };
                if look.sel.withdrawn.contains(&file.op_ref(h)) {
                    continue;
                }
                if let Winner::File(g) = by {
                    let settled = |h: HunkIx| self.settled(look, (to, g), (f, h));
                    if settled(h).is_some() {
                        continue;
                    }
                    if settled(root).is_some() {
                        root = h;
                    }
                }
                let sides = found.entry(file.id_of(root)).or_default();
                sides.winners.insert(to);
                match by {
                    Winner::File(_) => {
                        let claim = &file.hunks[root];
                        sides.blocked = if claim.on_path {
                            claim.insert.first().copied()
                        } else {
                            file.paths.first().copied()
                        };
                    }
                    Winner::Hunk(w) => {
                        sides.won.insert(w);
                        if root == h {
                            sides.won.extend(r.opponents.get(&h).into_iter().flatten());
                        }
                    }
                }
                if root == h { &mut sides.lost } else { &mut sides.also }.insert(h);
            }
            for (loser, mut sides) in found {
                sides.winners.extend(sides.won.iter().map(|&h| file.id_of(h)));
                let lines = |hunks: &BTreeSet<HunkIx>| {
                    let lines = hunks.iter().flat_map(|&h| &file.hunks[h].insert);
                    lines.map(|&l| file.text(l).clone()).collect()
                };
                let dependents: BTreeSet<Id> = sides.also.iter().map(|&h| file.id_of(h)).collect();
                let op = |&h: &HunkIx| {
                    let e = &file.edits[file.hunks[h].edit];
                    (e.id, (h - e.hunks.start) as u32)
                };
                out.push(Clash {
                    loser,
                    winners: sides.winners.into_iter().collect(),
                    dependents: dependents.into_iter().filter(|&d| d != loser).collect(),
                    file: FileId(f as u32),
                    path: sides
                        .blocked
                        .map_or_else(|| file.name(&r), |l| file.path_text(l))
                        .to_string(),
                    winner_lines: lines(&sides.won),
                    loser_lines: lines(&sides.lost),
                    ops: sides.lost.iter().chain(&sides.also).map(op).collect(),
                });
            }
        }
        out
    }

    /// Only a decision about this specific loss in the actual copy settles it.
    fn settled(&self, look: &Look, winner: (Id, usize), lost: (usize, HunkIx)) -> Option<Id> {
        let key = (self.files[lost.0].op_ref(lost.1), winner.0);
        let file = &self.files[winner.1];
        file.edits.iter().find_map(|e| {
            let context = self.edit(e.id)?.ops[0].context.as_ref()?;
            if !context.path_losses.contains(&key) {
                return None;
            }
            let shown = look.file(winner.1);
            e.hunks.clone().any(|h| shown.kept(h)).then_some(e.id)
        })
    }
}
