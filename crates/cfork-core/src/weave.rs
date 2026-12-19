//! A file retains every line identity, including tombstones. Resolve the
//! active edits and their clashes first, then weave just those edits into
//! the base order. A restore cancels specific cuts of an existing line.
//! See docs/engine-semantics.md for examples.

use crate::Error;
use crate::event::*;
use std::cmp::Reverse;
use std::collections::{BTreeMap, BTreeSet, HashMap};
use std::ops::Range;

/// Indexes into `File::lines` and `File::hunks`.
pub(crate) type LineIx = usize;
pub(crate) type HunkIx = usize;
pub(crate) struct LineInfo {
    pub id: LineRef,
    pub text: Line,
    /// The hunks that insert it: none for base, several if identical changes met.
    pub by: Vec<HunkIx>,
    cut: Vec<HunkIx>,
    below: Vec<HunkIx>,
    restored_by: Vec<HunkIx>,
}

/// An `Op`, resolved, with its standing towards the other hunks of the file.
#[derive(Default)]
pub(crate) struct Hunk {
    pub edit: usize,
    pub on_path: bool,
    /// Replaces the whole content, so it cannot be combined with any concurrent change to it.
    whole: bool,
    pub delete: Vec<LineIx>,
    covered: Vec<LineIx>,
    pub repeated: Vec<LineIx>,
    pub insert: Vec<LineIx>,
    after: Option<LineIx>,
    concurrent: Vec<Id>,
    // Existing lines among the insertions, and the cuts that this op undoes.
    restores: Vec<(LineIx, Vec<HunkIx>)>,
    /// For each line it builds on, and the file itself, the hunks that provide it.
    needs: Vec<Need>,
    children: Vec<HunkIx>,
    /// Potential clashes, subject to co-authorship and restores.
    pub rivals: Vec<HunkIx>,
    // A rival is known through an identical contribution only while that
    // contribution participates. Likewise a cut can be cancelled by a restore.
    knows: Vec<HunkIx>,
    /// Later hunks that settled a clash this one had lost.
    settled_by: Vec<(HunkIx, Id)>,
    // Retain the precedence the writer read without settling the clash.
    open_after: Vec<HunkIx>,
}

/// Identical concurrent contributions provide one identity.
#[derive(PartialEq, Eq)]
struct Need(Vec<HunkIx>);

impl Need {
    fn providers(&self, on: impl Fn(HunkIx) -> bool) -> impl Iterator<Item = HunkIx> {
        self.0.iter().copied().filter(move |&h| on(h))
    }
}

pub(crate) struct EditInfo {
    pub id: Id,
    pub branch: String,
    role: Role,
    creates: bool,
    pub hunks: Range<HunkIx>,
    /// Edits this one depends on directly, as indexes into `File::edits`.
    pub deps: Vec<usize>,
}

#[derive(Default)]
pub(crate) struct File {
    pub lines: Vec<LineInfo>,
    pub paths: Vec<LineIx>,
    pub hunks: Vec<Hunk>,
    pub edits: Vec<EditInfo>,
    /// False while the file can only be where the base has it.
    pub moves: bool,
    pub disputed: bool,
    pub has_binary: bool,
    special: Vec<HunkIx>,
    // The full weave depends only on which edits participate. A fresh
    // read, diff and write usually need exactly the same order.
    full_order: std::sync::OnceLock<Vec<LineIx>>,
    // The usual read, diff and clash report consult the same contest.
    // Keep its outcome and the one just before the most recent append.
    merged: std::sync::OnceLock<Resolved>,
    before: Option<Resolved>,
    pub base_lines: usize,
    index: HashMap<LineRef, LineIx>,
}

/// A view at a position, with what was hidden then.
impl Default for Sel {
    fn default() -> Self {
        Self {
            at: At::merged(0),
            hidden: BTreeSet::new(),
            returns: BTreeMap::new(),
            withdrawn: BTreeSet::new(),
            pending: BTreeSet::new(),
        }
    }
}

pub(crate) struct Sel {
    pub withdrawn: BTreeSet<OpRef>,
    pub pending: BTreeSet<Id>,
    pub at: At,
    pub hidden: BTreeSet<Target>,
    pub returns: BTreeMap<Id, Vec<Range<Id>>>,
}

impl Sel {
    pub fn hides(&self, e: &EditInfo) -> bool {
        self.hidden.contains(&Target::Edit(e.id))
            || self.hidden.contains(&Target::Branch(e.branch.clone()))
    }

    pub fn rejoined_after(&self, edit: Id, other: Id) -> Option<Id> {
        let intervals = self.returns.get(&edit)?;
        intervals
            .iter()
            .find(|r| {
                r.contains(&other)
                    && !self.returns.get(&other).is_some_and(|others| {
                        others.iter().any(|o| o.contains(&other) && o.end >= r.end)
                    })
            })
            .map(|r| r.end)
    }

    fn picks(&self, e: &EditInfo) -> bool {
        self.at.plus.contains(&e.id)
            || e.id <= self.at.pos
                && match &self.at.view {
                    View::Merged => !self.hides(e),
                    View::Branch(b) => *b == e.branch,
                    View::Set(s) => s.contains(&e.id),
                }
    }

