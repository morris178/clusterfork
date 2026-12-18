//! From branches to commits: what a landing contains, the copies to test it in, and landings that
//! wait for somebody else's.

use crate::agents::{Agent, Item};
use crate::builds::{self, Kept};
use crate::commands::{Reply, say};
use crate::core::{Core, UNATTRIBUTED};
use crate::daemon::Response;
use crate::git_out::{
    FileNow, clashes_with_head, commit_tree, export, land_files, sync_index, write_tree,
};
use crate::hidden::hidden_by;
use crate::lacking::{options, some};
use crate::model::{is_below, lead_of};
use crate::needs::{Lack, Need, Needs, Works, told};
use crate::notes::ranges;
use crate::relay::CFORK;
use crate::repo::Repo;
use crate::util::{self, plural};
use anyhow::{Context, Result, bail, ensure};
use cfork_core::{At, Clash, Id, Target, View};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use std::collections::{BTreeMap, BTreeSet};
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};
use std::time::{Duration, Instant};

const EVERYBODY: &str = "everybody";

/// A foreground test reserves the next commit while its command is alive. A background
/// landing already has a place in the queue and a process of its own.
pub struct Reservation {
    owner: crate::running::Process,
    until: Instant,
    branch: String,
}

/// A real reservation or queue worker is testing this commit. No commit is
/// published early. Its edit set lets us predict the tree of the next request.
pub struct Candidate {
    pid: u32,
    base: Option<String>,
    commit: String,
    edits: BTreeSet<Id>,
    /// Overlap permission for the local validator never extends to arbitrary tests.
    shared_only: bool,
}

/// A queued worker can test this tree before its turn, but must obtain a
/// fresh, ordinary landing plan before it can use the result.
#[derive(Clone, Debug, Serialize, Deserialize)]
struct Prediction {
    parent: String,
    tree: String,
    /// An automatic retry has no explicit test stored on the queued request.
    #[serde(default)]
    retest: Option<String>,
}

fn caller_pid(env: &Value) -> Result<u32> {
    env["cli_pid"].as_u64().map(|n| n as u32).context("no landing process")
}

/// A landing that starts by itself once it is ready and it is its turn.
#[derive(Clone, Debug, Default, Serialize, Deserialize)]
pub struct Waiting {
    pub branch: String,
    /// Empty when it only waits for a turn.
    pub after: String,
    #[serde(default)]
    pub all: bool,
    #[serde(default)]
    untested: bool,
    /// A requested shared validator is mandatory even if a merged pass arrives later.
    #[serde(default)]
    shared: bool,
    /// Who asked: an agent's key, or `None` for the person.
    key: Option<String>,
    pub by: String,
    /// The branch's own edits when it was asked for. Later ones are not part of it, so going on
    /// with the work does no harm.
    pub edits: BTreeSet<Id>,
    /// What was asked for of others. It lands once it has all of that, and then waits for nobody
    /// to land.
    #[serde(default)]
    pub asked: BTreeSet<Id>,
    /// What the other branch had not landed then.
    pub theirs: BTreeSet<Id>,
    /// Commit it also if it uses what is still not committed when its time comes.
    #[serde(default)]
    lacking: bool,
    message: Option<String>,
    pub test: Option<String>,
    /// Where the asker finds its programs. The daemon may have been started from elsewhere.
    path: Option<String>,
    /// The other branch was committed since.
    #[serde(default)]
    landed: bool,
    /// Told that the other one is gone without having landed.
    #[serde(default)]
    warned: bool,
    /// Told that the other one was taken out of the folder, where nothing of it can land.
    #[serde(default)]
    hidden: bool,
    /// While present the worker has no right to commit. Persist this with
    /// the pid so a daemon restart cannot accidentally promote it.
    #[serde(default)]
    prediction: Option<Prediction>,
    /// The process that tests and commits it.
    #[serde(default)]
    pid: Option<u32>,
}

/// Somebody else's lines in a landing, and why they are in it.
#[derive(Clone, Debug, Serialize, Deserialize)]
struct Along {
    branch: String,
    path: String,
    added: usize,
    removed: usize,
    because: String,
}

#[derive(Debug, PartialEq, Eq, Serialize, Deserialize)]
struct Deferred {
    loser: Id,
    owner: String,
    resolutions: BTreeSet<Id>,
}

struct Plan {
    deferred: Vec<Deferred>,
    branch: String,
    /// That and its subagents', if they were asked for.
    group: BTreeSet<String>,
    all: bool,
    /// The branch's edits, and what was claimed with `--with`.
    own: BTreeSet<Id>,
    /// Those and what they build on.
    set: BTreeSet<Id>,
    at: At,
    files: Vec<FileNow>,
    along: Vec<Along>,
    /// What it uses of others and does not have, in their version.
    uses: Works,
    /// What the commit would be broken without, or is likely to be.
    lack: Lack,
    /// To be committed without that.
    lacking: bool,
    left: Vec<String>,
    /// Edits of its own that are hidden.
    hidden: Vec<String>,
    /// Left out with `--without`.
    asked: Vec<String>,
    /// Its subagents' branches with work that stays uncommitted.
    below: Vec<String>,
    /// Edits in it that others have to give first, and what says so. Never landed like that.
    consent: Option<(BTreeSet<Id>, String)>,
    /// Why it cannot land as it is.
    stops: Vec<String>,
}

impl Waiting {
    fn new(plan: &Plan, args: &Value, key: Option<String>, by: &str) -> Self {
        let text = |name: &str| args[name].as_str().map(String::from);
        // A reservation can intervene between discovering a failed check and
        // asking to retest. Reassess an automatic guard when our turn comes.
        let automatic = args["shared_retest"] == true;
        Self {
            branch: plan.branch.clone(),
            all: plan.all,
            untested: automatic || args["untested"] == true,
            shared: args["shared"] == true,
            key,
            by: by.into(),
            edits: plan.own.clone(),
            lacking: plan.lacking,
            message: text("message"),
            test: if automatic { None } else { text("test") },
            path: text("path"),
            ..Self::default()
        }
    }

    pub fn queued(&self) -> bool {
        self.after.is_empty()
    }

    fn target(&self) -> &str {
        if self.all { "--all" } else { &self.branch }
    }

    pub fn is_run_by(&self, pid: u32) -> bool {
        self.pid == Some(pid)
    }
}

impl Core {
    /// Edits by one of a group, and nobody knows which. They are on the branch of the agent that
    /// started them all.
    fn unclear_near(&self, branch: &str) -> BTreeSet<Id> {
        let mut edits = match lead_of(branch) {
            lead if lead != branch => self.model.unlanded(lead),
            _ => BTreeSet::new(),
        };
        edits.retain(|&e| {
            let edit = self.model.edit(e);
            edit.is_some_and(|(e, meta)| {
                e.by.author == UNATTRIBUTED && meta.may.iter().any(|m| m == branch)
            })
        });
        edits
    }

    // ---- what a landing contains ----

    /// A frozen --after landing can hold the resolution of a clash that
    /// appears only when its prerequisite takes an earlier, mixed edit.
    /// Leave the winning lines in the prerequisite and the resolution in
    /// the second commit. Neither commit gains any edits by doing this.
    fn queued_resolution(
        &self,
        branch: &str,
        set: &BTreeSet<Id>,
        at: &At,
        c: &Clash,
    ) -> Option<Deferred> {
        let owner = self.model.branch_of(c.loser)?;
        if owner == branch || !set.contains(&c.loser) {
            return None;
        }
        let w = self.waiting.iter().find(|w| {
            w.branch == owner
                && w.after == branch
                && !w.landed
                && w.pid.is_none()
                && w.asked.is_empty()
                && w.edits.contains(&c.loser)
        })?;
        if !c.winners.iter().all(|&id| {
            w.theirs.contains(&id) && set.contains(&id) && self.model.branch_of(id) == Some(branch)
        }) || !self.model.away().is_disjoint(&w.edits)
        {
            return None;
        }
        let following = self.model.land_set_of(w.edits.clone());
        // Match next_landing: a partial commit that leaves another prerequisite
        // out wouldn't release this request.
        if following.difference(set).any(|&id| self.model.branch_of(id) == Some(branch)) {
            return None;
        }
        let next = At::set(
            self.model.landed.iter().chain(set).chain(&following).copied(),
            self.model.pos(),
        );
        let resolutions = self.model.text_resolutions(c, at, &next)?;
        if !resolutions.iter().all(|&id| {
            w.edits.contains(&id)
                && !set.contains(&id)
                && !self.model.landed.contains(&id)
                && self.model.branch_of(id) == Some(owner)
        }) {
            return None;
        }
        Some(Deferred { loser: c.loser, owner: owner.to_owned(), resolutions })
    }

