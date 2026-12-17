//! Uncommitted edits that go from one agent to another, so that the other can commit them now.
//! Only who has them gives them away, with `cfork give`. `cfork land --with e12 --ask` asks for
//! them and lands by itself once they are there.

use crate::agents::{Agent, Item};
use crate::commands::{Reply, say};
use crate::core::{Core, UNATTRIBUTED, UPSTREAM};
use crate::lacking::{options, some};
use crate::landing::Waiting;
use crate::model::is_below;
use crate::relay::CFORK;
use crate::util::plural;
use anyhow::{Result, bail, ensure};
use cfork_core::{Id, Target};
use serde_json::{Value, json};
use std::collections::{BTreeMap, BTreeSet};

/// Most of somebody's work is not handed over edit by edit.
const MOST: usize = 12;

impl Core {
    /// "e10, e11".
    pub fn labels(&self, edits: &BTreeSet<Id>) -> String {
        edits.iter().map(|&e| self.model.label(e)).collect::<Vec<_>>().join(", ")
    }

    /// "e10, e11 (src/a.ts, src/b.ts)".
    fn labels_with_files(&self, edits: &BTreeSet<Id>) -> String {
        let files: BTreeSet<String> = edits.iter().map(|&e| self.model.path_of_edit(e)).collect();
        let files = some(&files.into_iter().collect::<Vec<_>>(), 6, ", ", " ");
        format!("{} ({files})", self.labels(edits))
    }

    fn owner(&self, edit: Id) -> String {
        self.model.branch_of(edit).unwrap_or_default().into()
    }

    /// Edits by who has them now.
    fn by_owner(&self, edits: &BTreeSet<Id>) -> BTreeMap<String, BTreeSet<Id>> {
        let mut out: BTreeMap<String, BTreeSet<Id>> = BTreeMap::new();
        for &e in edits {
            out.entry(self.owner(e)).or_default().insert(e);
        }
        out
    }

    /// Whether somebody has to be asked for the edits of a branch: not the person, whose edits an
    /// agent may claim, and nobody's neither.
    pub fn is_agents(&self, branch: &str) -> bool {
        branch != self.human && branch != UNATTRIBUTED && branch != UPSTREAM && branch != "git"
    }

    /// Whether an edit changes what another one wrote, or brings back what it took out.
    fn changes(&self, later: Id, edit: Id) -> bool {
        self.model.edit(later).is_some_and(|(l, _)| {
            l.ops.iter().any(|op| {
                op.delete.iter().any(|line| line.edit == edit)
                    || op.restores.iter().any(|r| r.cuts.contains(&edit))
            })
        })
    }

    /// These edits with all that has to go along: what they build on of the same owner, and what
    /// that one has changed in them since. Without the first they bring lines that nobody meant to
    /// give, without the second a version that is in the folder no more.
    fn whole(&self, edits: &BTreeSet<Id>) -> BTreeSet<Id> {
        let away = self.model.away();
        let mut all = edits.clone();
        let mut next: Vec<Id> = edits.iter().copied().collect();
        while let Some(e) = next.pop() {
            let same = |o: &Id| {
                !self.model.landed.contains(o)
                    && self.model.branch_of(*o) == self.model.branch_of(e)
            };
            let on = self.model.builds_on(e).into_iter();
            let since = self.model.built_on(e).into_iter();
            let since = since.filter(|&o| !away.contains(&o) && self.changes(o, e));
            let more: Vec<Id> = on.chain(since).filter(same).collect();
            next.extend(more.into_iter().filter(|&o| all.insert(o)));
        }
        all
    }

