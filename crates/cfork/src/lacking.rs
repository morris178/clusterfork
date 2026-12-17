//! A commit that would be broken without what it uses of others, be it uncommitted or hidden. Whose
//! that is, and the ways on.

use crate::core::{Core, UNATTRIBUTED};
use crate::follow::Project;
use crate::found::{Have, Line, Theirs};
use crate::hidden::hidden_by;
use crate::model::{is_below, lead_of};
use crate::needs::{Lack, Need, Needs};
use crate::relay::CFORK;
use crate::uses::asked;
use crate::util::quoted;
use cfork_core::{At, Id, Target};
use serde_json::Value;
use std::collections::{BTreeMap, BTreeSet};

/// In how many files of others it is looked up whether they use the branch's work in turn.
const ASKED: usize = 500;

/// Somebody whose work a commit lacks.
struct Other {
    /// Uses work of the branch as well, so it cannot be committed first either.
    both: bool,
    /// Its landing already waits for the branch's.
    follows: bool,
    /// Nobody is there any more who would commit it.
    gone: bool,
    /// Those of the others that it needs or builds on itself. Once it has landed, theirs is in,
    /// too.
    brings: BTreeSet<String>,
}

/// What a commit lacks, by who can do something about it.
#[derive(Default)]
pub struct Owners {
    /// The branch's own work, left out with `--without`.
    own: bool,
    /// Files with edits of which nobody knows the author.
    unclear: BTreeSet<String>,
    others: BTreeMap<String, Other>,
    /// What has to come back into the folder before anybody can commit it.
    hidden: BTreeSet<Target>,
}

impl Owners {
    /// Whether waiting for this branch could never end well.
    pub fn is_in_vain(&self, after: &str) -> bool {
        let both = self.others.get(after).is_some_and(|o| o.both);
        self.own || both || !self.hidden.is_empty()
    }
}

impl Core {
    /// What a commit of these edits and nothing else would lack. `at` is that commit, and
    /// `project` has its files.
    pub fn lack_of(
        &self,
        project: &Project,
        set: &BTreeSet<Id>,
        at: &At,
        branch: &str,
    ) -> (Needs, Lack) {
        let mut needs = self.needs_in(project, set.clone(), branch);
        let mut lack = std::mem::take(&mut needs.lack);
        self.needs_hidden(set, at, &mut lack);
        (needs, lack)
    }

    /// What a branch would lack if it were committed now.
    pub fn missing_of(&self, branch: &str) -> Lack {
        let away = self.model.away();
        let mut open = self.model.unlanded(branch);
        open = open.difference(&self.passing(&open)).copied().collect();
        open.retain(|e| !away.contains(e));
        let set = self.model.land_set_of(open);
        let at = At::set(self.model.landed.iter().chain(&set).copied(), self.model.pos());
        let mut lack = self.lack_of(&self.project(&at), &set, &at, branch).1;
        lack.retain(|need, _| need.sure);
        lack
    }

    /// What would stop a branch from landing now, in words.
    pub fn lacks_now(&self, branch: &str) -> Option<String> {
        let lines = self.told_lack(&self.missing_of(branch), lead_of(branch));
        Some(some(&lines, 6, ", ", " ")).filter(|t| !t.is_empty())
    }

    /// Each thing that is lacking in words: "src/a.ts of shop (`total`), hidden by hana".
    pub fn told_lack(&self, lack: &Lack, me: &str) -> Vec<String> {
        let hides = match lack.keys().all(|n| n.hidden.is_empty()) {
            true => vec![],
            false => self.hides(),
        };
        let one = |(need, names): (&Need, &BTreeSet<String>)| {
            let Need { author, path, hidden, .. } = need;
            let names = match names.is_empty() {
                true => String::new(),
                false => format!(" ({})", listed(names)),
            };
            format!("{path} of {author}{names}{}", hidden_by(&hides, hidden, me))
        };
        lack.iter().map(one).collect()
    }

    /// The uncommitted edits of an author, on whatever branch.
    fn works_of(&self, author: &str) -> BTreeSet<Id> {
        let all = self.model.branches().flat_map(|b| self.model.unlanded(b));
        let by = |e: &Id| match self.model.given_to(*e) {
            Some(to) => to == author,
            None => self.model.edit(*e).is_some_and(|(e, _)| e.by.author == author),
        };
        all.filter(by).collect()
    }