    fn plan_landing(&self, args: &Value, me: &str) -> Result<Plan> {
        let waited = args["waited"].as_str().map(|b| self.waited(b)).transpose()?;
        let all = args["all"] == true;
        let named = args["branch"].as_str().unwrap_or_default();
        let (branch, mut group, own): (String, BTreeSet<String>, BTreeSet<Id>) = if all
            && waited.is_none()
        {
            let shown = self.model.branches().filter(|b| !self.model.is_hidden(b));
            let edits = shown.flat_map(|b| self.model.unlanded(b)).collect();
            (EVERYBODY.into(), BTreeSet::new(), edits)
        } else if let Some(w) = waited {
            let open = |e: &Id| !self.model.landed.contains(e);
            let own: BTreeSet<Id> = w.edits.iter().copied().filter(open).collect();
            let branches = own.iter().filter_map(|&e| self.model.branch_of(e));
            let group = branches.filter(|b| is_below(b, &w.branch)).map(String::from).collect();
            (w.branch.clone(), group, own)
        } else {
            let branch = self.branch_named(named, me)?;
            let group = self.group_named(named, me, args)?;
            let mut own: BTreeSet<Id> = group.iter().flat_map(|b| self.model.unlanded(b)).collect();
            for what in args["with"].as_array().into_iter().flatten().filter_map(Value::as_str) {
                own.extend(self.claimed(what, &branch)?);
            }
            (branch, group, own)
        };
        group.insert(branch.clone());
        if self.model.is_hidden(&branch) {
            let group = if args["group"] == true { " --with-subagents" } else { "" };
            let again = format!("{CFORK} land {branch}{group}{}", options(args));
            bail!("not landed: {}", self.refuse_hidden(&branch, &again, me));
        }
        // What one of its own group made, and nobody knows which, it may claim.
        let near = self.unclear_near(&branch);
        let theirs = own.iter().copied().filter(|&e| {
            let of = self.model.branch_of(e).unwrap_or_default();
            let asks = !all && waited.is_none() && !near.contains(&e);
            asks && !group.contains(of) && self.is_agents(of)
        });
        let consent = self.consent(&theirs.collect(), &branch, me, args)?;
        let below = |b: &&String| {
            !all && is_below(b, &branch) && !group.contains(*b) && {
                let edits = self.model.unlanded(b);
                !self.model.is_hidden(b) && edits != self.passing(&edits)
            }
        };
        let below: Vec<String> = self.model.branches().filter(below).cloned().collect();
        // What somebody took out of the folder is not to turn up in a commit.
        let gone = self.model.away();
        let hidden = self.files_of(own.intersection(&gone), None);
        let own: BTreeSet<Id> = own.difference(&gone).copied().collect();
        let own: BTreeSet<Id> = own.difference(&self.passing(&own)).copied().collect();
        let out: Vec<&str> =
            args["without"].as_array().into_iter().flatten().filter_map(Value::as_str).collect();
        let unwanted = self.unwanted(&own, &out)?;
        let asked = self.files_of(unwanted.iter(), None);
        let own: BTreeSet<Id> = own.difference(&unwanted).copied().collect();
        let set = self.model.land_set_of(own.clone());
        if set.is_empty() {
            let but = match (hidden.is_empty(), asked.is_empty()) {
                (_, false) => " but what you left out",
                (false, _) => " but hidden edits",
                _ => "",
            };
            let theirs = match below.first() {
                Some(_) => format!(
                    ". Its subagents have: {}. `{CFORK} land {branch} --with-subagents` commits \
                     that",
                    below.join(", ")
                ),
                None => String::new(),
            };
            bail!("{branch} has nothing{but} that is not committed yet{theirs}");
        }
        // A commit that silently lacks some of the agent's files looks finished and is not.
        let (mut left, mut stops) = (Vec::new(), Vec::new());
        let several = (all || group.len() > 1) && waited.is_none();
        let busy =
            if several && args["unfinished"] != true { self.at_work(&own, me) } else { vec![] };
        if !busy.is_empty() {
            stops.push(format!(
                "not landed: some are in the middle of a turn, and their files may be half done:\n  \
                 {}\nOnly your work: `{CFORK} land {me}`. All of it as it is, if they agree: add \
                 `--unfinished`.",
                some_lines(&busy)
            ));
        }
        if !all && branch != self.human && branch != UNATTRIBUTED {
            left = self.left_out(&self.human, &set);
            let mut unclear = self.left_out(UNATTRIBUTED, &set);
            let near = self.unclear_near(&branch);
            unclear.extend(self.files_of(near.difference(&set), Some(UNATTRIBUTED)));
            // Nobody has to say whose it is if it is not to be in there anyway.
            unclear.retain(|line| {
                let path = line.rsplit_once(" (").map_or(&line[..], |l| l.0);
                !out.iter().any(|w| is_in(path, w))
            });
            // What turned up while a landing waited is named in its result.
            if !unclear.is_empty() && args["leave"] != true && waited.is_none() {
                stops.push(format!(
                    "not landed: it is unclear who made these edits, and they would be left out:\n  \
                     {}\nYours: add `--with <file>` for each. Not yours: add `--leave`.",
                    unclear.join("\n  ")
                ));
            } else {
                left.extend(unclear);
            }
        }
        let at = At::set(self.model.landed.iter().chain(&set).copied(), self.model.pos());
        let mut blocking = BTreeSet::new();
        let mut deferred = Vec::new();
        let involved =
            |c: &Clash| set.contains(&c.loser) || c.dependents.iter().any(|id| set.contains(id));
        let open = self.model.clashes();
        for c in open.iter().filter(|c| involved(c)) {
            let owner = self.model.branch_of(c.loser).unwrap_or(UNATTRIBUTED);
            blocking.insert(if owner == me {
                self.describe_clash(c, true)
            } else {
                format!(
                    "clash {} at {} is still open. {owner} needs to settle it.",
                    self.clash_id(c.loser),
                    self.place(c)
                )
            });
        }
        // A subset can omit the edit that settled a loss. There is then
        // nothing to yield in merged, even for the author of the losing edit.
        for c in self.model.clashes_at(&at).iter().filter(|c| involved(c)) {
            if open.iter().any(|other| other.loser == c.loser && involved(other)) {
                continue;
            }
            if !own.contains(&c.loser)
                && let Some(proof) = self.queued_resolution(&branch, &set, &at, c)
            {
                deferred.push(proof);
            } else {
                blocking.insert(format!(
                    "clash {} in {} appears only in this proposed commit. Check `{CFORK} log -- {}` for the edits that settled it and include them in the landing plan.",
                    self.clash_id(c.loser), c.path, util::quoted(&c.path)
                ));
            }
        }
        if !blocking.is_empty() {
            let blocking: Vec<String> = blocking.into_iter().collect();
            stops.push(format!("{branch} has unsettled clashes:\n{}", blocking.join("\n")));
        }
        let files = land_files(&self.model, &self.repo, &self.model.landed_at(), &at)?;
        let project = self.project(&at);
        let (needs, lack) = self.lack_of(&project, &set, &at, &branch);
        let mut uses = needs.with;
        for (whose, names) in needs.lacks {
            uses.entry(whose).or_default().extend(names);
        }
        let mut must = lack.clone();
        must.retain(|need, _| need.sure);
        if !must.is_empty() && args["lacking"] != true {
            // A process of ours asks for what waited, and not whoever it is for.
            let me = waited.map_or(me, |w| &w.by);
            let owners = self.owners(&project, &branch, all, &group, &must, me);
            // What is to wait for others may lack theirs until then, if that can come at all.
            let after = args["after"].as_str().map(|a| self.branch_named(a, me)).transpose()?;
            if after.is_none_or(|a| owners.is_in_vain(&a)) {
                stops.push(self.refuse_lacking(&branch, all, &must, &owners, args, me));
            }
        }
        let along = if all { vec![] } else { self.along(&group, &own, &set, &at) };
        Ok(Plan {
            deferred,
            branch,
            group,
            all,
            own,
            set,
            at,
            files,
            along,
            uses,
            lack,
            lacking: args["lacking"] == true,
            left,
            hidden,
            asked,
            below,
            consent,
            stops,
        })
    }

    /// Others who have not finished their turn, with their files in a landing.
    fn at_work(&self, set: &BTreeSet<Id>, me: &str) -> Vec<String> {
        let busy = |name: &str| {
            let of = |a: &&Agent| a.name == name || a.branch == name;
            name != me && self.agents.values().filter(of).any(|a| a.busy() && a.branch != me)
        };
        let mut files: BTreeMap<String, BTreeSet<String>> = BTreeMap::new();
        for &id in set {
            let Some((e, meta)) = self.model.edit(id) else { continue };
            let of = self.model.branch_of(id).unwrap_or(&e.by.branch);
            let names = match of {
                // One of them may be writing it still.
                UNATTRIBUTED => meta.may.clone(),
                branch => vec![branch.to_string()],
            };
            for name in names.into_iter().filter(|n| busy(n)) {
                files.entry(name).or_default().insert(self.model.path_of_edit(id));
            }
        }
        let line = |(name, files): (String, BTreeSet<String>)| {
            let more = files.len().saturating_sub(6);
            let more = if more > 0 { format!(" and {more} more") } else { String::new() };
            let files: Vec<String> = files.into_iter().take(6).collect();
            format!("{name}: {}{more}", files.join(", "))
        };
        files.into_iter().map(line).collect()
    }

    /// Which lines of others a landing takes with it, per branch and file.
    fn along(
        &self,
        group: &BTreeSet<String>,
        own: &BTreeSet<Id>,
        set: &BTreeSet<Id>,
        at: &At,
    ) -> Vec<Along> {
        let names: BTreeMap<_, _> =
            self.model.files(at).into_iter().map(|(path, file)| (file, path)).collect();
        let mut groups: BTreeMap<(String, String), BTreeSet<Id>> = BTreeMap::new();
        for &e in set.difference(own) {
            let of = self.model.branch_of(e).filter(|b| !group.contains(*b));
            if let Some((of, (edit, _))) = of.zip(self.model.edit(e)) {
                let path = names.get(&edit.file).cloned();
                let path = path.unwrap_or_else(|| self.model.path_of_edit(e));
                groups.entry((of.into(), path)).or_default().insert(e);
            }
        }
        let describe = |((other, path), edits): ((String, String), BTreeSet<Id>)| {
            let blame = self.model.blame(at, &path);
            // What follows the last line end is no line.
            let text = self.model.content(at, &path).unwrap_or_default();
            let count = blame.len() - usize::from(text.ends_with(b"\n") && !blame.is_empty());
            let lines_of = |of: &BTreeSet<Id>| -> Vec<usize> {
                let by = |w: &cfork_core::Why| {
                    of.contains(&w.edit) || w.also.iter().any(|e| of.contains(e))
                };
                let shown = blame.iter().take(count).enumerate();
                shown.filter(|(_, w)| by(w)).map(|(i, _)| i + 1).collect()
            };
            let removed = edits.iter().filter_map(|&e| self.model.edit(e));
            let removed = removed.flat_map(|(e, _)| e.ops.iter().flat_map(|o| &o.delete));
            let committed = |id: Id| id == 0 || self.model.landed.contains(&id);
            let removed = removed.filter(|l| committed(l.edit)).count();
            let builds = |e: &Id| !self.model.builds_on(*e).is_disjoint(&edits);
            let mine: BTreeSet<Id> = own.iter().copied().filter(builds).collect();
            let direct = |e: &&Id| self.model.builds_on(**e).is_disjoint(&mine);
            let direct: BTreeSet<Id> = mine.iter().filter(direct).copied().collect();
            let names: Vec<String> = direct.iter().take(3).map(|&e| self.model.label(e)).collect();
            let more = if direct.len() > 3 { " and others" } else { "" };
            let places = ranges(lines_of(&direct).into_iter());
            let places = match places.len() {
                0 => String::new(),
                1..=3 => format!(" ({})", places.join(", ")),
                n => format!(" ({} and {} more places)", places[..2].join(", "), n - 2),
            };
            Along {
                added: lines_of(&edits).len(),
                removed,
                because: format!("{}{more}{places}", names.join(", ")),
                branch: other,
                path,
            }
        };
        groups.into_iter().map(describe).collect()
    }