    /// In its own branch view a branch's work comes first, whoever wins in merged.
    fn standing(&self, e: &EditInfo) -> Standing {
        let rank = match &self.at.view {
            View::Branch(b) if *b == e.branch => Rank::Own,
            _ => Rank::Role(e.role),
        };
        (Reverse(rank), e.id)
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub(crate) enum Rank {
    Role(Role),
    /// The branch's own work, in its branch view.
    Own,
}

/// Who wins a clash, smallest first: by rank, then by the edit that has held that rank longest.
pub(crate) type Standing = (Reverse<Rank>, Id);

/// The highest rank that builds on a hunk, and the last edit that does so with that rank.
pub(crate) type Backing = (Rank, Id);

/// Does a decision made by edit `id` against something it knew still hold? Only a later edit of
/// higher rank that builds on the loser reopens it; in its own branch view a branch's work stays.
pub(crate) fn upheld(by: Standing, id: Id, loser: Backing) -> bool {
    loser.0 <= by.0.0 || matches!(loser.0, Rank::Role(_)) && loser.1 < id
}

/// Hunks and base paths pushed out because another file holds the path: (edit, file) of the winner.
#[derive(Default)]
pub(crate) struct Evicted {
    pub hunks: BTreeMap<HunkIx, (Id, usize)>,
    pub base: Option<(Id, usize)>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Fate {
    /// Its edit is not in the view.
    Absent,
    Kept,
    /// Lost to `to`, directly or through `root`, the hunk it builds on that did.
    Lost {
        to: Id,
        by: Winner,
        root: HunkIx,
    },
    /// Lost once; this later hunk's author saw that and decided.
    Settled(HunkIx),
    Withdrawn,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Winner {
    Hunk(HunkIx),
    File(usize),
}

/// What a view makes of a file.
#[derive(Clone, Default, Debug, PartialEq, Eq)]
pub(crate) struct Resolved {
    /// Per edit.
    pub active: Vec<bool>,
    /// Per hunk.
    pub fate: Vec<Fate>,
    // Potential rivals can coexist via co-authorship or a restore. Only
    // real opponents are winners or can revive a file against a delete.
    pub opponents: BTreeMap<HunkIx, Vec<HunkIx>>,

    base_evicted: Option<Id>,
}

impl Resolved {
    pub fn kept(&self, h: HunkIx) -> bool {
        self.fate[h] == Fate::Kept
    }
}

impl Hunk {
    fn fresh_lines(&self) -> impl Iterator<Item = LineIx> + '_ {
        self.insert.iter().copied().filter(|l| !self.restores.iter().any(|r| r.0 == *l))
    }

    /// Deletes the file.
    pub fn removes(&self) -> bool {
        self.on_path && self.insert.is_empty()
    }
    fn refs(&self) -> impl Iterator<Item = LineIx> + '_ {
        self.delete.iter().copied().chain(self.after)
    }
}

impl File {
    pub fn base(path: &str, content: Vec<Line>) -> Self {
        let mut f = File::default();
        let id = |index| LineRef { edit: 0, index };
        f.push_line(id(0), path.as_bytes().into());
        f.paths.push(0);
        for (i, text) in content.into_iter().enumerate() {
            f.push_line(id(i as u32 + 1), text);
            f.base_lines += 1;
        }
        f
    }

    fn push_line(&mut self, id: LineRef, text: Line) -> LineIx {
        self.has_binary |= crate::text::is_binary(&text);
        let (by, cut, below) = Default::default();
        self.lines.push(LineInfo { id, text, by, cut, below, restored_by: Vec::new() });
        self.index.insert(id, self.lines.len() - 1);
        self.lines.len() - 1
    }

    pub fn op_ref(&self, h: HunkIx) -> OpRef {
        let e = &self.edits[self.hunks[h].edit];
        (e.id, (h - e.hunks.start) as u32)
    }

    fn hunk_index(&self, (id, index): OpRef) -> Option<HunkIx> {
        let pos = self.edits.binary_search_by_key(&id, |e| e.id).ok()?;
        self.edits[pos].hunks.clone().nth(index as usize)
    }

    pub fn id_of(&self, h: HunkIx) -> Id {
        self.edits[self.hunks[h].edit].id
    }

    // ---- views ----

    /// The edits in a view, per index in `edits`.
    pub fn active(&self, sel: &Sel) -> Vec<bool> {
        if matches!(sel.at.view, View::Merged)
            && sel.at.plus.is_empty()
            && sel.hidden.is_empty()
            && sel.pending.is_empty()
        {
            let end = self.edits.partition_point(|e| e.id <= sel.at.pos);
            let mut active = vec![true; end];
            active.resize(self.edits.len(), false);
            return active;
        }
        let mut on: Vec<bool> = self.edits.iter().map(|e| sel.picks(e)).collect();
        if matches!(sel.at.view, View::Branch(_)) {
            for e in (0..on.len()).rev().filter(|&e| self.edits[e].id <= sel.at.pos) {
                if on[e] {
                    self.edits[e].deps.iter().for_each(|&d| on[d] = true);
                }
            }
        }
        if !sel.pending.is_empty() {
            for (i, e) in self.edits.iter().enumerate() {
                on[i] &= !sel.pending.contains(&e.id);
            }
        }
        self.close(on)
    }

    pub fn restrict(&self, sel: &Sel, active: &[bool]) -> Vec<bool> {
        self.close(self.edits.iter().enumerate().map(|(i, e)| active[i] && !sel.hides(e)).collect())
    }

    fn close(&self, mut on: Vec<bool>) -> Vec<bool> {
        for e in 0..on.len() {
            let met = |n: &Need| n.providers(|i| on[self.hunks[i].edit]).next().is_some();
            on[e] &=
                self.hunks[self.edits[e].hunks.clone()].iter().all(|h| h.needs.iter().all(met));
        }
        on
    }

    fn authors(&self, h: HunkIx) -> &[HunkIx] {
        match self.hunks[h].fresh_lines().next() {
            Some(l) => &self.lines[l].by,
            None => &[],
        }
    }

    // Editing an old loser's text while the winner is hidden is also
    // intervening work at this spot, even though its immediate id is old.
    fn rejoined_after(&self, sel: &Sel, h: HunkIx, k: HunkIx, live: &[bool]) -> Option<Id> {
        let id = self.id_of(h);
        let intervals = sel.returns.get(&id)?;
        let last = intervals.last()?.end;
        let mut pending = vec![k];
        let mut seen = BTreeSet::new();
        while let Some(x) = pending.pop() {
            if live[x] && self.id_of(x) < last && seen.insert(x) {
                // A withdrawn op may supply a line again to a child.
                // Only the child has a place in the queue in that case.
                if !sel.withdrawn.contains(&self.op_ref(x))
                    && let Some(back) = sel.rejoined_after(id, self.id_of(x))
                {
                    return Some(back);
                }
                pending.extend(&self.hunks[x].children);
            }
        }
        None
    }

    /// Decides for each hunk whether the view shows it.
    pub fn resolve(&self, sel: &Sel, evicted: &Evicted) -> Resolved {
        let ordinary =
            evicted.base.is_none() && evicted.hunks.is_empty() && sel.withdrawn.is_empty();
        if ordinary && !self.disputed {
            let active = self.active(sel);
            let mut fate = vec![Fate::Kept; self.hunks.len()];
            for (i, &on) in active.iter().enumerate() {
                if !on {
                    fate[self.edits[i].hunks.clone()].fill(Fate::Absent);
                }
            }
            return Resolved { active, fate, ..Resolved::default() };
        }
        // Only cache an election with every edit present and no switches,
        // withdrawals, local writes or competing files changing its order.
        if ordinary
            && matches!(sel.at.view, View::Merged)
            && sel.at.plus.is_empty()
            && sel.hidden.is_empty()
            && sel.pending.is_empty()
            && sel.returns.is_empty()
            && let Some(last) = self.edits.last()
        {
            let cached = if sel.at.pos >= last.id {
                Some(self.merged.get_or_init(|| self.resolve_with(sel, evicted, None)))
            } else if sel.at.pos == last.id - 1 {
                self.before.as_ref()
            } else {
                None
            };
            if let Some(result) = cached {
                debug_assert_eq!(result, &self.resolve_with(sel, evicted, None));
                return result.clone();
            }
        }
        let first = self.resolve_with(sel, evicted, None);
        if !sel.returns.is_empty() && first.opponents.keys().any(|&k| self.hunks[k].removes()) {
            // Queue behind an intervening delete first. Only an opponent
            // that really kept the file can end that delay. A loser or
            // a failed settlement is no evidence that the file returned.
            return self.resolve_with(sel, evicted, Some(&first));
        }
        first
    }

    fn resolve_with(&self, sel: &Sel, evicted: &Evicted, prior: Option<&Resolved>) -> Resolved {
        // A decision (including undoing a cut) can't be made by an op
        // which itself lost. Drop those assumptions and try again. This
        // terminates even for mutually defeating settlements.
        let mut failed = BTreeMap::new();
        let mut failed_restores = BTreeSet::new();
        loop {
            let before = failed.len();
            let mut r = self.choose(sel, evicted, &mut failed, &failed_restores, prior);
            if failed.len() != before {
                continue;
            }
            let before = failed_restores.len();
            // Wait until the decisions above hold: an apparent loss of a
            // restore can itself be due to a failed settlement.
            for (i, fate) in r.fate.iter().enumerate() {
                if !self.hunks[i].restores.is_empty()
                    && matches!(fate, Fate::Lost { .. } | Fate::Settled(_))
                {
                    failed_restores.insert(i);
                }
            }
            if failed_restores.len() == before {
                for (i, fate) in r.fate.iter_mut().enumerate() {
                    if let Fate::Settled(k) = *fate
                        && self.hunks[i].open_after.contains(&k)
                    {
                        let winner =
                            r.opponents.get(&i).and_then(|v| v.first()).copied().unwrap_or(k);
                        *fate = Fate::Lost {
                            to: self.id_of(winner),
                            by: Winner::Hunk(winner),
                            root: i,
                        };
                    }
                }
                return r;
            }
        }
    }

    fn choose(
        &self,
        sel: &Sel,
        evicted: &Evicted,
        failed: &mut BTreeMap<HunkIx, Option<HunkIx>>,
        failed_restores: &BTreeSet<HunkIx>,
        prior: Option<&Resolved>,
    ) -> Resolved {
        let active = self.active(sel);
        let on = |h: HunkIx| active[self.hunks[h].edit];
        let gone = |h: HunkIx| sel.withdrawn.contains(&self.op_ref(h));

        // A hunk stands as high as the highest hunk built on it, from then on. A withdrawn one
        // counts only while something that was not withdrawn builds on it, and stands as that does.
        let last = (Reverse(Rank::Role(Role::Agent)), Id::MAX);
        let stands = |(h, hunk): (HunkIx, &Hunk)| {
            if gone(h) { last } else { sel.standing(&self.edits[hunk.edit]) }
        };
        let mut standing: Vec<Standing> = self.hunks.iter().enumerate().map(stands).collect();
        let mut backing: Vec<Backing> = (0..standing.len())
            .map(|h| (standing[h].0.0, if gone(h) { 0 } else { standing[h].1 }))
            .collect();
        let mut live: Vec<bool> = (0..self.hunks.len()).map(|h| on(h) && !gone(h)).collect();
        let mut sleeping = Vec::new();
        for (i, h) in self.hunks.iter().enumerate() {
            if live[i]
                && !h.restores.is_empty()
                && h.delete.is_empty()
                && h.insert.len() == h.restores.len()
                // A later cut that read a dormant restore cannot wake
                // it against earlier work. An unseen cut still competes.
                && h.restores.iter().all(|(l, _)| {
                    self.lines[*l].cut.iter().all(|&x| !live[x] || self.hunks[x].knows.contains(&i))
                })
            {
                live[i] = false;
                sleeping.push(i);
            }
        }
        loop {
            for h in (0..self.hunks.len()).rev() {
                if live[h] {
                    // One provider is enough: if one has nothing in its way, raise only that, lest an
                    // identical change that had lost is raised over its winner.
                    let free = |&i: &HunkIx| {
                        !gone(i) && !self.hunks[i].rivals.iter().any(|&x| on(x) && !gone(x))
                    };
                    // A blocked co-author of a shared move cannot carry
                    // a child's priority. Prefer an actual slot holder.
                    let raise = |n: &Need| {
                        n.providers(on).min_by_key(|i| (evicted.hunks.contains_key(i), !free(i)))
                    };
                    let raised: Vec<HunkIx> =
                        self.hunks[h].needs.iter().filter_map(raise).collect();
                    for i in raised {
                        live[i] = true;
                        standing[i] = standing[i].min(standing[h]);
                        backing[i] = backing[i].max(backing[h]);
                    }
                }
            }

            // Work that depends on a yielded cut can bring the cut back.
            // Wake its restore too, before judging later edits of that line.
            let mut woke = false;
            for &i in &sleeping {
                if !live[i]
                    && self.hunks[i].restores.iter().any(|(_, cuts)| cuts.iter().any(|&x| live[x]))
                {
                    live[i] = true;
                    woke = true;
                }
            }
            if !woke {
                break;
            }
        }

        let conflict = |h: HunkIx, k: HunkIx, fate: &[Fate]| {
            let (x, y) = (h.min(k), h.max(k));
            let (old, new) = (&self.hunks[x], &self.hunks[y]);
            if new.knows.contains(&x) {
                // A re-used line has been cut before. The cut is harmless
                // only while the restoration is actually in force.
                return new.refs().any(|l| {
                    old.delete.contains(&l)
                        && !self.lines[l].restored_by.iter().any(|&r| {
                            // Intervening work precedes a returning
                            // edit, including another restore of its anchor.
                            (r < y || sel.rejoined_after(self.id_of(y), self.id_of(r)).is_some())
                                && live[r]
                                // A rival restore can lose on retry. Once
                                // this restore actually wins, a later edit
                                // that read it may use the line again.
                                && (!failed_restores.contains(&r)
                                    || fate[r] == Fate::Kept && new.knows.contains(&r))
                                && self.hunks[r]
                                    .restores
                                    .iter()
                                    .any(|(i, cuts)| *i == l && cuts.contains(&x))
                        })
                });
            }
            // A returning cut of a shared identity has read the change
            // through its first author, just like a cut written now.
            // A distinct intervening edit is still a rival.
            if sel.rejoined_after(self.id_of(x), self.id_of(y)).is_some()
                && new.fresh_lines().any(|l| {
                    old.delete.contains(&l) && self.lines[l].by.iter().any(|&a| a < x && live[a])
                })
            {
                return false;
            }
            // Knowing the other author of an insertion does not mean
            // this author observed the subsequent cut of its output.
            if old.delete.iter().any(|l| new.delete.contains(l) || new.insert.contains(l)) {
                return true;
            }
            // Seeing one provider means seeing the shared change. The
            // converse is false: a late provider's read can't give an
            // earlier loser knowledge it didn't have at the time.
            let saw = |a: HunkIx, b: HunkIx| {
                self.authors(a).iter().any(|&t| live[t] && self.hunks[b].knows.contains(&t))
            };
            !saw(x, y) && !saw(y, x)
        };

        let eligible = |h: HunkIx, k: HunkIx, w: Id| {
            live[k]
                && upheld(sel.standing(&self.edits[self.hunks[k].edit]), self.id_of(k), backing[h])
                && (w == 0
                    || self.edits.binary_search_by_key(&w, |e| e.id).is_ok_and(|i| active[i]))
        };
        let mut fate = vec![Fate::Absent; self.hunks.len()];
        let mut open = Vec::new();
        let mut indirect = Vec::new();
        for (h, hunk) in self.hunks.iter().enumerate().filter(|&(h, _)| on(h)) {
            let settled = hunk
                .settled_by
                .iter()
                .find(|&&(k, w)| !failed.contains_key(&k) && eligible(h, k, w));
            match settled {
                _ if !gone(h) && !live[h] => fate[h] = Fate::Kept,
                _ if !live[h] => fate[h] = Fate::Withdrawn,
                // A decision alongside a winner mustn't make its own basis
                // win. Resolve the original contest first in that case.
                Some(&(k, _))
                    if !hunk.rivals.contains(&k) && !(hunk.on_path && self.hunks[k].on_path) =>
                {
                    indirect.push((h, k));
                    open.push(h);
                }
                Some(&(k, _)) => fate[h] = Fate::Settled(k),
                None => open.push(h),
            }
        }
        // Returning work queues behind work done in the same place in its absence.
        // Unrelated writes don't disturb the previous order of an old clash.
        let mut priority: Vec<_> = (0..self.hunks.len())
            .map(|h| (standing[h].0, self.hunks[h].removes(), standing[h].1))
            .collect();
        if !sel.returns.is_empty() {
            for (h, hunk) in self.hunks.iter().enumerate().filter(|(h, _)| live[*h]) {
                for &k in hunk.rivals.iter().filter(|&&k| live[k]) {
                    let Some(back) = self.rejoined_after(sel, h, k, &live) else {
                        continue;
                    };
                    if !conflict(h, k, &fate) {
                        continue;
                    }
                    // If a file comes back after the unhide, queue the
                    // returning work after the edit that brought it back.
                    // It needn't queue behind all future content edits.
                    let mut after = (
                        standing[k].0,
                        self.hunks[k].removes(),
                        back.max(standing[k].1.saturating_add(1)),
                    );
                    if self.hunks[k].removes()
                        && let Some(winners) = prior.and_then(|r| r.opponents.get(&k))
                        && let Some(&first) = winners.iter().find(|&&i| {
                            standing[i].0 <= standing[k].0
                                && sel.rejoined_after(self.id_of(i), self.id_of(k)).is_none()
                        })
                    {
                        if self.id_of(first) < back {
                            continue;
                        }
                        after = (standing[k].0, false, self.id_of(first).saturating_add(1));
                    }
                    // Confirming that a delete lost is evidence the
                    // file was back by then. Don't let a later rival
                    // move the return past that point, or erase the
                    // priority of the edit that revived the file.
                    if self.hunks[k].removes()
                        && let Fate::Settled(s) = fate[k]
                    {
                        if self.id_of(s) < back {
                            continue;
                        }
                        after = after.min((standing[k].0, false, self.id_of(s)));
                    }
                    priority[h] = priority[h].max(after);
                }
            }
        }

        // An edit that defeated a deletion must get its chance
        // before any older rival that the deletion had settled. Otherwise
        // losing that settlement can itself displace the new claimant.
        if !failed.is_empty() {
            for &h in &open {
                for &(k, witness) in &self.hunks[h].settled_by {
                    if self.hunks[k].removes()
                        && eligible(h, k, witness)
                        && let Some(&Some(w)) = failed.get(&k)
                        && w > k
                        && self.hunks[h].rivals.contains(&w)
                    {
                        let (rank, deletion, id) = priority[w];
                        priority[h] = priority[h].max((rank, deletion, id.saturating_add(1)));
                    }
                }
            }
        }
        // Winners before losers, and what is built on before what builds on it.
        if !sel.returns.is_empty() || !failed.is_empty() {
            for h in 0..self.hunks.len() {
                for n in &self.hunks[h].needs {
                    if let Some(from) = n.providers(on).map(|p| priority[p]).min() {
                        priority[h] = priority[h].max(from);
                    }
                }
            }
        }
        open.sort_by_key(|&h| (priority[h], h));
        for h in open {
            let hunk = &self.hunks[h];
            let kept = |&i: &HunkIx| fate[i] == Fate::Kept;
            let evictor = match evicted.base {
                Some(w) if !hunk.on_path => Some(w),
                _ => evicted.hunks.get(&h).copied(),
            };
            fate[h] = if let Some((to, file)) = evictor {
                Fate::Lost { to, by: Winner::File(file), root: h }
            } else if let Some(parent) = hunk.needs.iter().find_map(|need| {
                let by: Vec<HunkIx> = need.providers(on).collect();
                let out = |i: &HunkIx| matches!(fate[*i], Fate::Lost { .. } | Fate::Settled(_));
                if by.iter().any(kept) { None } else { by.into_iter().find(out) }
            }) {
                match fate[parent] {
                    Fate::Lost { to, by, root } => {
                        Fate::Lost { to, by, root: if gone(parent) { h } else { root } }
                    }
                    Fate::Settled(k) => {
                        Fate::Lost { to: self.id_of(k), by: Winner::Hunk(k), root: h }
                    }
                    f => unreachable!("{f:?} decided after a hunk that builds on it"),
                }
            } else if let Some(&r) =
                hunk.rivals.iter().find(|r| kept(r) && live[**r] && conflict(h, **r, &fate))
            {
                Fate::Lost { to: self.id_of(r), by: Winner::Hunk(r), root: h }
            } else {
                Fate::Kept
            };
        }
        if !indirect.is_empty() {
            for (h, k) in indirect {
                if matches!(fate[h], Fate::Lost { by: Winner::Hunk(_), .. })
                    && fate[k] == Fate::Kept
                {
                    fate[h] = Fate::Settled(k);
                }
            }
            for h in 0..fate.len() {
                if let Fate::Lost { root, .. } = fate[h]
                    && let Fate::Settled(k) = fate[root]
                {
                    fate[h] = Fate::Lost { to: self.id_of(k), by: Winner::Hunk(k), root: h };
                }
            }
        }
        // Permission to close a loss is separate from precedence.
        // Confirming a loss alongside the winner must not displace
        // the earlier operation that kept the winner in the file.
        for (h, op) in self.hunks.iter().enumerate() {
            if let Fate::Settled(k) = fate[h]
                && op.open_after.contains(&k)
                && fate[k] == Fate::Kept
                && let Some(&(confirmed, _)) = op.settled_by.iter().find(|&&(s, w)| {
                    !op.open_after.contains(&s) && fate[s] == Fate::Kept && eligible(h, s, w)
                })
            {
                fate[h] = Fate::Settled(confirmed);
            }
        }
        let mut opponents: BTreeMap<_, Vec<_>> = BTreeMap::new();
        for (h, state) in fate.iter().enumerate() {
            if matches!(state, Fate::Lost { .. } | Fate::Settled(_)) {
                let won = self.hunks[h]
                    .rivals
                    .iter()
                    .copied()
                    .filter(|&k| live[k] && fate[k] == Fate::Kept && conflict(h, k, &fate))
                    .collect();
                opponents.insert(h, won);
            }
        }
        for &state in &fate {
            if let Fate::Settled(k) = state
                && fate[k] != Fate::Kept
            {
                let winner = match fate[k] {
                    Fate::Lost { by: Winner::Hunk(w), .. } => Some(w),
                    // Confirming a lost deletion skips its turn. Use
                    // the opponent that would have beaten it then, not
                    // another hunk of that edit or a lower-ranked rival.
                    Fate::Settled(_) if self.hunks[k].removes() => {
                        opponents[&k].iter().copied().find(|&w| (priority[w], w) < (priority[k], k))
                    }
                    _ => None,
                };
                failed.entry(k).or_insert(winner);
            }
        }
        Resolved { active, fate, opponents, base_evicted: evicted.base.map(|(winner, _)| winner) }
    }

    pub fn visible(&self, r: &Resolved, l: LineIx) -> bool {
        let line = &self.lines[l];
        (line.by.is_empty() || line.by.iter().any(|&h| r.kept(h)))
            && !line.cut.iter().any(|&h| r.kept(h) && !self.undone(r, l, h))
    }

    /// Was the line there for the author of `h`, judged by the edits in the view? A later
    /// identical change keeps the identity after its first author is hidden, but what `h`
    /// recorded about the line came through an earlier one.
    pub fn there_for(&self, r: &Resolved, l: LineIx, h: HunkIx) -> bool {
        let by = &self.lines[l].by;
        by.is_empty() || by.iter().any(|&p| p < h && r.active[self.hunks[p].edit])
    }

    /// Direct cuts refer to an identity the writer read. For a reused
    /// identity they must also have read the restoration. A shared
    /// insertion needs only one participating provider.
    pub fn accounted_for(&self, r: &Resolved, h: HunkIx, l: LineIx) -> bool {
        let line = &self.lines[l];
        let restored = self.hunks[h].restores.iter().any(|x| x.0 == l);
        let source =
            if restored { h } else { line.by.iter().copied().find(|&x| r.kept(x)).unwrap_or(h) };
        line.cut.iter().any(|&x| {
            x > source
                && r.kept(x)
                && !self.undone(r, l, x)
                && (self.hunks[x].delete.contains(&l) || self.hunks[x].covered.contains(&l))
                && (!restored || self.hunks[x].knows.contains(&h))
        })
    }

    fn undone(&self, r: &Resolved, l: LineIx, cut: HunkIx) -> bool {
        self.lines[l].restored_by.iter().any(|&h| {
            r.kept(h)
                && self.hunks[h].restores.iter().any(|(i, cuts)| *i == l && cuts.contains(&cut))
        })
    }

    /// A binary line that would be joined to other content.
    pub fn mixed_binary(&self, shown: &[LineIx]) -> Option<LineIx> {
        if !self.has_binary || shown.len() < 2 {
            return None;
        }
        shown.iter().copied().find(|&l| crate::text::is_binary(self.text(l)))
    }

    /// The content lines a view shows.
    pub fn shown(&self, r: &Resolved) -> Vec<LineIx> {
        self.order(r).into_iter().filter(|&l| self.visible(r, l)).collect()
    }

    fn order(&self, r: &Resolved) -> Vec<LineIx> {
        if !r.active.contains(&false) {
            self.full_order.get_or_init(|| self.weave(r)).clone()
        } else {
            self.weave(r)
        }
    }

    /// Replay placement with absent insertions removed. A tombstone from a
    /// hidden edit must not stop another insert at the same anchor. Use a
    /// doubly linked list with a sentinel so splicing a run is constant time.
    fn weave(&self, r: &Resolved) -> Vec<LineIx> {
        let end = self.lines.len();
        let mut next = vec![end; end + 1];
        let mut prev = vec![end; end + 1];
        let mut owner = vec![0; end];
        let mut tail = end;
        for (l, left) in prev.iter_mut().enumerate().take(self.base_lines + 1).skip(1) {
            next[tail] = l;
            *left = tail;
            tail = l;
        }
        for h in &self.hunks {
            if h.on_path || !r.active[h.edit] || h.insert.is_empty() {
                continue;
            }
            let id = self.edits[h.edit].id;
            let mut at = h.delete.last().copied().or(h.after).unwrap_or(end);
            if h.delete.is_empty() {
                while next[at] != end && h.concurrent.binary_search(&owner[next[at]]).is_ok() {
                    at = next[at];
                }
            }
            // Runs before a restore go immediately before its old line.
            // Any final run follows the last restored identity.
            let mut start = 0;
            for (i, &l) in h.insert.iter().enumerate() {
                if h.restores.iter().any(|r| r.0 == l) {
                    let mut before = prev[l];
                    for &fresh in &h.insert[start..i] {
                        if owner[fresh] != 0 {
                            continue;
                        }
                        next[before] = fresh;
                        prev[fresh] = before;
                        owner[fresh] = id;
                        before = fresh;
                    }
                    next[before] = l;
                    prev[l] = before;
                    start = i + 1;
                    at = l;
                }
            }
            for &l in &h.insert[start..] {
                if owner[l] != 0 {
                    continue;
                } // another author already placed it
                let right = next[at];
                next[at] = l;
                prev[l] = at;
                next[l] = right;
                if right != end {
                    prev[right] = l;
                }
                owner[l] = id;
                at = l;
            }
        }
        let mut out = Vec::with_capacity(end);
        let mut l = next[end];
        while l != end {
            out.push(l);
            l = next[l];
        }
        out
    }

    /// The line that holds the file's path in a view, if the file is there at all.
    pub fn path_line(&self, r: &Resolved) -> Option<LineIx> {
        self.paths.iter().copied().find(|&l| {
            self.visible(r, l) && !(r.base_evicted.is_some() && self.lines[l].by.is_empty())
        })
    }

    pub fn text(&self, l: LineIx) -> &Line {
        &self.lines[l].text
    }

    pub fn path_text(&self, l: LineIx) -> &str {
        std::str::from_utf8(&self.lines[l].text).expect("paths come from strings")
    }

    /// The file's path for messages: where it is, or the last place it was given.
    pub fn name(&self, r: &Resolved) -> &str {
        // A shared path was first placed by its earliest participating
        // author. Its physical slot can predate every surviving author.
        let given = |&l: &LineIx| {
            let by = &self.lines[l].by;
            if by.is_empty() {
                return Some((0, l));
            }
            let h = by.iter().find(|&&h| r.active[self.hunks[h].edit])?;
            Some((self.id_of(*h), l))
        };
        let line =
            self.path_line(r).or_else(|| self.paths.iter().filter_map(given).max().map(|(_, l)| l));
        line.map_or("", |l| self.path_text(l))
    }

    // ---- adding an edit ----

    /// Does a view show what this hunk does, be it through an identical one?
    fn shows(&self, r: &Resolved, h: HunkIx) -> bool {
        r.kept(h) || self.authors(h).iter().any(|&t| r.kept(t))
    }

    /// Where each content line is in the order.
    fn places(&self, order: &[LineIx]) -> Vec<usize> {
        let mut place = vec![usize::MAX; self.lines.len()];
        order.iter().enumerate().for_each(|(p, &l)| place[l] = p);
        place
    }

    /// An existing hunk that is the same change in the same place, made without either author
    /// knowing. A later author can share an identity even after somebody cut it.
    fn twin(&self, hunk: &Hunk, op: &Op, seen: &Resolved, create: bool) -> Option<HunkIx> {
        (0..self.hunks.len()).find(|&x| {
            let o = &self.hunks[x];
            op.insert.len() > op.restores.len()
                && self.edits[o.edit].creates == create
                && !seen.active[o.edit]
                && (o.on_path, o.whole, o.after) == (hunk.on_path, hunk.whole, hunk.after)
                && o.delete == hunk.delete
                && o.insert.len() == op.insert.len()
                && o.restores.len() == op.restores.len()
                && o.restores.iter().zip(&op.restores).all(|((l, cuts), r)| {
                    self.lines[*l].id == r.line
                        && o.insert[r.offset as usize] == *l
                        && cuts.iter().map(|&h| self.id_of(h)).eq(r.cuts.iter().copied())
                })
                && o.insert.iter().map(|&l| self.text(l)).eq(&op.insert)
                && !self.authors(x).iter().any(|&k| seen.active[self.hunks[k].edit])
                // A larger cut can cover an old insertion without
                // depending on it. Reusing the identity here would
                // silently cut the new text in the writer's own copy.
                && !o.fresh_lines().any(|l| {
                    self.lines[l].cut.iter().any(|&c| seen.kept(c) && !self.undone(seen, l, c))
                })
        })
    }

    /// Would creating this file again with these ops, by someone who knows nothing of it, be the
    /// same change as its creation?
    pub fn recreates(&self, ops: &[Op], seen: &Resolved) -> bool {
        !seen.active.contains(&true)
            && ops.iter().enumerate().all(|(n, op)| {
                let whole = n > 0 && op.is_binary();
                let hunk = Hunk { on_path: n == 0, whole, ..Hunk::default() };
                self.twin(&hunk, op, seen, true).is_some()
            })
    }

    // A restore must contain the entire original cut in order, without
    // inserting anything inside it. A common closing brace on its own
    // isn't evidence that the author intended to undo an earlier edit.
    fn restores(
        &self,
        seen: &Resolved,
        gap: &[LineIx],
        insert: &[Line],
        replacing: &[LineIx],
    ) -> Vec<Restore> {
        let mut out = Vec::new();
        let mut start = 0;
        let mut next = 0;
        for (p, &l) in gap.iter().enumerate() {
            if p < next || start == insert.len() {
                continue;
            }
            let cuts = |l: LineIx| {
                self.lines[l]
                    .cut
                    .iter()
                    .copied()
                    .filter(move |&x| seen.kept(x) && !self.undone(seen, l, x))
            };
            let Some(first) = cuts(l).next() else { continue };
            let cut = &self.hunks[first];
            let block = &cut.delete;
            if cut.whole
                || block.first() != Some(&l)
                || block.len() == 1 && self.text(l).trim_ascii() == b"}"
                || !replacing.is_empty() && !cut.insert.is_empty() && cut.insert != replacing
                || block.len() > insert.len() - start
                || gap.get(p..p + block.len()) != Some(block)
                || !block.iter().all(|&x| {
                    let providers = &self.lines[x].by;
                    (providers.is_empty() || providers.iter().any(|&h| seen.kept(h)))
                        && cuts(x).all(|c| self.hunks[c].delete == *block && !self.hunks[c].whole)
                })
            {
                continue;
            }
            let Some(offset) = insert[start..]
                .windows(block.len())
                .position(|run| run.iter().eq(block.iter().map(|&x| self.text(x))))
            else {
                continue;
            };
            start += offset;
            for &x in block {
                out.push(Restore {
                    offset: start as u32,
                    line: self.lines[x].id,
                    cuts: cuts(x).map(|h| self.id_of(h)).collect(),
                });
                start += 1;
            }
            next = p + block.len();
        }
        out
    }

    /// Adds an edit. `seen` is the copy its author had, `now` is merged before they wrote.
    pub fn add(
        &mut self,
        id: Id,
        e: &mut Edit,
        seen: &Resolved,
        now: &Resolved,
        shown: &[Id],
    ) -> Result<(), Error> {
        let edit = self.edits.len();
        let first = self.hunks.len();
        let creates = e.kind == Kind::Create;
        let recreates = creates && edit > 0;
        let creators: Vec<HunkIx> =
            self.edits.iter().filter(|e| e.creates).map(|e| e.hunks.start).collect();
        let order = self.order(seen);
        let place = self.places(&order);
        // Seen by the author as lost, and not in merged either: theirs to settle. That merged has
        // no place for the file now says nothing about its content.
        let no_place = |x: HunkIx| {
            !self.hunks[x].on_path && matches!(now.fate[x], Fate::Lost { by: Winner::File(_), .. })
        };
        let lost: Vec<HunkIx> = (0..first)
            .filter(|&x| {
                matches!(seen.fate[x], Fate::Lost { by: Winner::Hunk(_), .. } | Fate::Settled(_))
            })
            .filter(|&x| !self.shows(seen, x) && !self.shows(now, x) && !no_place(x))
            .collect();

        let mut index = 0;
        let mut hunks = Vec::new();
        for (n, op) in e.ops.iter_mut().enumerate() {
            // An op can only name lines its author's copy showed.
            let find = |r: &LineRef| {
                let l = self.index.get(r).copied();
                let l = l.filter(|&l| {
                    l < place.len() && (op.context.is_some() || self.visible(seen, l))
                });
                l.ok_or(Error::BadEvent(id))
            };
            let on_path = matches!(e.kind, Kind::Delete | Kind::Rename) || creates && n == 0;
            let delete = op.delete.iter().map(find).collect::<Result<Vec<_>, _>>()?;
            let after = op.after.as_ref().map(find).transpose()?;
            if delete.iter().chain(&after).any(|l| self.paths.contains(l) != on_path)
                || (after.is_some() && (on_path || !delete.is_empty()))
                || (op.context.is_none()
                    && !on_path
                    && delete.iter().chain(&after).any(|&l| place[l] == usize::MAX))
            {
                return Err(Error::BadEvent(id));
            }
            if op.context.is_none()
                && !on_path
                && delete.windows(2).any(|p| place[p[0]] >= place[p[1]])
            {
                return Err(Error::BadEvent(id));
            }
            let whole = e.kind == Kind::Binary || creates && n > 0 && op.is_binary();
            let mut h = Hunk { edit, on_path, whole, delete, after, ..Hunk::default() };

            if op.context.is_none() && !op.insert.is_empty() {
                if e.kind == Kind::Text {
                    let span = self.span(&h, &order, &place, seen);
                    op.restores = self.restores(seen, &order[span], &op.insert, &h.delete);
                }
                if op.restores.len() == op.insert.len() {
                    op.after = None;
                    h.after = None;
                } else if seen.active.contains(&false)
                    && let Some(t) = self.twin(&h, op, seen, creates)
                {
                    op.same = self.hunks[t].fresh_lines().next().map(|l| self.lines[l].id);
                }
            }
            let mut restored = BTreeMap::new();
            let mut reused = BTreeSet::new();
            for r in &op.restores {
                let &l = self.index.get(&r.line).ok_or(Error::BadEvent(id))?;
                let offset = r.offset as usize;
                if l >= place.len()
                    || self.paths.contains(&l)
                    || op.insert.get(offset) != Some(self.text(l))
                {
                    return Err(Error::BadEvent(id));
                }
                let cuts: Vec<_> = self.lines[l]
                    .cut
                    .iter()
                    .copied()
                    .filter(|&x| r.cuts.contains(&self.id_of(x)))
                    .collect();
                if cuts.len() != r.cuts.len()
                    || !reused.insert(l)
                    || h.delete.contains(&l)
                    || h.after == Some(l)
                    || restored.insert(offset, (l, cuts)).is_some()
                {
                    return Err(Error::BadEvent(id));
                }
            }
            h.restores.extend(restored.values().cloned());

            let need = |by: &Vec<HunkIx>| (!by.is_empty()).then(|| Need(by.clone()));
            h.needs = h
                .refs()
                .chain(h.restores.iter().map(|r| r.0))
                .filter_map(|l| need(&self.lines[l].by))
                .collect();
            if !creates {
                h.needs.extend(need(&creators));
            }
            h.needs.dedup();

            let twin = op
                .same
                .and_then(|r| self.index.get(&r))
                .and_then(|&l| self.lines[l].by.first().copied());
            if op.same.is_some() && twin.is_none() {
                return Err(Error::BadEvent(id));
            }
            if let Some(t) = twin {
                let source = &self.hunks[t];
                if source.fresh_lines().next().map(|l| self.lines[l].id) != op.same
                    || source.delete != h.delete
                    || source.after != h.after
                    || source.on_path != h.on_path
                    || source.restores != h.restores
                    || !source.insert.iter().map(|&l| self.text(l)).eq(&op.insert)
                {
                    return Err(Error::BadEvent(id));
                }
            }
            if recreates && twin.is_none() {
                return Err(Error::BadEvent(id));
            }
            let covered = if let Some(c) = &op.context {
                c.covered.clone()
            } else if !on_path && h.delete.len() > 1 {
                let (a, b) = (place[h.delete[0]], place[*h.delete.last().unwrap()]);
                order[a + 1..b]
                    .iter()
                    .copied()
                    .filter(|&l| {
                        self.lines[l].cut.iter().any(|&c| {
                            seen.kept(c)
                                && self.hunks[c].insert.is_empty()
                                && !self.undone(seen, l, c)
                        }) && !h.restores.iter().any(|r| r.0 == l)
                    })
                    .map(|l| self.lines[l].id)
                    .collect()
            } else {
                Vec::new()
            };
            // Projected evidence need not be visible in the reduced
            // read, but must still refer to earlier content in this file.
            let evidence = |l: &LineRef| {
                self.index
                    .get(l)
                    .copied()
                    .filter(|&i| i < place.len() && !on_path && !self.paths.contains(&i))
                    .ok_or(Error::BadEvent(id))
            };
            h.covered = covered.iter().map(evidence).collect::<Result<_, _>>()?;
            let mut overlapping = self.overlapping(&h, op.insert.is_empty());
            if let Some(t) = twin {
                // A stale co-author may arrive after a subsequent change
                // to the shared lines. Report that competition, but leave
                // the one identity when the intervening cut goes away.
                for l in self.hunks[t].fresh_lines() {
                    overlapping.extend(&self.lines[l].cut);
                }
            }
            let context = op.context.get_or_insert_with(|| {
                let span = if on_path { 0..0 } else { self.span(&h, &order, &place, seen) };
                let repeated = if !on_path && op.insert.len() > op.restores.len() {
                    order[span.clone()]
                        .iter()
                        .copied()
                        .filter(|&l| {
                            !h.restores.iter().any(|r| r.0 == l)
                                && self.lines[l].cut.iter().any(|&x| {
                                    seen.kept(x)
                                        && self.hunks[x].insert.is_empty()
                                        && !self.undone(seen, l, x)
                                })
                                && op.insert.contains(self.text(l))
                        })
                        .map(|l| self.lines[l].id)
                        .collect()
                } else {
                    Vec::new()
                };
                let concurrent = if !on_path && h.delete.is_empty() {
                    self.edits
                        .iter()
                        .enumerate()
                        .filter(|(i, _)| !seen.active[*i])
                        .map(|(_, e)| e.id)
                        .collect()
                } else {
                    Vec::new()
                };
                let shared = h.needs.iter().filter(|n| n.0.len() > 1).flat_map(|n| &n.0);
                let saw = overlapping
                    .iter()
                    .chain(shared)
                    .filter(|&&x| seen.kept(x))
                    .map(|&x| self.op_ref(x))
                    .collect::<BTreeSet<_>>()
                    .into_iter()
                    .collect();
                let decisions: Vec<_> = lost
                    .iter()
                    .copied()
                    .filter(|&x| {
                        overlapping.contains(&x) || self.touches(&h, &span, &place, x, seen)
                    })
                    .map(|x| {
                        let winner = match seen.fate[x] {
                            Fate::Lost { to, .. } => to,
                            Fate::Settled(k) => self.id_of(k),
                            _ => 0,
                        };
                        (self.op_ref(x), winner)
                    })
                    .collect();
                let unconfirmed = decisions
                    .iter()
                    .filter_map(|&(op, _)| {
                        let x = self.hunk_index(op)?;
                        let root = match seen.fate[x] {
                            Fate::Lost { root, .. } => root,
                            _ => x,
                        };
                        (e.by.role != Role::Human
                            && self.edits[self.hunks[x].edit].branch != e.by.branch
                            && !shown.contains(&self.id_of(root)))
                        .then_some(op)
                    })
                    .collect();
                Context {
                    saw,
                    decisions,
                    concurrent,
                    unconfirmed,
                    covered,
                    repeated,
                    ..Context::default()
                }
            });
            h.repeated = context.repeated.iter().map(evidence).collect::<Result<_, _>>()?;
            // Where every provider has a potential rival, give backing to
            // the author who supplied the line in the writer's copy first.
            // Keep the alternatives for views missing that contribution.
            for need in h.needs.iter_mut().filter(|n| n.0.len() > 1) {
                need.0.sort_by_key(|&x| context.saw.binary_search(&self.op_ref(x)).is_err());
            }
            h.concurrent.clone_from(&context.concurrent);
            for &x in &overlapping {
                let known = context.saw.binary_search(&self.op_ref(x)).is_ok();
                if known {
                    h.knows.push(x);
                }
                let same = twin.is_some_and(|t| self.hunks[t].insert == self.hunks[x].insert);
                let restored_ref = known && h.refs().any(|l| self.hunks[x].delete.contains(&l));
                if (!known || restored_ref) && !same {
                    h.rivals.push(x);
                }
            }
            self.disputed |= !context.decisions.is_empty();
            for &(loser, winner) in &context.decisions {
                let x = self.hunk_index(loser).ok_or(Error::BadEvent(id))?;
                self.hunks[x].settled_by.push((first + n, winner));
                if context.unconfirmed.contains(&loser) {
                    self.hunks[x].open_after.push(first + n);
                }
            }

            if let Some(t) = twin {
                h.insert = self.hunks[t].insert.clone();
            } else {
                for (i, text) in op.insert.iter().enumerate() {
                    let l = match restored.get(&i) {
                        Some(&(l, _)) => l,
                        None => self
                            .push_line(LineRef { edit: id, index: index + i as u32 }, text.clone()),
                    };
                    h.insert.push(l);
                }
                if on_path {
                    self.paths.extend(&h.insert);
                }
            }
            index += op.insert.len() as u32;
            hunks.push(h);
        }

        for h in hunks {
            let ix = self.hunks.len();
            for &l in &h.insert {
                if h.restores.iter().any(|r| r.0 == l) {
                    self.lines[l].restored_by.push(ix);
                } else {
                    self.lines[l].by.push(ix);
                }
            }
            h.delete.iter().chain(&h.covered).for_each(|&l| self.lines[l].cut.push(ix));
            h.after.iter().for_each(|&l| self.lines[l].below.push(ix));
            for parent in h.needs.iter().flat_map(|n| &n.0) {
                self.hunks[*parent].children.push(ix);
            }
            h.rivals.iter().for_each(|&r| self.hunks[r].rivals.push(ix));
            self.moves |= h.on_path;
            self.disputed |=
                !h.rivals.is_empty() || !h.repeated.is_empty() || !h.restores.is_empty();
            if h.whole || h.removes() {
                self.special.push(ix);
            }
            self.hunks.push(h);
        }
        let hunks = first..self.hunks.len();
        let deps = self.direct_deps(&hunks, &e.by.branch, seen);
        let (branch, role) = (e.by.branch.clone(), e.by.role);
        self.full_order.take();
        self.before = self.merged.take().map(|mut r| {
            r.active.push(false);
            r.fate.resize(self.hunks.len(), Fate::Absent);
            r
        });
        self.edits.push(EditInfo { id, branch, role, creates, hunks, deps });
        Ok(())
    }

    /// For each need, the provider the author saw: their own branch's if there is one.
    fn direct_deps(&self, hunks: &Range<HunkIx>, branch: &str, seen: &Resolved) -> Vec<usize> {
        let edit = |i: HunkIx| self.hunks[i].edit;
        let needs = self.hunks[hunks.clone()].iter().flat_map(|h| &h.needs);
        let deps = needs.filter_map(|need| {
            let saw = need.providers(|i| seen.kept(i));
            saw.min_by_key(|&i| (self.edits[edit(i)].branch != branch, i)).map(edit)
        });
        deps.collect::<BTreeSet<_>>().into_iter().collect()
    }

    /// Existing hunks that cannot stand beside `h` unless its author knew them.
    fn overlapping(&self, h: &Hunk, only_deletes: bool) -> BTreeSet<HunkIx> {
        let mut out = BTreeSet::new();
        for &(l, ref seen) in &h.restores {
            out.extend(self.lines[l].cut.iter().filter(|x| !seen.contains(x)));
        }
        for &l in h.delete.iter().chain(&h.covered) {
            out.extend(&self.lines[l].restored_by);
            let cut = self.lines[l].cut.iter();
            out.extend(cut.filter(|&&x| !(only_deletes && self.hunks[x].insert.is_empty())));
            out.extend(&self.lines[l].below);
        }
        if let Some(l) = h.after {
            out.extend(&self.lines[l].cut);
        }
        if h.whole || h.on_path && only_deletes {
            out.extend((0..self.hunks.len()).filter(|&x| !self.hunks[x].on_path));
        }
        if !h.on_path {
            out.extend(&self.special);
        }
        out
    }

    /// Positions between the lines the author saw directly above and below the change.
    fn span(&self, h: &Hunk, order: &[LineIx], place: &[usize], seen: &Resolved) -> Range<usize> {
        let shows = |p: &usize| self.visible(seen, order[*p]);
        let (start, from) = match (h.delete.first(), h.delete.last()) {
            (Some(&a), Some(&b)) => {
                ((0..place[a]).rev().find(shows).map_or(0, |p| p + 1), place[b] + 1)
            }
            _ => {
                let start = h.after.map_or(0, |l| place[l] + 1);
                (start, start)
            }
        };
        start..(from..order.len()).find(shows).unwrap_or(order.len())
    }

    /// Is `h` an edit to the place of the clash that `x` lost in `seen`?
    fn touches(
        &self,
        h: &Hunk,
        span: &Range<usize>,
        place: &[usize],
        x: HunkIx,
        seen: &Resolved,
    ) -> bool {
        // The path is one slot. A rename that was displaced by another
        // file may have no line in common with the current path, yet a
        // fresh rename of this file makes a decision about that slot.
        if h.on_path && self.hunks[x].on_path {
            return true;
        }
        let mut clash = vec![x];
        if let Fate::Lost { by, root, .. } = seen.fate[x] {
            clash.push(root);
            clash.extend(seen.opponents.get(&root).into_iter().flatten());
            if let Winner::Hunk(w) = by {
                clash.push(w);
            }
        }
        let clash = clash.into_iter().map(|c| &self.hunks[c]);
        clash
            .flat_map(|c| c.refs().chain(c.insert.iter().copied()))
            .any(|l| h.delete.contains(&l) || h.after == Some(l) || span.contains(&place[l]))
    }
}
