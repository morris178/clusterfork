//! A commit that uses others' uncommitted work: whose that is, and the ways to get it in there.

use crate::core::{Core, UNATTRIBUTED};
use crate::model::{is_below, lead_of};
use crate::needs::{Works, told};
use crate::util::quoted;
use cfork_core::Id;
use serde_json::Value;
use std::collections::{BTreeMap, BTreeSet};

/// Of how many others it is worked out whether they use the branch's work in turn.
const ASKED: usize = 3;

/// Somebody whose work a commit lacks.
struct Other {
    /// Uses work of the branch as well, so it cannot be committed first either.
    both: bool,
    /// Its landing already waits for the branch's.
    follows: bool,
    /// Nobody is there any more who would commit it.
    gone: bool,
    /// How many of the others it needs itself. Once it has landed, theirs is in, too.
    needs: usize,
}

/// What a commit lacks, by who can do something about it.
#[derive(Default)]
pub struct Lack {
    /// The branch's own work, left out with `--without`.
    own: bool,
    /// Files with edits of which nobody knows the author.
    unclear: BTreeSet<String>,
    others: BTreeMap<String, Other>,
}

impl Lack {
    /// Whether waiting for this branch could never end well.
    pub fn is_in_vain(&self, after: &str) -> bool {
        self.own || self.others.get(after).is_some_and(|o| o.both)
    }
}

impl Core {
    /// What a branch would lack if it were committed now.
    fn missing_of(&self, branch: &str) -> Works {
        let open = self.model.unlanded(branch);
        let open = open.difference(&self.passing(&open)).copied().collect();
        self.needs(self.model.land_set_of(open), branch).must
    }

    /// What would stop a branch from landing now, in words.
    pub fn lacks_now(&self, branch: &str) -> Option<String> {
        Some(told(&self.missing_of(branch))).filter(|t| !t.is_empty())
    }

    /// The uncommitted edits of an author, on whatever branch.
    fn works_of(&self, author: &str) -> BTreeSet<Id> {
        let all = self.model.branches().flat_map(|b| self.model.unlanded(b));
        let by = |e: &Id| self.model.edit(*e).is_some_and(|(e, _)| e.by.author == author);
        all.filter(by).collect()
    }

    /// Whose commits would have the work that a name in `Works` stands for. That may be several
    /// names, of those who may have done it.
    pub fn branch_behind(&self, author: &str) -> Option<String> {
        let edit = self.works_of(author).into_iter().next_back()?;
        let branch = self.model.edit(edit)?.0.by.branch.clone();
        (branch != UNATTRIBUTED).then_some(branch)
    }

    /// Whether the landing of one branch waits for that of another, perhaps through others.
    pub fn waits_behind(&self, branch: &str, after: &str) -> bool {
        let next = |at: &str| self.waiting.iter().find(|w| w.branch == at).map(|w| &w.after[..]);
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

    pub fn lack(&self, branch: &str, group: &BTreeSet<String>, must: &Works, me: &str) -> Lack {
        let mut lack = Lack::default();
        let is_own = |b: &str| b == branch || group.contains(b);
        let mut branches: BTreeSet<String> = BTreeSet::new();
        for (author, path) in must.keys() {
            match self.branch_behind(author) {
                Some(b) if is_own(&b) => lack.own = true,
                Some(b) => _ = branches.insert(b),
                None => _ = lack.unclear.insert(path.clone()),
            }
        }
        for (i, b) in branches.iter().enumerate() {
            let theirs = if i < ASKED { self.missing_of(b) } else { Works::new() };
            let theirs: BTreeSet<String> =
                theirs.keys().filter_map(|(author, _)| self.branch_behind(author)).collect();
            let follows = self.waits_behind(b, branch);
            let other = Other {
                both: follows || theirs.iter().any(|t| is_own(t)),
                follows,
                gone: self.is_gone(b, me),
                needs: theirs.intersection(&branches).count(),
            };
            lack.others.insert(b.clone(), other);
        }
        lack
    }

    /// Why a landing is refused that uses what it does not have. Needs are found by names and may
    /// be wrong, so there is a way to do it anyway.
    pub fn refuse_lacking(
        &self,
        branch: &str,
        must: &Works,
        lack: &Lack,
        args: &Value,
        me: &str,
    ) -> String {
        let each =
            must.iter().map(|(whose, names)| told(&Works::from([(whose.clone(), names.clone())])));
        let more = match must.len().saturating_sub(12) {
            0 => String::new(),
            n => format!("\n  and {n} more"),
        };
        format!(
            "not landed: it uses what is not committed yet, and the commit would be broken \
             without it:\n  {}{more}\n{}\nIf it works without that, as nothing was compiled to find \
             it out: add `--lacking`.",
            each.take(12).collect::<Vec<_>>().join("\n  "),
            self.ways_on(branch, lack, args, me).join("\n")
        )
    }

    /// What to do about it, with commands that can be run as they are.
    pub fn ways_on(&self, branch: &str, lack: &Lack, args: &Value, me: &str) -> Vec<String> {
        let lead = lead_of(branch);
        let options = options(args);
        let group = if args["group"] == true { " --with-subagents" } else { "" };
        let mut out = Vec::new();
        if lack.own {
            out.push(format!("Some of it is {branch}'s own and was left out: take that along."));
        }
        if !lack.unclear.is_empty() {
            let with: Vec<String> =
                lack.unclear.iter().take(6).map(|p| format!("--with {}", quoted(p))).collect();
            out.push(format!(
                "Nobody knows who made some of it. If it was {branch}: add `{}`.",
                with.join(" ")
            ));
        }
        let near = |b: &String| lead_of(b) == lead;
        let together = !lack.others.is_empty() && lack.others.keys().all(near);
        if together {
            let one = format!("`cfork land {lead} --with-subagents{options}`");
            out.push(if is_below(me, lead) {
                format!("In one commit with theirs: that is for {lead} to do, with {one}.")
            } else {
                format!("In one commit with theirs: {one}.")
            });
        }
        let free = lack.others.iter().filter(|(_, o)| !o.both && !o.gone);
        if let Some((after, _)) = free.max_by_key(|(_, o)| o.needs) {
            let rest = match lack.others.len() {
                1 => "",
                _ => " The rest has to be in by then, too.",
            };
            out.push(format!(
                "To let it land by itself once {after} has: `cfork land {branch}{group} --after {after}{options}`.{rest}"
            ));
        }
        for (b, other) in lack.others.iter().take(6) {
            if other.follows {
                out.push(format!(
                    "{b} waits for {branch} and lands right after it, so here `--lacking` is right."
                ));
            } else if other.both && !together {
                out.push(format!(
                    "{b} uses work of {branch}, too, so neither can wait for the other. Agree who \
                     goes first, with `--lacking`; the other lands right after. Or everybody's work \
                     in one commit: `cfork land --all`."
                ));
            } else if other.gone && !other.both {
                out.push(format!(
                    "{b} is gone and lands nothing by itself. If its work is whole, that first: \
                     `cfork land {b}`."
                ));
            }
        }
        out
    }
}

/// What a landing was asked for with, to be asked for again.
fn options(args: &Value) -> String {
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