    fn describe_plan(&self, plan: &Plan, me: &str) -> String {
        let landed = self.model.landed_at();
        let mut out =
            format!("Landing {} would commit {}:", plan.branch, plural(plan.files.len(), "file"));
        // Others' work in the same files that stays behind.
        let mut behind: BTreeMap<String, BTreeSet<String>> = BTreeMap::new();
        for other in self.model.branches().filter(|b| !self.model.is_hidden(b)) {
            for &e in self.model.unlanded(other).difference(&plan.set) {
                behind.entry(self.model.path_of_edit(e)).or_default().insert(other.clone());
            }
        }
        for (path, now) in plan.files.iter().take(40) {
            let old = self.model.content(&landed, path);
            let new = now.as_ref().map(|n| &n.0[..]);
            let what = match (&old, new) {
                (_, None) => "deleted".into(),
                (_, Some(new)) if new.contains(&0) => "binary".into(),
                (old, Some(new)) => {
                    let old = old.as_deref().unwrap_or_default();
                    let hunks = util::hunks(&util::lines(old), &util::lines(new));
                    let added: usize = hunks.iter().map(|h| h.new.len()).sum();
                    let removed: usize = hunks.iter().map(|h| h.old.len()).sum();
                    format!("+{added} -{removed}")
                }
            };
            let without = behind.get(path).map_or(String::new(), |b| {
                let names: Vec<&str> = b.iter().map(|b| b.as_str()).collect();
                format!("  (without newer lines of {})", names.join(", "))
            });
            out.push_str(&format!("\n  {path}  {what}{without}"));
        }
        if plan.files.len() > 40 {
            out.push_str(&format!("\n  and {} more", plan.files.len() - 40));
        }
        let whose = if plan.branch == me { "your".into() } else { format!("{}'s", plan.branch) };
        if !plan.along.is_empty() {
            out.push_str("\nIn it are uncommitted lines of others, who have not been asked:");
            for a in &plan.along {
                out.push_str(&format!(
                    "\n  {}  {}  +{} -{}, because {whose} {} builds on them",
                    a.branch, a.path, a.added, a.removed, a.because
                ));
            }
            // Lines brought along by an edit are already in the plan. Waiting
            // for their owner is optional, and can be impossible in this order.
            if let Some(other) =
                plan.along.iter().find(|a| self.waits_behind(&a.branch, &plan.branch))
            {
                out.push_str(&format!(
                    "\n{} is already waiting for {} to land. This plan includes the lines above. \
                     Keep the current order and omit `--after`.",
                    other.branch, plan.branch
                ));
            } else {
                let first = &plan.along[0].branch;
                out.push_str(&format!(
                    "\nTo let them commit those first: `{CFORK} land {} --after {first}`. To commit \
                     the rest now: `--without {}`",
                    plan.branch, plan.along[0].path
                ));
            }
        }
        out.push_str(&self.not_there(plan, me));
        if plan.all {
            let hidden: Vec<&str> = self
                .model
                .branches()
                .filter(|b| self.model.is_hidden(b) && !self.model.unlanded(b).is_empty())
                .map(|b| b.as_str())
                .collect();
            if !hidden.is_empty() {
                out.push_str(&format!("\nLeft out, as hidden branches: {}", hidden.join(", ")));
            }
        }
        if !plan.left.is_empty() {
            out.push_str(&format!(
                "\nLeft out, as not {}:\n  {}",
                if plan.branch == me { "yours".into() } else { format!("{}'s", plan.branch) },
                some_lines(&plan.left)
            ));
        }
        if !plan.asked.is_empty() {
            out.push_str(&format!("\nLeft out, as asked:\n  {}", some_lines(&plan.asked)));
        }
        if !plan.hidden.is_empty() {
            out.push_str(&format!("\nLeft out, as hidden:\n  {}", some_lines(&plan.hidden)));
        }
        out.push_str(&not_below(&plan.branch, &plan.below));
        for stop in plan.consent.iter().map(|c| &c.1).chain(&plan.stops) {
            out.push_str(&format!("\nAs it is, it would not land. {stop}"));
        }
        out
    }

    /// What a commit uses and does not have, although it is made. What stops it is said there.
    fn not_there(&self, plan: &Plan, me: &str) -> String {
        let key = |need: &Need| (need.author.clone(), need.path.clone());
        let mut uses = plan.uses.clone();
        for need in plan.lack.keys() {
            uses.remove(&key(need));
        }
        let part = |of: &dyn Fn(&Need) -> bool| {
            let mut lack = plan.lack.clone();
            lack.retain(|need, _| of(need));
            some(&self.told_lack(&lack, me), 6, ", ", " ")
        };
        let mut there: Vec<String> = Vec::new();
        if plan.lacking {
            there.push(part(&|n| n.sure && n.hidden.is_empty()));
        }
        there.push(told(&uses));
        there.retain(|t| !t.is_empty());
        let there = there.join(", ");
        let hidden = part(&|n| plan.lacking && n.sure && !n.hidden.is_empty());
        let maybe = part(&|n| !n.sure);
        let mut out = String::new();
        for proof in &plan.deferred {
            out.push_str(&format!(
                "\n{} keeps the winning lines in {}. The resolution of {} stays in {}'s queued landing.",
                plan.branch, self.model.path_of_edit(proof.loser), self.clash_id(proof.loser), proof.owner
            ));
        }
        for (what, start) in [
            (there, "Not in it, though it uses that, as it is not committed yet"),
            (hidden, "Not in it, though it uses that, as it is hidden"),
            (maybe, "Perhaps it needs this too, which is not in it"),
        ] {
            if !what.is_empty() {
                out.push_str(&format!("\n{start}: {what}"));
            }
        }
        out
    }

    /// Those of the edits that `--without` names, and what builds on them.
    fn unwanted(&self, own: &BTreeSet<Id>, names: &[&str]) -> Result<BTreeSet<Id>> {
        let mut out = BTreeSet::new();
        for what in names {
            let label = self.model.parse_label(what).filter(|_| !what.contains(['.', '/']));
            let named: Vec<Id> = match label {
                Some(e) => own.iter().copied().filter(|o| *o == e).collect(),
                None => {
                    let here = |e: &Id| is_in(&self.model.path_of_edit(*e), what);
                    own.iter().copied().filter(here).collect()
                }
            };
            ensure!(!named.is_empty(), "there is nothing of {what} in this landing to leave out");
            out.extend(named);
        }
        let on: Vec<Id> = out.iter().flat_map(|&e| self.model.built_on(e)).collect();
        out.extend(on.into_iter().filter(|e| own.contains(e)));
        Ok(out)
    }

    /// Edits without a known author, or recorded as the person's, that an agent says are its own.
    /// By number also those of other agents, and whether these agree is for `consent` to find out.
    fn claimed(&self, what: &str, branch: &str) -> Result<Vec<Id>> {
        let open = |by: &str| self.model.unlanded(by);
        let mut loose: BTreeSet<Id> =
            open(UNATTRIBUTED).into_iter().chain(open(&self.human)).collect();
        loose.extend(self.unclear_near(branch));
        if let Some(e) = self.model.parse_label(what).filter(|_| !what.contains(['.', '/'])) {
            ensure!(!self.model.landed.contains(&e), "not landed: {what} is committed already");
            let of = self.model.branch_of(e).unwrap_or_default();
            if loose.contains(&e) || self.is_agents(of) {
                return Ok(vec![e]);
            }
            bail!("{what} is not an unlanded edit of {}, of an agent or unattributed", self.human);
        }
        let path = what.strip_prefix("./").unwrap_or(what);
        let found: Vec<Id> =
            loose.into_iter().filter(|&e| self.model.path_of_edit(e) == path).collect();
        if found.is_empty()
            && !self.model.unlanded(branch).iter().any(|&e| self.model.path_of_edit(e) == path)
        {
            let others = self.model.branches().filter(|b| self.is_agents(b));
            let theirs = others.flat_map(|b| self.model.unlanded(b));
            let theirs = theirs.filter(|&e| self.model.path_of_edit(e) == path).collect();
            let theirs = self.files_of(BTreeSet::iter(&theirs), None).concat();
            let but = match theirs.is_empty() {
                true => String::new(),
                false => format!(". Other agents' edits go by number, `--with e12`: {theirs}"),
            };
            bail!("{path} has no unlanded edit of {} or unattributed{but}", self.human);
        }
        Ok(found)
    }

    /// The files in which somebody has edits that a commit of `set` lacks.
    fn left_out(&self, by: &str, set: &BTreeSet<Id>) -> Vec<String> {
        let edits = self.model.unlanded(by);
        let edits = edits.difference(&self.passing(&edits)).copied().collect::<BTreeSet<_>>();
        self.files_of(edits.difference(set), Some(by))
    }

    /// Edits of files that came and went: neither in the folder nor in Git. They are no work to
    /// commit, and nobody has to say whose they were.
    pub fn passing(&self, edits: &BTreeSet<Id>) -> BTreeSet<Id> {
        let there = self.model.files(&self.model.merged());
        let mut gone: Vec<(Id, String)> =
            edits.iter().map(|&e| (e, self.model.path_of_edit(e))).collect();
        gone.retain(|(_, path)| !there.contains_key(path));
        if gone.is_empty() {
            return BTreeSet::new();
        }
        // The index alone does not tell: `git mv` takes the old name out of it at once.
        let Ok(mut tracked) = self.repo.tracked() else { return BTreeSet::new() };
        let Ok(head) = self.repo.head() else { return BTreeSet::new() };
        if let Some(head) = head {
            let Ok(files) = self.repo.files(&head) else { return BTreeSet::new() };
            tracked.extend(files.into_iter().map(|f| f.path));
        }
        // One that lost a clash is not there either, but that is not settled.
        let clashes = self.model.clashes();
        let open = |path: &String| clashes.iter().any(|c| c.path == *path);
        gone.retain(|(_, path)| !tracked.contains(path) && !open(path));
        gone.into_iter().map(|g| g.0).collect()
    }