    /// Why these can't go to somebody else as they are, and what would work. `command` is the one
    /// for other edits.
    fn why_not(
        &self,
        edits: &BTreeSet<Id>,
        me: &str,
        command: &dyn Fn(&BTreeSet<Id>) -> String,
    ) -> Option<String> {
        let away = self.model.away();
        let hidden: BTreeSet<Id> = edits.intersection(&away).copied().collect();
        if !hidden.is_empty() {
            let hides = self.hides();
            let by: BTreeSet<Target> =
                hidden.iter().flat_map(|&e| self.kept_by(e, &hides)).collect();
            return Some(format!(
                "{} is not in the folder{}, and only what is there can land. {}",
                self.labels(&hidden),
                crate::hidden::hidden_by(&hides, &by, me),
                self.way_back(&by, me)
            ));
        }
        let mut lost = self.model.clashes().into_iter();
        let lost = lost
            .find(|c| std::iter::once(&c.loser).chain(&c.dependents).any(|e| edits.contains(e)));
        if let Some(c) = lost {
            let (id, owner) = (self.clash_id(c.loser), self.owner(c.loser));
            return Some(format!(
                "{} is in a clash that is still open, {id} at {}. First {owner} settles it, with \
                 an edit there or `{CFORK} yield {id}`",
                self.labels(edits),
                self.place(&c)
            ));
        }
        let whole = self.whole(edits);
        let more: BTreeSet<Id> = whole.difference(edits).copied().collect();
        if more.is_empty() {
            return None;
        }
        let on = |e: &Id| edits.iter().any(|&of| self.model.builds_on(of).contains(e));
        let (below, since): (BTreeSet<Id>, BTreeSet<Id>) = more.iter().partition(|e| on(e));
        let mut why = Vec::new();
        if !below.is_empty() {
            let is = if below.len() == 1 { "is" } else { "are" };
            let of = some(&self.each(&below), MOST, ", ", " ");
            why.push(format!("builds on {of}, which {is} not committed either"));
        }
        if !since.is_empty() {
            let of = some(&self.each(&since), MOST, ", ", " ");
            why.push(format!("was changed again by {of}"));
        }
        let why = format!("{} {}", self.labels(edits), why.join(", and "));
        if whole.len() > MOST {
            let owner = self.owner(*more.first()?);
            return Some(format!(
                "{why}. That is too much to go edit by edit: let {owner} land first"
            ));
        }
        Some(format!("{why}. All of it can go: `{}`", command(&whole)))
    }

    fn each(&self, edits: &BTreeSet<Id>) -> Vec<String> {
        edits.iter().map(|&e| self.model.label(e)).collect()
    }

    /// Edits that a landing of `branch` was asked to take and that another agent has: an error if
    /// they can't go there, and otherwise who has to agree first, if anybody.
    pub fn consent(
        &self,
        theirs: &BTreeSet<Id>,
        branch: &str,
        me: &str,
        args: &Value,
    ) -> Result<Option<(BTreeSet<Id>, String)>> {
        if theirs.is_empty() {
            return Ok(None);
        }
        let owners = self.by_owner(theirs);
        let asked: BTreeSet<Id> = owners
            .iter()
            .filter(|(owner, _)| !self.is_gone(owner, me))
            .flat_map(|(_, edits)| edits.iter().copied())
            .collect();
        let ask = |edits: &BTreeSet<Id>, always: bool| {
            let mut args = args.clone();
            let with = args["with"].as_array().into_iter().flatten();
            let mut with: Vec<Value> = with
                .filter(|w| {
                    let edit = w.as_str().and_then(|w| self.model.parse_label(w));
                    edit.is_none_or(|e| !edits.contains(&e))
                })
                .cloned()
                .collect();
            with.extend(edits.iter().map(|&e| Value::from(self.model.label(e))));
            args["with"] = with.into();
            let ask = if always || !asked.is_empty() { " --ask" } else { "" };
            let group = if args["group"] == true { " --with-subagents" } else { "" };
            format!("{CFORK} land {branch}{group}{}{ask}", options(&args))
        };
        for edits in owners.values() {
            if let Some(why) = self.why_not(edits, me, &|all| ask(&(all | theirs), false)) {
                bail!("not landed: {why}");
            }
        }
        if asked.is_empty() {
            return Ok(None);
        }
        let of = self.by_owner(&asked);
        let whose: Vec<String> =
            of.iter().map(|(owner, edits)| format!("{} of {owner}", self.labels(edits))).collect();
        let who = of.keys().cloned().collect::<Vec<_>>().join(" and ");
        let how = if me == self.human {
            let give = |edits: &BTreeSet<Id>| self.give_command(edits, branch);
            let all: Vec<String> = of.values().map(|e| format!("`{}`", give(e))).collect();
            format!("You can decide that: {}.", all.join(" and "))
        } else {
            format!("To ask {who} for it: `{}`. Once given, it lands by itself.", ask(theirs, true))
        };
        let to = if branch == me { "yours".into() } else { format!("{branch}'s") };
        let text = format!("not landed: {} is not {to} to commit yet. {how}", whose.join(" and "));
        Ok(Some((asked, text)))
    }