    /// Whose commits would have the work that a name in `Works` stands for. That may be several
    /// names, of those who may have done it.
    pub fn branch_behind(&self, author: &str) -> Option<String> {
        let edit = self.works_of(author).into_iter().next_back()?;
        let branch = self.model.branch_of(edit)?;
        (branch != UNATTRIBUTED).then(|| branch.into())
    }

    /// Whether the landing of one branch waits for that of another, perhaps through others.
    pub fn waits_behind(&self, branch: &str, after: &str) -> bool {
        // Whoever asked for edits waits until it has them, and not for a landing.
        let waiting = || self.waiting.iter().filter(|w| w.asked.is_empty() && !w.queued());
        let next = |at: &str| waiting().find(|w| w.branch == at).map(|w| &w.after[..]);
        let mut at = next(branch);
        // There is no circle: `land_after` starts none.
        while let Some(b) = at {
            if b == after {
                return true;
            }
            at = next(b);
        }
        false
    }

    /// Whether nobody but `me` is there any more to commit this branch. For a subagent that has
    /// finished, whoever started it does that.
    pub fn is_gone(&self, branch: &str, me: &str) -> bool {
        let there = |key: String| {
            let agent = self.agents.get(&key);
            agent.is_some_and(|a| a.live() && (a.name == branch || a.name != me))
        };
        branch != self.human && !self.answers_for(branch).is_some_and(there)
    }

    /// Whose business it is. Of hidden work that is first of all whoever may put it back.
    pub fn owners(
        &self,
        project: &Project,
        branch: &str,
        all: bool,
        group: &BTreeSet<String>,
        lack: &Lack,
        me: &str,
    ) -> Owners {
        let mut out = Owners {
            hidden: lack.keys().flat_map(|n| n.hidden.iter().cloned()).collect(),
            ..Owners::default()
        };
        if !self.may_unhide_all(&out.hidden, me) {
            // Nothing else helps before that is decided.
            return out;
        }
        let is_own = |b: &str| all || b == branch || group.contains(b);
        let mut branches: BTreeSet<String> = BTreeSet::new();
        for need in lack.keys() {
            match self.branch_behind(&need.author) {
                // Back in the folder it comes along by itself.
                Some(b) if is_own(&b) => out.own |= need.hidden.is_empty(),
                Some(b) => _ = branches.insert(b),
                None => _ = out.unclear.insert(need.path.clone()),
            }
        }
        if all || branches.is_empty() {
            return out;
        }
        let users = self.users(project, &branches, &is_own);
        for b in &branches {
            let theirs = reach(&users, b);
            let follows = self.waits_behind(b, branch);
            let along = self.model.land_set(b).into_iter();
            let along = along.filter_map(|e| self.model.branch_of(e).map(String::from));
            let brings = theirs.iter().cloned().chain(along);
            let other = Other {
                both: follows || theirs.iter().any(|t| is_own(t)),
                follows,
                gone: self.is_gone(b, me),
                brings: brings.filter(|t| t != b && branches.contains(t)).collect(),
            };
            out.others.insert(b.clone(), other);
        }
        out
    }