    fn files_of<'a>(&self, edits: impl Iterator<Item = &'a Id>, by: Option<&str>) -> Vec<String> {
        let mut files: BTreeMap<String, Vec<String>> = BTreeMap::new();
        for e in edits {
            files.entry(self.model.path_of_edit(*e)).or_default().push(self.model.label(*e));
        }
        let by = by.map(|b| format!(", {b}")).unwrap_or_default();
        files.into_iter().map(|(p, e)| format!("{p} ({}{by})", e.join(", "))).collect()
    }

    // ---- landing ----

    /// Files that have changed and are not in the log yet: somebody is still writing them, or a
    /// Git command has its hands on the folder.
    pub fn unread(&self) -> BTreeSet<String> {
        self.tree.busy.union(&self.later).cloned().collect()
    }

    /// Those of them that can soon be read. A program may have its log open for days.
    pub fn unread_yet(&self, unread: &BTreeSet<String>) -> Vec<String> {
        let is_new = |p: &&String| {
            let time = std::fs::metadata(self.repo.root.join(p)).and_then(|m| m.modified());
            self.later.contains(*p)
                || time.is_ok_and(|t| t.elapsed().unwrap_or_default().as_secs() < 5)
        };
        unread.iter().filter(is_new).cloned().collect()
    }

    fn reserved(&self) -> Option<&Reservation> {
        self.testing.as_ref().filter(|r| Instant::now() < r.until && r.owner.is_there())
    }

    pub fn check_worker(&self, branch: &str, env: &Value) -> Result<()> {
        let w = self.waited(branch)?;
        ensure!(w.is_run_by(caller_pid(env)?), "{branch} is no longer waiting for this landing");
        Ok(())
    }

    fn check_turn(&self, branch: &str, pid: u32) -> Result<()> {
        ensure!(
            self.reserved().is_some_and(|r| r.owner.pid == pid as i32 && r.branch == branch),
            "not landed: the reservation ended while testing"
        );
        Ok(())
    }

    pub fn land_prepare(
        &mut self,
        args: &Value,
        me: &str,
        key: Option<String>,
        by: &str,
        env: &Value,
    ) -> Result<Reply> {
        let unread = self.unread();
        if args["patient"] == true && !self.unread_yet(&unread).is_empty() {
            return Ok(Reply { text: String::new(), data: json!({ "wait": true }) });
        }
        let mut plan = self.plan_landing(args, me)?;
        let soon = self.unread_yet(&unread);
        if plan.all && !args["waited"].is_string() && !soon.is_empty() && args["unfinished"] != true
        {
            plan.stops.push(format!(
                "not landed: these files are just being written, or a Git command is running, and \
                 what is new in them would be left out:\n  {}\nTry again in a moment. Without \
                 that: add `--unfinished`.",
                some_lines(&soon)
            ));
        }
        if args["dry"] == true {
            return say(format!("{}{}", self.describe_plan(&plan, me), being_written(&unread)));
        }
        if let Some((_, stop)) = &plan.consent {
            bail!("{stop}");
        }
        if let Some(stop) = plan.stops.first() {
            bail!("{stop}");
        }
        let pid = caller_pid(env)?;
        let waited = args["waited"].as_str();
        if let Some(branch) = waited {
            self.check_worker(branch, env)?;
        } else if args["retry"] == true {
            // A retry must still own its original turn, even after a daemon restart.
            self.check_turn(&plan.branch, pid)?;
        } else if self.reserved().is_some()
            || self.next_landing().is_some()
            || self.worker().is_some()
        {
            return self.queue(args, &plan, key, by);
        }
        // A shell may have reported success for `check --shared | tail`.
        // Decide here for the actual edits, including queued and combined work.
        if args["untested"] == true
            && !args["test"].is_string()
            && self.needs_shared_retest(&plan.set)?
        {
            return Ok(Reply { text: String::new(), data: json!({"retest":true}) });
        }
        let Plan { branch, group, all, own, set, files, .. } = &plan;
        let tree = write_tree(&self.repo, self.model.head.as_deref(), files)?;
        let with: BTreeSet<&str> = if *all {
            set.iter().filter_map(|&e| self.model.branch_of(e)).collect()
        } else {
            plan.along.iter().map(|a| &a.branch[..]).collect()
        };
        // Of its subagents those that have something in it.
        let of = |e: &Id| self.model.branch_of(*e).map(String::from);
        let from: BTreeSet<String> = own.iter().filter_map(of).collect();
        let wrote = if *all { BTreeMap::new() } else { self.written_by_others(own, &plan.group) };
        let owners: BTreeMap<String, &str> =
            own.iter().filter_map(|&e| Some((e.to_string(), self.model.branch_of(e)?))).collect();
        let group: Vec<&String> =
            group.iter().filter(|b| *b != branch && from.contains(*b)).collect();
        let agent = self.agents.values().find(|a| is_lander(a, branch));
        let title = agent.map(|a| a.doing.clone()).filter(|d| !d.is_empty());
        let title = title.unwrap_or_else(|| match all {
            true => format!("Work of {}", with.iter().copied().collect::<Vec<_>>().join(", ")),
            false => branch.clone(),
        });
        let mut message =
            args["message"].as_str().map_or(title, String::from).trim_end().to_string();
        message.push_str("\n\n");
        if !all {
            message.push_str(&format!("Clusterfork-Branch: {branch}\n"));
        }
        for one in &group {
            message.push_str(&format!("Clusterfork-Branch: {one}\n"));
        }
        let trailer = if *all { "Branch" } else { "Includes" };
        let named = wrote.keys().map(|b| &b[..]).filter(|b| !with.contains(b));
        for other in with.iter().copied().chain(named) {
            message.push_str(&format!("Clusterfork-{trailer}: {other}\n"));
        }
        let commit = commit_tree(&self.repo, &tree, self.model.head.as_deref(), &message)?;
        let paths: Vec<&String> = files.iter().map(|f| &f.0).collect();
        let mut data = json!({
            "branch": branch, "commit": commit, "parent": self.model.head, "edits": set,
            "files": paths, "with": with, "along": plan.along, "wrote": wrote, "owners": owners,
            "deferred": plan.deferred,
            "left": plan.left, "hidden": plan.hidden, "asked": plan.asked,
            "group": group, "below": plan.below,
            "waited": args["waited"], "untested": args["untested"],
            "uses": self.not_there(&plan, me), "view": self.view_told(&plan.at),
        });
        let text = being_written(&unread);
        // No test: finish in this same daemon request. A tester cannot get between the two.
        if !args["test"].is_string() {
            let landed = self.land_finish(&data, by)?;
            return Ok(Reply { text, data: json!({ "done": landed.text }) });
        }
        // A queue worker has no session. Show the requester in the live check queue.
        let by = match waited {
            Some(branch) => self.waited(branch)?.by.clone(),
            None => by.to_owned(),
        };
        if waited.is_none() && args["retry"] != true {
            let pid = pid as i32;
            let owner = crate::running::stat(pid).map(|p| p.0).unwrap_or(crate::running::Process {
                pid,
                start: 0,
                session: 0,
            });
            let seconds = args["timeout"].as_u64().context("no test timeout")?;
            self.testing = Some(Reservation {
                owner,
                branch: branch.clone(),
                until: Instant::now()
                    .checked_add(Duration::from_secs(seconds))
                    .context("test timeout too long")?,
            });
        }
        // Permission to overlap shared validators also covers two exact
        // invocations of that validator. An explicit mergeTrain setting wins.
        let train = self.repo.command().args(["config", "--bool", "cfork.mergeTrain"]).output();
        let shared_only = train.as_ref().is_ok_and(|v| v.status.code() == Some(1))
            && (args["shared"] == true || args["shared_retest"] == true)
            && self
                .repo
                .text(&["config", "--local", "--bool", "cfork.sharedOverlap"])
                .is_ok_and(|v| v == "true");
        self.candidate = (shared_only
            || train.is_ok_and(|v| v.status.success() && v.stdout == b"true\n"))
        .then(|| Candidate {
            pid,
            base: self.model.head.clone(),
            commit,
            edits: set.clone(),
            shared_only,
        });
        data["tree"] = tree.into();
        data["by"] = by.into();
        data["daemon"] = std::process::id().into();
        Ok(Reply { text, data })
    }

    pub fn finish_test(&mut self, args: &Value, by: &str, env: &Value) -> Result<Reply> {
        if let Some(branch) = args["waited"].as_str() {
            self.check_worker(branch, env)?;
            ensure!(self.waited(branch)?.prediction.is_none(), "not this worker's turn to land");
        } else {
            self.check_turn(args["branch"].as_str().context("branch")?, caller_pid(env)?)?;
        }
        let reply = self.land_finish(args, by)?;
        self.testing = None;
        self.candidate = None;
        Ok(reply)
    }

    fn land_finish(&mut self, args: &Value, by: &str) -> Result<Reply> {
        let commit = args["commit"].as_str().context("commit")?;
        let branch = args["branch"].as_str().context("branch")?;
        let waited = args["waited"].as_str().map(|b| self.waited(b).cloned()).transpose()?;
        let by = waited.as_ref().map_or(by, |w| &w.by);
        let parent = args["parent"].as_str();
        let edits: BTreeSet<Id> = serde_json::from_value(args["edits"].clone())?;
        let along: Vec<Along> = serde_json::from_value(args["along"].clone())?;
        if self.repo.head()?.as_deref() != parent {
            bail!("{MOVED}; run it again");
        }
        // A test can take long, and whoever took it out of the folder meant it.
        if !self.model.away().is_disjoint(&edits) {
            bail!("{HIDDEN}; run it again");
        }
        // Somebody may have been promised it meanwhile.
        let owners: BTreeMap<String, String> =
            serde_json::from_value(args["owners"].clone()).unwrap_or_default();
        let same = |(e, of): (&String, &String)| {
            e.parse().is_ok_and(|e| self.model.branch_of(e) == Some(&of[..]))
        };
        if !owners.iter().all(same) {
            bail!("{GIVEN}; run it again");
        }
        // A queued resolution can be cancelled, replaced, hidden or handed
        // off while this commit is being tested. Recheck before moving HEAD.
        let deferred: Vec<Deferred> = serde_json::from_value(args["deferred"].clone())?;
        if !deferred.is_empty() {
            let at = At::set(self.model.landed.iter().chain(&edits).copied(), self.model.pos());
            let clashes = self.model.clashes_at(&at);
            for proof in &deferred {
                let current = clashes
                    .iter()
                    .find(|c| c.loser == proof.loser)
                    .and_then(|c| self.queued_resolution(branch, &edits, &at, c));
                ensure!(
                    current.as_ref() == Some(proof),
                    "not landed: {}'s queued resolution of {} changed during the test. Review `{CFORK} land {branch} --dry-run`.",
                    proof.owner,
                    self.clash_id(proof.loser)
                );
            }
        }
        let reason = format!("cfork land {branch}");
        let old = parent.unwrap_or("0000000000000000000000000000000000000000");
        if let Err(e) = self.repo.run(&["update-ref", "-m", &reason, "HEAD", commit, old]) {
            // Git can still win the race between the check above and update-ref.
            if self.repo.head()?.as_deref() != parent {
                bail!("{MOVED}; run it again");
            }
            return Err(e);
        }
        self.model.land(by, &edits, commit)?;
        for w in self.waiting.iter_mut().filter(|w| w.after == branch) {
            w.landed = true;
        }
        self.publish_landing(by);
        // So that `git status` does not show the commit as staged for removal.
        // An editor that asks for the status has it locked for a moment.
        let until = Instant::now() + Duration::from_secs(1);
        while let Err(e) = sync_index(&self.repo, parent, commit) {
            if !format!("{e:#}").contains("index.lock") || Instant::now() > until {
                eprintln!("updating the index: {e:#}");
                break;
            }
            std::thread::sleep(Duration::from_millis(20));
        }
        let short = &commit[..9.min(commit.len())];
        let with: BTreeSet<String> = serde_json::from_value(args["with"].clone())?;
        for a in
            self.agents.values_mut().filter(|a| with.iter().any(|w| is_lander(a, w)) && a.live())
        {
            if a.name != by {
                let files: Vec<&str> =
                    along.iter().filter(|l| is_lander(a, &l.branch)).map(|l| &l.path[..]).collect();
                let what = if branch == EVERYBODY {
                    "everybody's work so far, yours included".into()
                } else {
                    format!(
                        "{branch}, which includes edits of yours that it builds on, in {}",
                        files.join(", ")
                    )
                };
                a.push(Item::News(format!("{by} committed {what}: {short}")));
            }
        }
        let wrote: BTreeMap<String, String> =
            serde_json::from_value(args["wrote"].clone()).unwrap_or_default();
        for (name, edits) in &wrote {
            let of = |a: &&mut Agent| is_lander(a, name) && a.name != by && a.live();
            if let Some(a) = self.agents.values_mut().find(of) {
                a.push(Item::News(format!("{by} committed {edits} of yours: {short}")));
            }
        }
        // Whose work it was, if somebody else committed it.
        let group: Vec<String> = serde_json::from_value(args["group"].clone()).unwrap_or_default();
        for name in group.iter().map(|g| &g[..]).chain([branch]) {
            let of = |a: &&mut Agent| is_lander(a, name) && a.name != by && a.live();
            if let Some(a) = self.agents.values_mut().find(of) {
                a.push(Item::News(format!("{by} committed your work so far: {short}")));
            }
        }
        let files = args["files"].as_array().map_or(0, Vec::len);
        let mut out = format!("Landed {branch} as {short}: {}", plural(files, "file"));
        if !group.is_empty() {
            out.push_str(&format!(", with {}", group.join(", ")));
        }
        for (name, edits) in &wrote {
            out.push_str(&format!(", with {edits}, written by {name}"));
        }
        if !with.is_empty() {
            let name = |b: &String| {
                let of = along.iter().filter(|a| a.branch == *b);
                let files: Vec<String> =
                    of.map(|a| format!("{} +{} -{}", a.path, a.added, a.removed)).collect();
                if files.is_empty() { b.clone() } else { format!("{b} ({})", files.join(", ")) }
            };
            let with: Vec<String> = with.iter().map(name).collect();
            let what = if branch == EVERYBODY {
                "with the work of"
            } else {
                "including edits it builds on by"
            };
            out.push_str(&format!(", {what} {}", with.join(", ")));
        }
        out.push_str(args["uses"].as_str().unwrap_or_default());
        let left: Vec<String> = serde_json::from_value(args["left"].clone()).unwrap_or_default();
        if !left.is_empty() {
            out.push_str(&format!(
                "\nLeft out, as not yours:\n  {}\nIf a command of yours made one of them, \
                 `{CFORK} land {branch} --with <file>` commits it.",
                some_lines(&left)
            ));
        }
        let asked: Vec<String> = serde_json::from_value(args["asked"].clone()).unwrap_or_default();
        if !asked.is_empty() {
            out.push_str(&format!(
                "\nLeft out as asked, and still uncommitted:\n  {}",
                some_lines(&asked)
            ));
        }
        let hidden: Vec<String> =
            serde_json::from_value(args["hidden"].clone()).unwrap_or_default();
        if !hidden.is_empty() {
            out.push_str(&format!("\nLeft out, as hidden:\n  {}", some_lines(&hidden)));
        }
        let below: Vec<String> = serde_json::from_value(args["below"].clone()).unwrap_or_default();
        out.push_str(&not_below(branch, &below));
        if args["untested"] == true && self.model.store.load::<bool>("told:test")?.is_empty() {
            self.model.store.save("told:test", &true)?;
            out.push_str(
                "\nNothing was run on it. `git config cfork.test \"<command>\"` makes every \
                 landing run that first, on exactly the files to be committed.",
            );
        }
        if let Some(w) = &waited {
            let later = self.model.unlanded(&w.branch);
            let mut text = if w.queued() {
                out.clone()
            } else if w.asked.is_empty() {
                format!("{}, and then yours by itself. {out}", self.came_by(w))
            } else {
                format!("{}. {out}", self.came_by(w))
            };
            if !later.is_empty() {
                text.push_str(&format!(
                    "\nNot in it, as you left it out or made it after you asked:\n  {}\n\
                     `{CFORK} land {}` commits that too.",
                    some_lines(&self.files_of(later.iter(), None)),
                    w.branch
                ));
            }
            self.end_wait(&w.branch, &text, !later.is_empty());
        }
        // Whoever asked for what somebody else has committed now would wait for nothing.
        let done = |w: &&Waiting| {
            let landed = w.edits.iter().all(|e| self.model.landed.contains(e));
            landed && (w.queued() || !w.asked.is_empty() && w.by != by)
        };
        for w in self.waiting.iter().filter(done).cloned().collect::<Vec<_>>() {
            let text = if w.queued() {
                format!("{} no longer waits to land: {short} includes its work", w.branch)
            } else {
                self.over(&w)
            };
            self.end_wait(&w.branch, &text, false);
        }
        // Whoever landed without waiting any longer needs no second commit.
        let model = &self.model;
        self.waiting.retain(|w| w.edits.iter().any(|e| !model.landed.contains(e)));
        self.save_waiting();
        say(out)
    }

    // ---- landing after somebody else ----

    fn queue(&mut self, args: &Value, plan: &Plan, key: Option<String>, by: &str) -> Result<Reply> {
        let branch = &plan.branch;
        let target = if plan.all { "--all" } else { branch };
        ensure!(
            !self.reserved().is_some_and(|r| r.branch == *branch),
            "{branch} is already testing"
        );
        ensure!(
            !self.waiting.iter().any(|w| w.branch == *branch),
            "{branch} already waits to land. To call it off: `{CFORK} land {target} --cancel`"
        );
        let wait = Waiting::new(plan, args, key, by);
        let test = wait.test.as_ref().map(|t| format!(", if `{t}` passes")).unwrap_or_default();
        self.waiting.push(wait);
        if let Err(e) = self.model.store.save("landings", &self.waiting) {
            self.waiting.pop();
            return Err(e);
        }
        Ok(Reply {
            text: format!(
                "{branch} queued to land{test}. It takes your current edits in {}. You get a \
                 message with the result. To call it off: `{CFORK} land {target} --cancel`",
                plural(plan.files.len(), "file")
            ),
            data: json!({"queued":true}),
        })
    }

    /// A landing that waits for edits of others, if it has to, and how many files it would commit.
    pub fn plan_asking(
        &self,
        args: &Value,
        me: &str,
        key: Option<String>,
        by: &str,
    ) -> Result<(Option<Waiting>, usize)> {
        let plan = self.plan_landing(args, me)?;
        let Some((asked, _)) = &plan.consent else { return Ok((None, 0)) };
        if let Some(stop) = plan.stops.first() {
            bail!("{stop}");
        }
        let first = asked.first().and_then(|&e| self.model.branch_of(e)).unwrap_or_default();
        let wait = Waiting {
            after: first.into(),
            asked: asked.clone(),
            ..Waiting::new(&plan, args, key, by)
        };
        Ok((Some(wait), plan.files.len()))
    }

    fn waited(&self, branch: &str) -> Result<&Waiting> {
        let found = self.waiting.iter().find(|w| w.branch == branch);
        found.with_context(|| format!("{branch} does not wait to be landed any more"))
    }

    /// Puts a landing off until another branch has landed. `data.now` says that there is nothing
    /// to wait for.
    pub fn land_after(
        &mut self,
        args: &Value,
        me: &str,
        key: Option<String>,
        by: &str,
    ) -> Result<Reply> {
        let plan = self.plan_landing(args, me)?;
        if let Some((_, stop)) = &plan.consent {
            bail!("{stop}");
        }
        if let Some(stop) = plan.stops.first() {
            bail!("{stop}");
        }
        let after = self.branch_named(args["after"].as_str().unwrap_or_default(), me)?;
        if after == plan.branch {
            bail!("{after} cannot wait for itself");
        }
        let theirs = self.model.unlanded(&after);
        if !theirs.is_empty() && self.model.is_hidden(&after) {
            let again = format!("{CFORK} land {} --after {after}{}", plan.branch, options(args));
            bail!("nothing to wait for: {}", self.refuse_hidden(&after, &again, me));
        }
        if theirs.is_empty() {
            return Ok(Reply {
                text: format!("{after} has nothing uncommitted, so there is nothing to wait for."),
                data: json!({ "now": true }),
            });
        }
        // Two that wait for each other would wait for ever.
        if self.waits_behind(&after, &plan.branch) {
            bail!(
                "{after} already waits for {} to land. Land without `--after`, and it follows",
                plan.branch
            );
        }
        // What will still be missing then, as far as one can tell now.
        let mut rest = plan.lack.clone();
        rest.retain(|n, _| n.sure && self.branch_behind(&n.author).as_ref() != Some(&after));
        let rest = match some(&self.told_lack(&rest, me), 6, ", ", " ") {
            text if text.is_empty() || plan.lacking => String::new(),
            text => format!(
                " It also uses {text}. If that is not committed by then either, yours is not \
                 landed, and you are told."
            ),
        };
        let wait = Waiting { after: after.clone(), theirs, ..Waiting::new(&plan, args, key, by) };
        let test = wait.test.as_ref().map(|t| format!(", if `{t}` passes on it"));
        self.waiting.retain(|w| w.branch != plan.branch);
        self.waiting.push(wait);
        self.save_waiting();
        // Who does not know of it may take their time.
        let mut known = false;
        for a in self.agents.values_mut() {
            if is_lander(a, &after) && a.live() {
                a.push(Item::News(format!("{} lands as soon as you have landed", plan.branch)));
                known = true;
            }
        }
        // For a subagent that has finished, whoever started it commits.
        let lead = self.answers_for(&after).filter(|_| !known);
        if let Some(a) = lead.and_then(|key| self.agents.get_mut(&key))
            && a.name != by
        {
            a.push(Item::News(format!("{} lands as soon as {after} has landed", plan.branch)));
        }
        say(format!(
            "{branch} lands by itself as soon as {after} has{}: {}. You need not wait: you get a \
             message with the result, also after the end of your turn. It commits your work as it \
             is now. You can go on editing; what you change from here on is not part of it and \
             does not stop it.{rest} To call it off: `{CFORK} land {branch} --cancel`",
            test.unwrap_or_default(),
            plural(plan.files.len(), "file"),
            branch = plan.branch,
        ))
    }

    pub fn land_cancel(&mut self, args: &Value, me: &str) -> Result<Reply> {
        let branch = if args["all"] == true {
            EVERYBODY.into()
        } else {
            self.branch_named(args["branch"].as_str().unwrap_or_default(), me)?
        };
        self.waited(&branch)?;
        self.waiting.retain(|w| w.branch != branch);
        self.save_waiting();
        say(format!("{branch} no longer waits to be landed; its work stays uncommitted"))
    }

    /// What the process that lands a waiting branch has to do.
    pub fn land_waited(&self, branch: &str, env: &Value) -> Result<Reply> {
        self.check_worker(branch, env)?;
        let w = self.waited(branch)?;
        let data = json!({
            "prediction": w.prediction,
            "message": w.message, "test": w.test, "lacking": w.lacking, "all": w.all,
            "untested": w.untested, "agent": w.key.is_some(), "shared":w.shared, "by":w.by,
        });
        Ok(Reply { text: String::new(), data })
    }

    pub fn land_failed(&mut self, args: &Value) -> Result<Reply> {
        let branch = args["waited"].as_str().context("waited")?;
        let w = self.waited(branch)?;
        let what = if w.queued() {
            format!("{branch} could not land")
        } else {
            format!("{}, but {branch} could not land after it", self.came_by(w))
        };
        let text = format!(
            "{what}: {}\nIt is not tried again by itself: put it right, then `{CFORK} land {}`.",
            args["text"].as_str().unwrap_or("no reason given"),
            w.target()
        );
        self.end_wait(branch, &text, true);
        say("told")
    }

    /// Takes a landing off the list and tells whoever asked for it how it went.
    pub fn end_wait(&mut self, branch: &str, text: &str, todo: bool) {
        let Some(i) = self.waiting.iter().position(|w| w.branch == branch) else { return };
        let w = self.waiting.remove(i);
        self.save_waiting();
        self.tell_asker(&w, text, todo);
    }

    fn tell_asker(&mut self, w: &Waiting, text: &str, todo: bool) {
        self.inform(w.key.as_deref(), &w.branch, text, todo);
    }

    pub fn save_waiting(&self) {
        if let Err(e) = self.model.store.save("landings", &self.waiting) {
            eprintln!("saving the landings that wait: {e:#}");
        }
    }

    fn worker(&self) -> Option<&Waiting> {
        self.waiting.iter().find(|w| w.prediction.is_none() && w.pid.is_some_and(is_landing))
    }

    pub fn testing_branch(&self) -> Option<&str> {
        self.reserved().map(|r| r.branch.as_str()).or_else(|| {
            self.worker()
                .filter(|w| w.test.is_some() || self.active_candidate().is_some())
                .map(|w| w.branch.as_str())
        })
    }

    fn active_candidate(&self) -> Option<&Candidate> {
        let c = self.candidate.as_ref()?;
        let pid = self.reserved().map(|r| r.owner.pid as u32).or_else(|| self.worker()?.pid)?;
        (pid == c.pid && self.model.head == c.base).then_some(c)
    }

    pub fn testing_ahead(&self) -> Option<&str> {
        self.waiting.iter().find(|w| w.prediction.is_some()).map(|w| w.branch.as_str())
    }

    /// Evaluate readiness either at HEAD or after the proposed first commit.
    /// A prediction never changes what the actual queue considers landed.
    fn ready_after(&self, w: &Waiting, ahead: Option<&Candidate>) -> bool {
        let open =
            |e: &Id| !self.model.landed.contains(e) && !ahead.is_some_and(|c| c.edits.contains(e));
        if w.queued() {
            return true;
        }
        if !w.asked.is_empty() {
            return w
                .asked
                .iter()
                .all(|e| !open(e) || self.model.branch_of(*e) == Some(&w.branch[..]));
        }
        // A partial landing may still lack what the follower builds on.
        let needed = self.model.land_set_of(w.edits.clone());
        (w.landed || !w.theirs.iter().any(open))
            && !needed.iter().any(|e| open(e) && self.model.branch_of(*e) == Some(&w.after[..]))
    }

    /// The oldest ready request goes first. A dependency never holds up its prerequisite.
    fn next_after(&self, ahead: Option<&Candidate>) -> Option<usize> {
        self.waiting.iter().position(|w| {
            if w.pid.is_some() && w.prediction.is_none() {
                return false;
            }
            // Only project a blocked dependency if it has a test to run.
            // Other requests can still test provisionally in the meantime.
            if ahead.is_some()
                && !w.queued()
                && (!w.asked.is_empty() || w.test.is_none() && !w.untested)
            {
                return false;
            }
            self.ready_after(w, ahead)
        })
    }

    fn next_landing(&self) -> Option<usize> {
        self.next_after(None)
    }

    /// What a landing waited for is committed, and nothing is left for it.
    fn over(&self, w: &Waiting) -> String {
        let why = match w.asked.is_empty() {
            true => "a commit made by hand has it".into(),
            false => format!("{} is committed already", self.labels(&w.asked)),
        };
        format!("{} no longer waits to be landed: {why}", w.branch)
    }

    /// Called under the same lock as land_prepare. A worker that finishes first
    /// still waits for the real turn, including older requests that became ready.
    pub fn wait_for_turn(&mut self, branch: &str, env: &Value) -> Result<Option<Reply>> {
        self.check_worker(branch, env)?;
        let w = self.waited(branch)?;
        if w.prediction.is_none() {
            return Ok(None);
        }
        let wait = || Some(Reply { text: String::new(), data: json!({"wait":true, "turn":true}) });
        if self.reserved().is_some() || self.worker().is_some() {
            return Ok(wait());
        }
        if !self.ready_after(w, None) {
            // The predicted prerequisite didn't land. Retire only this
            // worker. The original --after request must still be able to run.
            let w = self.waiting.iter_mut().find(|w| w.branch == branch).unwrap();
            w.pid = None;
            w.prediction = None;
            self.save_waiting();
            return Ok(Some(Reply { text: String::new(), data: json!({"done":""}) }));
        }
        let Some(i) = self.next_landing().filter(|&i| self.waiting[i].branch == branch) else {
            return Ok(wait());
        };
        self.waiting[i].prediction = None;
        self.save_waiting();
        Ok(None)
    }

    /// Predict only the next ready request. A direct --after dependency
    /// may be satisfied by the front commit. Never predict a handover.
    pub fn start_ahead(&mut self) -> Option<(String, Child)> {
        let c = self.active_candidate()?;
        if self.testing_ahead().is_some() || crate::check_queue::budget(&self.repo).ok()? == Some(1)
        {
            return None;
        }
        let i = self.next_after(Some(c))?;
        let w = &self.waiting[i];
        if w.all || !w.asked.is_empty() || w.pid.is_some() {
            return None;
        }
        let mut args = json!({"waited": w.branch, "lacking": w.lacking});
        if !w.queued() {
            args["after"] = w.after.clone().into();
        }
        let next = self.plan_landing(&args, &w.branch).ok()?;
        if !next.stops.is_empty() || next.consent.is_some() || next.set.is_subset(&c.edits) {
            return None;
        }
        let retest = if w.test.is_none() {
            let remaining = next.set.difference(&c.edits).copied().collect();
            if !w.untested || !self.needs_shared_retest(&remaining).ok()? {
                return None;
            }
            Some(crate::check_queue::command(&self.repo)?)
        } else {
            None
        };
        if c.shared_only && !w.shared && retest.is_none() {
            return None;
        }
        let edits = self.model.landed.iter().chain(&c.edits).chain(&next.set).copied();
        let at = At::set(edits, self.model.pos());
        if !self.model.clashes_at(&at).is_empty() {
            return None;
        }
        let files = land_files(&self.model, &self.repo, &self.model.landed_at(), &at).ok()?;
        let tree = write_tree(&self.repo, c.base.as_deref(), &files).ok()?;
        let prediction = Prediction { parent: c.commit.clone(), tree, retest };
        self.spawn_landing(i, Some(prediction))
    }

    /// Starts the next waiting landing whose time has come, in a process of its own: a test can
    /// take long, and it outlives a daemon that is replaced. One at a time, as each moves HEAD.
    /// Returns the process to look after.
    pub fn start_landing(&mut self) -> Option<(String, Child)> {
        if self.reserved().is_some() || self.worker().is_some() {
            return None;
        }
        // A dead worker may have run a test with side effects. Even after a restart,
        // report it once instead of starting it a second time.
        if let Some(w) = self.waiting.iter().find(|w| w.pid.is_some_and(|pid| !is_landing(pid))) {
            let args = json!({"waited": w.branch, "text": "its process ended without a result"});
            let _ = self.land_failed(&args);
        }
        // Committed by hand, with whatever else was in the folder.
        let model = &self.model;
        let done = |w: &&Waiting| w.edits.iter().all(|e| model.landed.contains(e));
        if let Some(w) = self.waiting.iter().find(done).cloned() {
            let branch = w.branch.clone();
            let text = self.over(&w);
            self.end_wait(&branch, &text, false);
        }
        let ready = self.next_landing();
        let Some(i) = ready else {
            self.warn_of_the_hidden();
            self.warn_of_the_gone();
            self.warn_of_the_unasked();
            return None;
        };
        if self.waiting[i].pid.is_some() {
            // Already testing ahead. It will ask for its turn itself.
            return None;
        }
        self.spawn_landing(i, None)
    }

    fn spawn_landing(
        &mut self,
        i: usize,
        prediction: Option<Prediction>,
    ) -> Option<(String, Child)> {
        let w = &mut self.waiting[i];
        let mut command = Command::new(&crate::daemon::program().0);
        command.arg("-C").arg(&self.repo.root).args(["land", "--waited", &w.branch]);
        if let Some(path) = &w.path {
            command.env("PATH", path);
        }
        let null = Stdio::null;
        let branch = w.branch.clone();
        match command.stdin(null()).stdout(null()).stderr(null()).spawn() {
            Ok(child) => {
                w.prediction = prediction;
                w.pid = Some(child.id());
                self.save_waiting();
                Some((branch, child))
            }
            Err(_) if prediction.is_some() => None,
            Err(e) => {
                let _ = self.land_failed(&json!({ "waited": branch, "text": e.to_string() }));
                None
            }
        }
    }

    /// Whoever waits for work that was taken out of the folder hears it, each time that happens.
    fn warn_of_the_hidden(&mut self) {
        let is = |w: &Waiting| {
            !w.queued() && (self.model.is_hidden(&w.after) || self.model.is_hidden(&w.branch))
        };
        let changed: Vec<Waiting> =
            self.waiting.iter().filter(|w| w.hidden != is(w)).cloned().collect();
        for w in &changed {
            if let Some(of) = self.waiting.iter_mut().find(|x| x.branch == w.branch) {
                of.hidden = !w.hidden;
            }
        }
        if !changed.is_empty() {
            self.save_waiting();
        }
        for w in changed.iter().filter(|w| !w.hidden) {
            let hidden = if self.model.is_hidden(&w.after) { &w.after } else { &w.branch };
            let target = BTreeSet::from([Target::Branch(hidden.clone())]);
            let text = format!(
                "{0} waits to land after {1}, but {hidden} is no longer in the folder{2}, and only \
                 what is there can land. Once it is back, {0} goes on waiting. {3}\nNot to wait any \
                 longer: `{CFORK} land {0} --cancel`.",
                w.branch,
                w.after,
                hidden_by(&self.hides(), &target, &w.by),
                self.way_back(&target, &w.by)
            );
            self.tell_asker(w, &text, true);
        }
    }

    /// An agent whose session is over will not land any more. Said once; it may come back.
    fn warn_of_the_gone(&mut self) {
        let gone = |w: &&Waiting| {
            !w.warned && !w.queued() && w.asked.is_empty() && self.is_gone(&w.after, &w.by)
        };
        let told: Vec<Waiting> = self.waiting.iter().filter(gone).cloned().collect();
        if told.is_empty() {
            return;
        }
        for w in self.waiting.iter_mut().filter(|w| told.iter().any(|t| t.branch == w.branch)) {
            w.warned = true;
        }
        self.save_waiting();
        for w in told {
            let set = self.model.land_set_of(w.edits.clone());
            let at = At::set(self.model.landed.iter().chain(&set).copied(), self.model.pos());
            let whole =
                || !self.lack_of(&self.project(&at), &set, &at, &w.branch).1.keys().any(|n| n.sure);
            let now = if w.lacking || whole() {
                format!("`{CFORK} land {}` commits yours now, with what it builds on.", w.branch)
            } else {
                format!(
                    "Yours uses work of others, so if theirs is whole: `{CFORK} land {}`, and \
                     yours follows by itself.",
                    w.after
                )
            };
            let text = format!(
                "{} ended without landing, and {} still waits for it. {now}",
                w.after, w.branch
            );
            self.tell_asker(&w, &text, true);
        }
    }

    /// The landings an earlier daemon left. After a change of the rules the log is another one,
    /// and its edits have other numbers.
    pub fn load_waiting(&mut self, stale: bool) -> Result<()> {
        self.waiting = self.model.store.load::<Vec<Waiting>>("landings")?.pop().unwrap_or_default();
        if stale {
            for w in std::mem::take(&mut self.waiting) {
                let text = format!(
                    "{} no longer waits to land: Clusterfork was replaced and started a new log. \
                     Check what is there and ask again.",
                    w.branch
                );
                self.tell_asker(&w, &text, true);
            }
            self.save_waiting();
        }
        Ok(())
    }

    // ---- starting to depend on somebody ----

    /// Tells an agent, once per branch and file, that its work can no longer be committed without
    /// somebody else's.
    pub fn note_dependence(&mut self, key: &str, path: &str, edits: &[Id]) {
        let Some(branch) = self.agents.get(key).map(|a| a.branch.clone()) else { return };
        let on = edits.iter().flat_map(|&e| self.model.builds_on(e));
        let on: BTreeSet<String> = on
            .filter(|e| !self.model.landed.contains(e))
            .filter_map(|e| self.model.branch_of(e).map(String::from))
            // Of unclear origin, it may be the agent's own.
            .filter(|b| *b != branch && b != UNATTRIBUTED)
            // In a group that is nothing special, and the landing says it.
            .filter(|b| lead_of(b) != lead_of(&branch))
            .collect();
        let Some(agent) = self.agents.get_mut(key) else { return };
        let new: Vec<String> =
            on.into_iter().filter(|b| agent.leans.insert((b.clone(), path.into()))).collect();
        for other in new {
            let note = if self.waits_behind(&other, &branch) {
                format!(
                    "{other} is already waiting for {branch} to land. Your edit to {path} includes the lines it builds on from {other}. Land without `--after`."
                )
            } else {
                format!(
                    "your edit to {path} builds on uncommitted lines of {other}. If you land first, \
                     they come along; `{CFORK} land {branch} --after {other}` waits for theirs"
                )
            };
            self.agents.get_mut(key).expect("known agent").push(Item::News(note));
        }
        self.touch(key);
    }

    // ---- copies to run something in ----

    /// What a check runs on, and who asks, so that two do not use one copy at once.
    pub fn copy_named(&self, args: &Value, me: &str, by: &str) -> Result<Reply> {
        let view = format!("check-{}", self.name_to_check(args, me)?.replace('/', "-"));
        Ok(Reply { text: String::new(), data: json!({ "view": view, "by": by }) })
    }

    /// The copy that whoever asks has taken for this.
    pub fn copy_given(&self, args: &Value) -> Result<PathBuf> {
        let dir = PathBuf::from(args["dir"].as_str().context("no directory")?);
        ensure!(builds::is_kept(&self.repo, &dir), "{} is not a copy of ours", dir.display());
        Ok(dir)
    }

    fn name_to_check(&self, args: &Value, me: &str) -> Result<String> {
        let and = if args["group"] == true { "+subagents" } else { "" };
        Ok(if let Some(b) = args["without"].as_str() {
            format!("without-{}{and}", self.branch_named(b, me)?)
        } else if let Some(b) = args["branch"].as_str() {
            format!("{}{and}", self.branch_named(b, me)?)
        } else {
            "merged".into()
        })
    }

    fn view_to_check(&self, args: &Value, me: &str) -> Result<(At, Needs)> {
        Ok(if let Some(b) = args["without"].as_str() {
            let group = self.group_named(b, me, args)?;
            let all = (1..=self.model.pos()).filter(|&e| {
                self.model.edit(e).is_some_and(|(x, _)| {
                    !group.contains(&x.by.branch) && !self.model.is_hidden(&x.by.branch)
                        || self.model.landed.contains(&e)
                })
            });
            (At::set(all.collect::<Vec<_>>(), self.model.pos()), Needs::default())
        } else if let Some(b) = args["branch"].as_str() {
            let branch = self.branch_named(b, me)?;
            let group = self.group_named(b, me, args)?;
            let mut own: BTreeSet<Id> = group.iter().flat_map(|b| self.model.unlanded(b)).collect();
            // What may be its own belongs there too, or its work has holes.
            own.extend(self.unclear_near(&branch));
            // What was taken out of the folder no commit of it would have either.
            if !self.model.is_hidden(&branch) {
                let away = self.model.away();
                own.retain(|e| !away.contains(e));
            }
            for what in args["with"].as_array().into_iter().flatten().filter_map(Value::as_str) {
                own.extend(self.work_named(what, me)?);
            }
            let needs = self.needs(self.model.land_set_of(own), &branch);
            let all = self.model.landed.union(&needs.all).copied();
            (At::set(all, self.model.pos()), needs)
        } else {
            (self.model.merged(), Needs::default())
        })
    }

    /// Uncommitted work that a check is to have as well, by its file, its folder or its branch.
    fn work_named(&self, what: &str, me: &str) -> Result<BTreeSet<Id>> {
        let shown = self.model.branches().filter(|b| !self.model.is_hidden(b));
        let open = shown.flat_map(|b| self.model.unlanded(b));
        let there = open.filter(|&e| is_in(&self.model.path_of_edit(e), what));
        let there: BTreeSet<Id> = there.collect();
        if !there.is_empty() {
            return Ok(there);
        }
        let branch = self.branch_named(what, me);
        let work = branch.map(|b| self.model.unlanded(&b)).unwrap_or_default();
        ensure!(!work.is_empty(), "no uncommitted work in {what}, and nobody of that name has any");
        Ok(work)
    }

    /// Whether landing this file says to commit it by hand, for a branch or for everybody.
    pub fn only_by_hand(&self, path: &str, branch: &str) -> bool {
        let landed = self.model.landed_at();
        let own: Vec<Id> = self.model.unlanded(branch).into_iter().collect();
        let own = At::set(self.model.landed.iter().chain(&own).copied(), self.model.pos());
        [self.model.merged(), own]
            .iter()
            .any(|at| clashes_with_head(&self.model, &self.repo, &landed, at, path))
    }

    /// The uncommitted edits that a view has.
    fn open_in(&self, at: &At) -> BTreeSet<Id> {
        let open = |e: &Id| !self.model.landed.contains(e);
        if let View::Set(all) = &at.view {
            return all.iter().copied().filter(open).collect();
        }
        let away = self.model.away();
        let all = self.model.branches().flat_map(|b| self.model.unlanded(b));
        all.filter(|e| !away.contains(e)).collect()
    }

    /// A live shared run answers for the requesting branch's own files.
    /// Other branches' work, including imports, can move independently.
    fn caller_files(&self, me: &str, merged: &At, tested: &Value) -> Option<Value> {
        let own = self.model.unlanded(me);
        if own.is_empty() || self.model.is_hidden(me) || !own.is_disjoint(&self.model.away()) {
            return None;
        }
        let paths = self.model.touched_paths(&own)?;
        if self.model.clashes_at(merged).iter().any(|c| {
            paths.contains(&c.path)
                || own.contains(&c.loser)
                || c.winners.iter().chain(&c.dependents).any(|e| own.contains(e))
        }) {
            return None;
        }
        let mut scope = json!({"paths": paths, "last":own.last()});
        if tested["log"] == self.model.label(1)
            && let Some(pos) = tested["pos"].as_u64()
        {
            scope["independent"] = json!(self.model.independent_changes(&own, pos));
        }
        Some(scope)
    }

    /// Compare whole files, including both sides of renames. Only offer
    /// historical feedback when all unlanded work in --mine is visible.
    fn snapshot_scope(&self, me: &str, merged: &At) -> Option<Value> {
        let own = self.model.unlanded(me);
        if own.is_empty() || self.model.is_hidden(me) || !self.model.clashes_at(merged).is_empty() {
            return None;
        }
        let (mine, _) = self.view_to_check(&json!({"branch":"me"}), me).ok()?;
        let edits = self.open_in(&mine);
        if !own.is_subset(&edits)
            || !edits.is_subset(&self.open_in(merged))
            || !self.model.clashes_at(&mine).is_empty()
        {
            return None;
        }
        let mut paths = self.model.differing(&self.model.landed_at(), &mine);
        paths.extend(edits.iter().map(|&e| self.model.path_of_edit(e)));
        paths.sort();
        paths.dedup();
        Some(json!({"paths":paths,"last":edits.last()?}))
    }

    /// A real directory with one view, to run something in.
    pub fn check_prepare(&mut self, args: &Value, me: &str) -> Result<Reply> {
        #[cfg(feature = "relay")]
        if args["patient"] == true
            && args["shared_worker"] == true
            && let Some(by) = self.publishing_run()?
        {
            return Ok(Reply { text: String::new(), data: json!({"wait":true,"publishing":by}) });
        }
        let unread = self.unread();
        if args["patient"] == true && !self.unread_yet(&unread).is_empty() {
            return Ok(Reply { text: String::new(), data: json!({ "wait": true }) });
        }
        let (at, needs) = self.view_to_check(args, me)?;
        let files = land_files(&self.model, &self.repo, &self.model.landed_at(), &at)?;
        let tree = write_tree(&self.repo, self.model.head.as_deref(), &files)?;
        if args["inspect"] != true {
            export(&self.repo, &tree, &self.copy_given(args)?)?;
        }
        let mut data = self.view_told(&at);
        data["tree"] = tree.into();
        data["head"] = json!(self.model.head);
        data["incomplete"] = (!unread.is_empty() || !self.stuck.is_empty()).into();
        let scope = if args["caller_files"] == true {
            self.caller_files(me, &at, &args["tested"])
        } else if args["snapshot"] == true {
            self.snapshot_scope(me, &at)
        } else {
            None
        };
        if let Some(scope) = scope {
            data["scope"] = scope;
        }
        if args["affected"] == true {
            data["changes"] = json!(files.iter().map(|(path, _)| path).collect::<Vec<_>>());
        }
        data["view"] = self.name_to_check(args, me)?.into();
        let mut text = being_written(&unread);
        let with: Vec<&str> =
            args["with"].as_array().into_iter().flatten().filter_map(Value::as_str).collect();
        if !with.is_empty() {
            text.push_str(&format!("\n  with what you asked for: {}", with.join(", ")));
        }
        let mut lack = needs.lack;
        self.needs_hidden(&self.open_in(&at), &at, &mut lack);
        if !needs.with.is_empty() {
            text.push_str(&format!("\n  with what it uses: {}", told(&needs.with)));
        }
        lack.retain(|need, _| need.sure && !need.hidden.is_empty());
        if !lack.is_empty() {
            let hidden = some(&self.told_lack(&lack, me), 6, ", ", " ");
            text.push_str(&format!("\n  without what it uses and is hidden: {hidden}"));
        }
        if !needs.lacks.is_empty() {
            let theirs = told(&needs.lacks);
            text.push_str(&format!(
                "\n  without what it uses and others are still working on: {theirs}"
            ));
        }
        Ok(Reply { text, data })
    }
}