    fn give_command(&self, edits: &BTreeSet<Id>, to: &str) -> String {
        format!("{CFORK} give {} --to {to}", self.each(edits).join(" "))
    }

    /// For `why`: how an agent gets to commit these now, if others have them.
    pub fn how_to_get(&self, edits: &BTreeSet<Id>, me: &str) -> String {
        let away = self.model.away();
        let mut edits = edits.clone();
        edits.retain(|e| !self.model.landed.contains(e) && !away.contains(e));
        let mut out = String::new();
        for (owner, edits) in self.by_owner(&edits) {
            if owner == me || me == self.human || !self.is_agents(&owner) {
                continue;
            }
            let whole = self.whole(&edits);
            if whole.len() > MOST / 2 {
                continue;
            }
            let with: Vec<String> =
                self.each(&whole).iter().map(|e| format!("--with {e}")).collect();
            let (with, gone) = (with.join(" "), self.is_gone(&owner, me));
            out.push_str(&if gone {
                format!("to commit it with your work: `{CFORK} land {me} {with} -m \"...\"`\n")
            } else {
                format!(
                    "to commit it yourself now: `{CFORK} land {me} {with} --ask -m \"...\"` asks \
                     {owner} for it\n"
                )
            });
        }
        out
    }

    // ---- asking ----

    /// Asks others for edits that a landing is to have, and lets it wait for them. `data.now` says
    /// that nobody has to be asked.
    pub fn land_ask(
        &mut self,
        args: &Value,
        me: &str,
        key: Option<String>,
        by: &str,
    ) -> Result<Reply> {
        let (wait, files) = self.plan_asking(args, me, key, by)?;
        let Some(wait) = wait else {
            return Ok(Reply { text: String::new(), data: json!({ "now": true }) });
        };
        let (branch, asked) = (wait.branch.clone(), wait.asked.clone());
        let before = self.waiting.iter().find(|w| w.branch == branch);
        let known = before.map(|w| w.asked.clone()).unwrap_or_default();
        let test = wait.test.as_ref().map(|t| format!(", if `{t}` passes on it"));
        self.waiting.retain(|w| w.branch != branch);
        self.waiting.push(wait);
        self.save_waiting();
        let mut said = Vec::new();
        for (owner, edits) in self.by_owner(&asked) {
            // Once is enough.
            if edits.is_subset(&known) {
                said.push(format!("{owner} was asked for {} already.", self.labels(&edits)));
                continue;
            }
            let text = format!(
                "{branch} wants to commit {} of {owner} now. If that is whole: `{}`. It is \
                 {branch}'s to commit then, and you go on with the rest. If not, tell it: `{CFORK} \
                 tell {branch} \"...\"`.",
                self.labels_with_files(&edits),
                self.give_command(&edits, &branch)
            );
            let key = self.answers_for(&owner);
            let idle = key.as_ref().is_some_and(|k| self.agents[k].idle);
            let woken = self.inform(key.as_deref(), &owner, &text, true);
            said.push(format!(
                "Asked {owner} for {}{}.",
                self.labels(&edits),
                if idle && !woken { ", who is idle and sees it with its next prompt" } else { "" }
            ));
        }
        say(format!(
            "{} {branch} lands by itself once it has them{}: {}. You need not wait or ask again: \
             you get a message with the result, also after the end of your turn. It commits your \
             work as it is now. To call it off: `{CFORK} land {branch} --cancel`",
            said.join(" "),
            test.unwrap_or_default(),
            plural(files, "file"),
        ))
    }