    /// Who could not land without whose work, beginning with these branches. Of whoever
    /// uses something of `is_own` the rest isn't looked up: it makes no difference any more.
    fn users(
        &self,
        project: &Project,
        from: &BTreeSet<String>,
        is_own: &dyn Fn(&str) -> bool,
    ) -> BTreeMap<String, BTreeSet<String>> {
        let merged = self.model.merged();
        let away = self.model.away();
        let shown = self.model.branches().flat_map(|b| self.model.unlanded(b));
        let paths = shown.filter(|e| !away.contains(e)).map(|e| self.model.path_of_edit(e));
        let paths: BTreeSet<String> = paths.collect();
        let theirs = Theirs::new(self.lines_in(&merged, &paths));
        let (mut out, mut next) = (BTreeMap::new(), Vec::from_iter(from.iter().cloned()));
        let mut left = ASKED;
        while let Some(branch) = next.pop() {
            if is_own(&branch) || out.contains_key(&branch) {
                continue;
            }
            let at = self.model.branch_at(&branch);
            let own = self.model.land_set(&branch);
            let (files, reader) = (self.model.files(&at), self.model.reader(&at));
            let text = |path: &str| reader.text(path);
            let mut have = Have::new(&files, &text, project, &theirs, &own);
            let mut lines: BTreeMap<&str, Vec<&Line>> = BTreeMap::new();
            // What is hidden isn't among those of the folder.
            let apart = self.model.is_hidden(&branch);
            let there = if apart {
                let paths = own.iter().map(|&e| self.model.path_of_edit(e)).collect();
                self.lines_in(&at, &paths)
            } else {
                vec![]
            };
            let all = if apart { &there } else { &theirs.lines };
            for line in all.iter().filter(|l| own.contains(&l.edit)) {
                lines.entry(&line.path).or_default().push(line);
            }
            let mut uses: BTreeSet<String> = BTreeSet::new();
            for (path, lines) in lines.into_iter().take(left) {
                if uses.iter().any(|b| is_own(b)) {
                    break;
                }
                left -= 1;
                let text = match apart {
                    true => text(path).unwrap_or_default(),
                    false => project.text(path).to_string(),
                };
                let numbers = lines.iter().map(|l| l.at).collect();
                let hits = match asked(project, path, &text, &numbers) {
                    Some(asked) => have.answer(path, &asked),
                    None => have.by_name(path, &text, &lines),
                };
                let sure = hits.into_iter().filter(|h| h.must && h.sure);
                let of = sure.filter_map(|h| self.model.branch_of(theirs.lines[h.line].edit));
                uses.extend(of.filter(|b| *b != UNATTRIBUTED).map(String::from));
            }
            next.extend(uses.iter().cloned());
            out.insert(branch, uses);
        }
        out
    }

    /// Why a landing is refused that uses what it does not have. Needs are found without a
    /// compiler and may be wrong, so there is a way to do it anyway. `all` is for everybody's.
    pub fn refuse_lacking(
        &self,
        branch: &str,
        all: bool,
        lack: &Lack,
        owners: &Owners,
        args: &Value,
        me: &str,
    ) -> String {
        let what = match lack.keys().all(|n| !n.hidden.is_empty()) {
            true => "what is hidden",
            false => "what is not committed yet",
        };
        let ways = self.ways_on(branch, all, owners, args, me);
        format!(
            "not landed: it uses {what}, and the commit would be broken without it:\n  {}\n{}\nIf it works all the same, as nothing was compiled to find it out: \
             add `--lacking`.",
            some(&self.told_lack(lack, me), 12, "\n  ", "\n  "),
            ways.join("\n")
        )
    }