/// What a view lacks because nobody could read it yet.
pub fn being_written(unread: &BTreeSet<String>) -> String {
    if unread.is_empty() {
        return String::new();
    }
    let all: Vec<&str> = unread.iter().take(6).map(String::as_str).collect();
    let more = match unread.len() - all.len() {
        0 => String::new(),
        n => format!(" and {n} more"),
    };
    format!(
        "\n  without what is new in files that are just being written, or that a Git command has: \
         {}{more}",
        all.join(", ")
    )
}

pub const PREPARE_WAIT: Duration = Duration::from_secs(3);

/// Asks for a view of what is there now. Who has just written a file wants it to be in there, so
/// this waits for it a little.
pub fn prepare(repo: &Repo, name: &str, args: &Value) -> Result<Response> {
    let until = Instant::now() + PREPARE_WAIT;
    let mut mentioned_run = false;
    let mut args = args.clone();
    loop {
        args["patient"] = (Instant::now() < until).into();
        let reply = crate::client::ask(repo, name, args.clone())?;
        if !mentioned_run && let Some(by) = reply.data["publishing"].as_str() {
            eprintln!(
                "cfork: giving {by} up to {}s to finish `{CFORK} run` before shared validation",
                PREPARE_WAIT.as_secs()
            );
            mentioned_run = true;
        }
        if reply.data["wait"] != true {
            return Ok(reply);
        }
        let delay = if reply.data["turn"] == true { 150 } else { 50 };
        std::thread::sleep(Duration::from_millis(delay));
    }
}