    // ---- giving ----

    /// Gives edits to another agent. They count as its work from then on, whoever wrote them.
    pub fn give(&mut self, args: &Value, me: &str, by: &str) -> Result<Reply> {
        let to = self.branch_named(args["to"].as_str().unwrap_or_default(), me)?;
        let mut edits = BTreeSet::new();
        let named = args["edits"].as_array().into_iter().flatten().filter_map(Value::as_str);
        for what in named.flat_map(|w| w.split(',')).map(str::trim).filter(|w| !w.is_empty()) {
            let edit = self.model.parse_label(what).filter(|&e| self.model.edit(e).is_some());
            let Some(edit) = edit else {
                bail!("there is no edit {what}. `{CFORK} log <file>` has their numbers, like e12");
            };
            edits.insert(edit);
        }
        self.may_give(&edits, &to, me)?;
        let owners = self.by_owner(&edits);
        ensure!(
            owners.len() == 1,
            "not given: these are of several, {}. One command for each",
            owners.keys().cloned().collect::<Vec<_>>().join(" and ")
        );
        let from = owners.into_keys().next().expect("just counted");
        if let Some(why) = self.why_not(&edits, me, &|all| self.give_command(all, &to)) {
            bail!("not given: {why}");
        }
        let key = self.receiver(&to, me, &edits)?;
        self.model.give(by, &to, &edits)?;

        let what = self.labels_with_files(&edits);
        let waits = self.move_waiting(&edits, &from, &to);
        let text = match waits {
            Waits::No => format!(
                "{from} gave you {what}. It is yours to commit now, as if you had written it: \
                 `{CFORK} land {to} -m \"...\"`"
            ),
            Waits::More => format!("{from} gave you {what}. It lands with your work that waits"),
            Waits::Ready => String::new(),
        };
        if !text.is_empty() && to != me {
            self.inform(key.as_deref(), &to, &text, matches!(waits, Waits::No));
        }
        let mut out = format!("Gave {what} to {to}.");
        if matches!(waits, Waits::Ready) {
            out.push_str(&format!(" {to} lands it by itself now."));
        }
        let mut on = BTreeSet::new();
        for &e in &edits {
            on.extend(self.model.built_on(e));
        }
        on.retain(|e| !self.model.landed.contains(e) && self.owner(*e) == from);
        if !on.is_empty() {
            out.push_str(&format!(
                " {} of {from} builds on it: `{CFORK} land {from} --after {to}` waits for that \
                 commit, and without `--after` it comes along.",
                some(&self.each(&on), 6, ", ", " ")
            ));
        }
        // Nobody gives half of something on purpose.
        let mut lack = self.missing_of(&to);
        lack.retain(|need, _| need.author == from && need.hidden.is_empty());
        if !lack.is_empty() {
            let lack = some(&self.told_lack(&lack, me), 6, ", ", " ");
            out.push_str(&format!(
                " But {to} can't land before this is committed or given too, as it uses it: {lack}."
            ));
        }
        say(out)
    }

    /// Only who has an edit gives it away, and who got it only gives it back.
    fn may_give(&self, edits: &BTreeSet<Id>, to: &str, me: &str) -> Result<()> {
        ensure!(!edits.is_empty(), "which edits? `{CFORK} give e12 --to {to}`");
        let mine = |branch: &str| branch == me || is_below(branch, me) || me == self.human;
        for &e in edits {
            let (label, owner) = (self.model.label(e), self.owner(e));
            let author = self.model.edit(e).map_or("", |(e, _)| &e.by.branch);
            ensure!(!self.model.landed.contains(&e), "not given: {label} is committed already");
            ensure!(owner != to, "not given: {label} is {to}'s already");
            if me == self.human {
                continue;
            }
            if !self.is_agents(&owner) {
                bail!(
                    "not given: {label} is recorded as {}. If it is yours, land it with \
                     `{CFORK} land {me} --with {label}`",
                    if owner == self.human { "the person's" } else { "of unclear origin" }
                );
            }
            match (mine(&owner), mine(author)) {
                (true, true) => {}
                (true, false) => ensure!(
                    to == author,
                    "not given: {author} wrote {label} and gave it to {owner}, so only {author} \
                     gives it to others. Back to it: `{CFORK} give {label} --to {author}`"
                ),
                (false, true) => ensure!(
                    self.is_gone(&owner, me),
                    "not given: {owner} has {label} now, and only {owner} can give it back. Ask \
                     with `{CFORK} tell {owner} \"...\"`"
                ),
                (false, false) if to == me => bail!(
                    "not given: {label} is {owner}'s, and only {owner} can give it away. {}",
                    self.how_to_get(&BTreeSet::from([e]), me).trim_end()
                ),
                (false, false) => {
                    bail!("not given: {label} is {owner}'s, and only {owner} can give it away")
                }
            }
        }
        Ok(())
    }