    /// What to do about it, with commands that can be run as they are.
    fn ways_on(
        &self,
        branch: &str,
        all: bool,
        owners: &Owners,
        args: &Value,
        me: &str,
    ) -> Vec<String> {
        let lead = lead_of(branch);
        let options = options(args);
        let group = if args["group"] == true { " --with-subagents" } else { "" };
        let mut out = Vec::new();
        if !owners.hidden.is_empty() {
            out.push(self.way_back(&owners.hidden, me));
            if !self.may_unhide_all(&owners.hidden, me) {
                return out;
            }
            // Then there is nothing left to ask of others.
            let what = if all { "--all".into() } else { format!("{branch}{group}") };
            let whole = all || owners.others.is_empty() && owners.unclear.is_empty();
            if whole && !owners.own {
                out.push(format!("Then `{CFORK} land {what}{options}` has it."));
            }
        }
        if owners.own {
            out.push(match all {
                true => "Some of it was left out: take that along.".into(),
                false => format!("Some of it is {branch}'s own and was left out: take that along."),
            });
        }
        if all {
            return out;
        }
        if !owners.unclear.is_empty() {
            let with: Vec<String> =
                owners.unclear.iter().take(6).map(|p| format!("--with {}", quoted(p))).collect();
            out.push(format!(
                "Nobody knows who made some of it. If it was {branch}: add `{}`.",
                with.join(" ")
            ));
        }
        let near = |b: &String| lead_of(b) == lead;
        let together = !owners.others.is_empty() && owners.others.keys().all(near);
        if together {
            let one = format!("`{CFORK} land {lead} --with-subagents{options}`");
            out.push(if is_below(me, lead) {
                format!("In one commit with theirs: that is for {lead} to do, with {one}.")
            } else {
                format!("In one commit with theirs: {one}.")
            });
        }
        let free = owners.others.iter().filter(|(_, o)| !o.both && !o.gone);
        // While something else is wrong, waiting would be in vain.
        let free = free.filter(|_| !owners.own);
        if let Some((after, other)) = free.max_by_key(|(_, o)| o.brings.len()) {
            let rest = match owners.others.len() > other.brings.len() + 1 {
                true => " The rest has to be in by then, too.",
                false => "",
            };
            out.push(format!(
                "To let it land by itself once {after} has: `{CFORK} land {branch}{group} --after {after}{options}`.{rest}"
            ));
        }
        let names = |of: &dyn Fn(&Other) -> bool| {
            let found = owners.others.iter().filter(|(_, o)| of(o));
            found.map(|(b, _)| b.clone()).collect::<Vec<_>>()
        };
        let and = |names: &[String]| some(names, 4, ", ", " ");
        let follow = names(&|o| o.follows);
        if !follow.is_empty() {
            out.push(match &follow[..] {
                [b] => format!(
                    "{b} waits for {branch} and lands right after it, so here `--lacking` is right."
                ),
                all => format!(
                    "{} wait for {branch} and land right after it, so here `--lacking` is right.",
                    and(all)
                ),
            });
        }
        // In one commit with theirs nobody is in the way.
        let both = names(&|o| o.both && !o.follows && !together);
        let there = names(&|o| o.both && !o.follows && !o.gone && !together);
        match &both[..] {
            [] => {}
            [b] if there.is_empty() => out.push(format!(
                "{b} uses work of {branch}, too, and is gone. Both in one commit, with \
                 everybody's: `{CFORK} land --all`. Or yours with `--lacking`, and right after it \
                 `{CFORK} land {b}`."
            )),
            [b] => out.push(format!(
                "{b} uses work of {branch}, too, so neither can wait for the other. Agree who goes \
                 first, with `--lacking`; the other lands right after. Or everybody's work in one \
                 commit: `{CFORK} land --all`."
            )),
            all => out.push(format!(
                "{} use work of {branch}, too, so none can wait for the others. Everybody's work in \
                 one commit: `{CFORK} land --all`. Or agree who goes first, with `--lacking`; the \
                 others land right after.",
                and(all)
            )),
        }
        let gone = names(&|o| o.gone && !o.both);
        if !gone.is_empty() {
            let commands = gone.iter().take(4).map(|b| format!("`{CFORK} land {b}`"));
            let commands = commands.collect::<Vec<_>>().join(", ");
            out.push(match &gone[..] {
                [b] => format!(
                    "{b} is gone and lands nothing by itself. If its work is whole, that first: \
                     {commands}."
                ),
                all => format!(
                    "{} are gone and land nothing by themselves. If their work is whole, that \
                     first: {commands}.",
                    and(all)
                ),
            });
        }
        out
    }
}

/// Everybody that somebody needs, also through others.
fn reach(users: &BTreeMap<String, BTreeSet<String>>, from: &str) -> BTreeSet<String> {
    let (mut out, mut next) = (BTreeSet::new(), vec![from]);
    while let Some(at) = next.pop() {
        for one in users.get(at).into_iter().flatten() {
            if out.insert(one.clone()) {
                next.push(one);
            }
        }
    }
    out
}

/// The first of several things.
pub fn some(all: &[String], most: usize, between: &str, before: &str) -> String {
    let more = match all.len().saturating_sub(most) {
        0 => String::new(),
        n => format!("{before}and {n} more"),
    };
    format!("{}{more}", all[..all.len().min(most)].join(between))
}

/// Some names as they are in code.
pub fn listed(names: &BTreeSet<String>) -> String {
    let names: Vec<String> = names.iter().take(3).map(|n| format!("`{n}`")).collect();
    names.join(", ")
}

/// What a landing was asked for with, to be asked for again.
pub fn options(args: &Value) -> String {
    let mut out = String::new();
    for flag in ["unfinished", "leave"] {
        if args[flag] == true {
            out.push_str(&format!(" --{flag}"));
        }
    }
    for flag in ["with", "without"] {
        for what in args[flag].as_array().into_iter().flatten().filter_map(Value::as_str) {
            out.push_str(&format!(" --{flag} {}", quoted(what)));
        }
    }
    for flag in ["message", "test"] {
        if let Some(text) = args[flag].as_str() {
            out.push_str(&format!(" --{flag} {}", quoted(text)));
        }
    }
    out
}