/// Whether a path is this file or in this folder.
fn is_in(path: &str, what: &str) -> bool {
    let what = what.strip_prefix("./").unwrap_or(what).trim_end_matches('/');
    path.strip_prefix(what).is_some_and(|rest| rest.is_empty() || rest.starts_with('/'))
}

/// Whether this is who commits a branch.
fn is_lander(a: &Agent, branch: &str) -> bool {
    if a.sub.is_none() { a.branch == branch } else { a.name == branch }
}

/// What a commit of an agent's own work says of its subagents'.
fn not_below(branch: &str, below: &[String]) -> String {
    if below.is_empty() {
        return String::new();
    }
    format!(
        "\nStill uncommitted, as subagents have branches of their own: {}. `{CFORK} land {branch} \
         --with-subagents` takes them along",
        below.join(", ")
    )
}

/// Somebody else committed between the preparation of a landing and its end.
pub const MOVED: &str = "HEAD moved in the meantime";

/// Somebody took a part of it out of the folder between the two.
pub const HIDDEN: &str = "something in it was hidden in the meantime";

/// The same with an edit that went to another agent.
pub const GIVEN: &str = "something in it was given to another agent in the meantime";

fn some_lines(all: &[String]) -> String {
    let more = match all.len().saturating_sub(12) {
        0 => String::new(),
        n => format!("\n  and {n} more"),
    };
    format!("{}{more}", all[..all.len().min(12)].join("\n  "))
}