    /// The agent that gets them, if there is somebody to commit them.
    fn receiver(&self, to: &str, me: &str, edits: &BTreeSet<Id>) -> Result<Option<String>> {
        if to == self.human {
            return Ok(None);
        }
        ensure!(self.is_agents(to), "not given: {to} is nobody who could commit it");
        if self.model.is_hidden(to) {
            let targets = BTreeSet::from([Target::Branch(to.into())]);
            bail!(
                "not given: {to} is not in the folder{}, and only what is there can land. {}",
                crate::hidden::hidden_by(&self.hides(), &targets, me),
                self.way_back(&targets, me)
            );
        }
        let of = self.agents.values().filter(|a| a.branch == to);
        let agent = of.max_by_key(|a| (a.sub.is_none(), a.live(), a.last));
        // Its landing goes on without it.
        let asked = self.waiting.iter().any(|w| w.branch == to && !w.asked.is_disjoint(edits));
        let there = |a: &Agent| a.live() || self.waker(&a.key, "").is_some();
        if asked || agent.is_some_and(there) {
            return Ok(agent.map(|a| a.key.clone()));
        }
        let lead = crate::model::lead_of(to);
        let instead = match lead != to && !self.is_gone(lead, to) {
            true => format!("Give it to {lead}, who started it"),
            false => "Commit it with your own work, or give it to somebody who is there".into(),
        };
        bail!("not given: {to} is no longer at work, and nobody would commit it. {instead}")
    }

    /// Landings that wait go on with what each has now.
    fn move_waiting(&mut self, edits: &BTreeSet<Id>, from: &str, to: &str) -> Waits {
        let mut out = Waits::No;
        let (what, mut over) = (self.labels(edits), Vec::new());
        for w in &mut self.waiting {
            // A turn in the queue is for the edits already requested. A later gift
            // stays out. Transfers within --all leave the requested set unchanged.
            if w.all || w.queued() && w.branch == to {
                continue;
            }
            if w.branch == to {
                w.edits.extend(edits);
                w.theirs.retain(|e| !edits.contains(e));
                let model = &self.model;
                let has = |e: &Id| model.landed.contains(e) || model.branch_of(*e) == Some(to);
                let ready = if w.asked.is_empty() {
                    w.theirs.iter().all(|e| model.landed.contains(e))
                } else {
                    w.asked.iter().all(has)
                };
                out = if ready { Waits::Ready } else { Waits::More };
                continue;
            }
            if !w.asked.is_disjoint(edits) {
                over.push((w.branch.clone(), format!("{from} gave {what} to {to} instead")));
                continue;
            }
            // With its subagents, if it was one of them that got it.
            if !is_below(to, &w.branch) {
                w.edits.retain(|e| !edits.contains(e));
            }
            if w.edits.is_empty() {
                over.push((w.branch.clone(), format!("all of it was given to {to}")));
            }
        }
        for (branch, why) in over {
            let text = format!("{branch} no longer waits to be landed: {why}");
            self.end_wait(&branch, &text, false);
        }
        self.save_waiting();
        out
    }