/// Whether this is still the process that lands something, and not another one with its number.
fn is_landing(pid: u32) -> bool {
    match std::fs::read(format!("/proc/{pid}/cmdline")) {
        Ok(line) => String::from_utf8_lossy(&line).contains("--waited"),
        Err(_) if Path::new("/proc/self").exists() => false,
        Err(_) => rustix::process::Pid::from_raw(pid as i32)
            .is_some_and(|p| rustix::process::test_kill_process(p).is_ok()),
    }
}

// ---- in the command's own process ----

/// Takes a copy for one command. Whoever wants the same view waits and is told for whom.
pub fn hold(
    repo: &Repo,
    copy: &Value,
    command: &str,
    watch: crate::output::Watch<'_>,
) -> Result<Kept> {
    let short: String = command.lines().next().unwrap_or_default().chars().take(80).collect();
    let who = format!("{}, who runs `{short}`", copy["by"].as_str().unwrap_or_default());
    Kept::take_while(
        repo,
        builds::RUN,
        copy["view"].as_str().context("no view")?,
        &who,
        true,
        watch,
    )
}

/// The whole turn is bounded, including retries.
pub fn timeout(repo: &Repo) -> Result<Duration> {
    let Ok(value) = repo.text(&["config", "cfork.landTimeout"]) else {
        return Ok(Duration::from_secs(30 * 60));
    };
    let seconds = value
        .parse::<u64>()
        .ok()
        .filter(|&n| n > 0)
        .context("cfork.landTimeout must be a positive number of seconds")?;
    let time = Duration::from_secs(seconds);
    ensure!(Instant::now().checked_add(time).is_some(), "cfork.landTimeout is too large");
    Ok(time)
}

/// The last lines a test wrote, for a message.
pub fn end_of(log: &Path) -> String {
    let text = std::fs::read(log).unwrap_or_default();
    let text = String::from_utf8_lossy(&text);
    let lines: Vec<&str> = text.lines().filter(|l| !l.trim().is_empty()).collect();
    let last = lines[lines.len().saturating_sub(15)..].iter();
    let last: String =
        last.map(|l| format!("\n  {}", l.chars().take(200).collect::<String>())).collect();
    if last.is_empty() { last } else { format!(". Its last lines, from {}:{last}", log.display()) }
}