    /// Those who ask don't wait for somebody who has left: nobody has to agree any more.
    pub fn warn_of_the_unasked(&mut self) {
        let gone = |w: &Waiting| {
            let open = w.asked.iter().filter(|e| !self.model.landed.contains(e));
            let mut owners = open.map(|&e| self.owner(e)).filter(|o| *o != w.branch);
            owners.find(|o| self.is_gone(o, &w.by))
        };
        let found: Vec<(Waiting, String)> =
            self.waiting.iter().filter_map(|w| Some((w.clone(), gone(w)?))).collect();
        for (w, owner) in found {
            let open = w.asked.iter().filter(|e| !self.model.landed.contains(e));
            let with: String = open.map(|&e| format!(" --with {}", self.model.label(e))).collect();
            let text = format!(
                "{owner} ended without giving you what you asked for, so nobody has to agree any \
                 more. If it is whole, `{CFORK} land {}{with}` commits it with your work.",
                w.branch
            );
            self.end_wait(&w.branch, &text, true);
        }
    }

    /// How a landing that had to ask came to what it has, for its result.
    pub fn came_by(&self, w: &Waiting) -> String {
        let got = |e: &Id| self.model.branch_of(*e) == Some(&w.branch[..]);
        let got: BTreeSet<Id> = w.asked.iter().copied().filter(got).collect();
        if w.asked.is_empty() {
            format!("{} has landed", w.after)
        } else if got.is_empty() {
            format!("{} committed {} itself", w.after, self.labels(&w.asked))
        } else {
            format!("{} gave you {}", w.after, self.labels(&got))
        }
    }

    /// Work that was handed over and is not committed yet is in the folder for two branches, so
    /// neither can be taken out as a whole.
    pub fn refuse_to_hide(&self, branch: &str) -> Option<String> {
        let (edit, to) = self.model.given().find(|(e, to)| {
            *to == branch || self.model.edit(*e).is_some_and(|(e, _)| e.by.branch == branch)
        })?;
        let (label, from) = (self.model.label(edit), &self.model.edit(edit)?.0.by.branch);
        Some(format!(
            "{branch} can't be hidden as a whole: {from} gave {label} to {to}, and it is not \
             committed yet. `{CFORK} land {to}` does that, and `{CFORK} give {label} --to {from}` \
             gives it back"
        ))
    }

    /// Edits in a landing that its branch did not write itself, by who did.
    pub fn written_by_others(
        &self,
        own: &BTreeSet<Id>,
        group: &BTreeSet<String>,
    ) -> BTreeMap<String, String> {
        let mut out: BTreeMap<String, BTreeSet<Id>> = BTreeMap::new();
        for &e in own {
            if let Some((edit, _)) = self.model.edit(e)
                && !group.contains(&edit.by.branch)
                && self.is_agents(&edit.by.branch)
                && edit.by.author != UNATTRIBUTED
            {
                out.entry(edit.by.branch.clone()).or_default().insert(e);
            }
        }
        out.into_iter().map(|(branch, edits)| (branch, self.labels(&edits))).collect()
    }

    /// Tells an agent something, and wakes it if it is idle and that can be done. Says whether it
    /// was woken. What nobody is there to read is kept for the person.
    pub fn inform(&mut self, key: Option<&str>, branch: &str, text: &str, todo: bool) -> bool {
        // A subagent may be gone by now.
        let key = key.map(|k| self.reach(k));
        if let Some(key) = &key
            && self.agents.contains_key(key)
        {
            if self.wake(key, &format!("[clusterfork] {text}")) {
                return true;
            }
            let agent = self.agents.get_mut(key).expect("just checked");
            agent.push(if todo { Item::Todo(text.into()) } else { Item::News(text.into()) });
            let here = agent.live();
            self.touch(key);
            if here {
                return false;
            }
        }
        // Nobody else is there to read it.
        let to = self.human.clone();
        let entry = crate::store::Entry::Tell { from: branch.into(), to, text: text.into() };
        if let Err(e) = self.model.store.note(self.model.pos(), &entry) {
            eprintln!("a message for {branch}: {e:#}");
        }
        false
    }
}

/// What a landing of the receiver does that waits already.
enum Waits {
    No,
    /// It still waits for something else.
    More,
    Ready,
}
