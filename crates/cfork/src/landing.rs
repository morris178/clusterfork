//! From branches to commits: what a landing contains, the copies to test it in, and landings that
//! wait for somebody else's.

use crate::agents::{Agent, Item};
use crate::builds::{self, Kept};
use crate::commands::{Reply, say};
use crate::core::{Core, UNATTRIBUTED};
use crate::git_out::{FileNow, commit_tree, export, land_files, sync_index, write_tree};
use crate::notes::ranges;
use crate::repo::Repo;
use crate::store::Entry;
use crate::util::{self, plural};
use anyhow::{Context, Result, bail, ensure};
use cfork_core::{At, Id, Target};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use std::collections::{BTreeMap, BTreeSet};
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};

const EVERYBODY: &str = "everybody";

/// A landing that starts by itself when another branch has landed.
#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct Waiting {
    pub branch: String,
    pub after: String,
    /// Who asked: an agent's key, or `None` for the person.
    key: Option<String>,
    by: String,
    /// The branch's own edits when it was asked for. Later ones are not part of it, so going on
    /// with the work does no harm.
    edits: BTreeSet<Id>,
    /// What the other branch had not landed then.
    theirs: BTreeSet<Id>,
    message: Option<String>,
    test: Option<String>,
    /// Where the asker finds its programs. The daemon may have been started from elsewhere.
    path: Option<String>,
    /// The other branch was committed since.
    #[serde(default)]
    landed: bool,
    /// Told that the other one is gone without having landed.
    #[serde(default)]
    warned: bool,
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

struct Plan {
    branch: String,
    all: bool,
    /// The branch's edits, and what was claimed with `--with`.
    own: BTreeSet<Id>,
    /// Those and what they build on.
    set: BTreeSet<Id>,
    files: Vec<FileNow>,
    along: Vec<Along>,
    left: Vec<String>,
    /// Edits of its own that are hidden.
    hidden: Vec<String>,
    /// Left out with `--without`.
    asked: Vec<String>,
    /// Why it cannot land as it is.
    stops: Vec<String>,
}

impl Waiting {
    pub fn is_run_by(&self, pid: u32) -> bool {
        self.pid == Some(pid)
    }
}

impl Core {
    // ---- whose work ----
    //
    // A main agent and its subagents share a branch. Each of them can be named like a branch, and
    // then it is about their own edits only.

    /// A branch, or a subagent. To a subagent `me` is itself, not all who share its branch.
    pub fn part_named(&self, text: &str, me: &str, author: &str) -> Result<String> {
        if matches!(text, "" | "me" | "mine") {
            return Ok(if self.is_subagent(author) { author } else { me }.into());
        }
        if self.is_subagent(text) {
            return Ok(text.into());
        }
        // "helper-2" among those who share the caller's branch, or the only one of that name.
        let ends = |a: &&Agent| a.sub.is_some() && a.name.ends_with(&format!("/{text}"));
        let found: Vec<&Agent> = self.agents.values().filter(ends).collect();
        let near: Vec<&&Agent> = found.iter().filter(|a| a.branch == me).collect();
        match (&near[..], &found[..]) {
            ([one], _) => Ok(one.name.clone()),
            ([], [one]) => Ok(one.name.clone()),
            _ => self.branch_named(text, me),
        }
    }

    fn is_subagent(&self, name: &str) -> bool {
        self.agents.values().any(|a| a.sub.is_some() && a.name == name)
            || name.rsplit_once('/').is_some_and(|(branch, _)| {
                let by = |e: Id| self.model.edit(e).is_some_and(|(e, _)| e.by.author == name);
                self.model.branches().any(|b| b == branch)
                    && !self.model.branches().any(|b| b == name)
                    && self.model.edits_of(branch).any(by)
            })
    }

    /// The branch that a part's edits are on.
    fn branch_of<'a>(&'a self, part: &'a str) -> &'a str {
        let agent = self.agents.values().find(|a| a.sub.is_some() && a.name == part);
        match agent {
            Some(a) => &a.branch,
            None if self.is_subagent(part) => part.rsplit_once('/').map_or(part, |p| p.0),
            None => part,
        }
    }

    /// Its edits that no commit contains yet.
    pub fn unlanded_of(&self, part: &str) -> BTreeSet<Id> {
        let mut edits = self.model.unlanded(self.branch_of(part));
        if self.is_subagent(part) {
            edits.retain(|&e| self.model.edit(e).is_some_and(|(e, _)| e.by.author == part));
        }
        edits
    }

    /// What the files look like with a part's work and nothing else that is uncommitted.
    pub fn part_at(&self, part: &str) -> At {
        if !self.is_subagent(part) {
            return self.model.branch_at(part);
        }
        let set = self.model.land_set_of(self.unlanded_of(part));
        At::set(self.model.landed.iter().copied().chain(set), self.model.pos())
    }

    /// Whose edit it is, seen from a part: the subagent if it is on the same branch.
    fn owner(&self, edit: &cfork_core::Edit, part: &str) -> String {
        let near = self.is_subagent(part) && edit.by.branch == self.branch_of(part);
        if near { &edit.by.author } else { &edit.by.branch }.clone()
    }

    /// Edits on the branch of a part by one of those who share it, and nobody knows whom.
    fn unclear_near(&self, part: &str) -> BTreeSet<Id> {
        let mut edits = self.model.unlanded(self.branch_of(part));
        edits.retain(|&e| {
            let edit = self.model.edit(e);
            edit.is_some_and(|(e, meta)| {
                e.by.author == UNATTRIBUTED && meta.may.iter().any(|m| m == part)
            })
        });
        edits
    }

    // ---- what a landing contains ----

    fn plan_landing(&self, args: &Value, me: &str, author: &str) -> Result<Plan> {
        let waited = args["waited"].as_str().map(|b| self.waited(b)).transpose()?;
        let all = args["all"] == true;
        let (branch, own): (String, BTreeSet<Id>) = if all {
            let shown = self.model.branches().filter(|b| !self.model.is_hidden(b));
            let edits = shown.flat_map(|b| self.model.unlanded(b)).collect();
            (EVERYBODY.into(), edits)
        } else if let Some(w) = waited {
            let open = |e: &Id| !self.model.landed.contains(e);
            (w.branch.clone(), w.edits.iter().copied().filter(open).collect())
        } else {
            let branch =
                self.part_named(args["branch"].as_str().unwrap_or_default(), me, author)?;
            let mut own = self.unlanded_of(&branch);
            for what in args["with"].as_array().into_iter().flatten().filter_map(Value::as_str) {
                own.extend(self.claimed(what, &branch)?);
            }
            (branch, own)
        };
        let on = self.branch_of(&branch);
        if self.model.is_hidden(on) {
            bail!("{on} is hidden; `cfork unhide {on}` first");
        }
        // What somebody took out of the folder is not to turn up in a commit.
        let gone = self.hidden_edits();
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
            bail!("{branch} has nothing{but} that is not committed yet");
        }
        // A commit that silently lacks some of the agent's files looks finished and is not.
        let (mut left, mut stops) = (Vec::new(), Vec::new());
        let busy = if all && args["unfinished"] != true { self.at_work(&set, me) } else { vec![] };
        if !busy.is_empty() {
            stops.push(format!(
                "not landed: some are in the middle of a turn, and their files may be half done:\n  \
                 {}\nOnly your work: `cfork land {me}`. All of it as it is, if they agree: add \
                 `--unfinished`.",
                some_lines(&busy)
            ));
        }
        if !all && branch != self.human && branch != UNATTRIBUTED {
            left = self.left_out(&self.human, &set);
            let mut unclear = self.left_out(UNATTRIBUTED, &set);
            if self.is_subagent(&branch) {
                let near = self.unclear_near(&branch);
                unclear.extend(self.files_of(near.difference(&set), Some(UNATTRIBUTED)));
            }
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
        // Also without what came later, which a landing that waited does not have.
        for c in self.model.clashes().into_iter().chain(self.model.clashes_at(&at)) {
            if std::iter::once(&c.loser).chain(&c.dependents).any(|e| set.contains(e)) {
                blocking.insert(self.describe_clash(&c, true));
            }
        }
        if !blocking.is_empty() {
            let blocking: Vec<String> = blocking.into_iter().collect();
            stops.push(format!("{branch} has unsettled clashes:\n{}", blocking.join("\n")));
        }
        let files = land_files(&self.model, &self.repo, &self.model.landed_at(), &at)?;
        let along = if all { vec![] } else { self.along(&branch, &own, &set, &at) };
        Ok(Plan { branch, all, own, set, files, along, left, hidden, asked, stops })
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
            let names = match &e.by.branch[..] {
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

    /// Uncommitted edits that the folder does not show: hidden ones and what builds on them.
    fn hidden_edits(&self) -> BTreeSet<Id> {
        let mut out = BTreeSet::new();
        for target in self.hidden_targets() {
            match target {
                Target::Edit(e) => out.extend([e]),
                Target::Branch(b) => out.extend(self.model.unlanded(&b)),
            }
        }
        out.retain(|e| !self.model.landed.contains(e));
        let on: Vec<Id> = out.iter().flat_map(|&e| self.model.built_on(e)).collect();
        out.extend(on);
        out
    }

    /// Which lines of others a landing takes with it, per branch and file.
    fn along(&self, branch: &str, own: &BTreeSet<Id>, set: &BTreeSet<Id>, at: &At) -> Vec<Along> {
        let names: BTreeMap<_, _> =
            self.model.files(at).into_iter().map(|(path, file)| (file, path)).collect();
        let mut groups: BTreeMap<(String, String), BTreeSet<Id>> = BTreeMap::new();
        for &e in set.difference(own) {
            if let Some((edit, _)) =
                self.model.edit(e).filter(|(e, _)| self.owner(e, branch) != branch)
            {
                let path = names.get(&edit.file).cloned();
                let path = path.unwrap_or_else(|| self.model.path_of_edit(e));
                groups.entry((self.owner(edit, branch), path)).or_default().insert(e);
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
                let who =
                    self.model.edit(e).map_or(other.clone(), |e| self.owner(e.0, &plan.branch));
                behind.entry(self.model.path_of_edit(e)).or_default().insert(who);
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
            let first = &plan.along[0].branch;
            out.push_str(&format!(
                "\nTo let them commit those first: `cfork land {} --after {first}`. To commit the \
                 rest now: `--without {}`",
                plan.branch, plan.along[0].path
            ));
        }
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
        for stop in &plan.stops {
            out.push_str(&format!("\nAs it is, it would not land. {stop}"));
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
    fn claimed(&self, what: &str, branch: &str) -> Result<Vec<Id>> {
        let open = |by: &str| self.model.unlanded(by);
        let mut loose: BTreeSet<Id> =
            open(UNATTRIBUTED).into_iter().chain(open(&self.human)).collect();
        loose.extend(self.unclear_near(branch));
        if let Some(e) = self.model.parse_label(what).filter(|_| !what.contains(['.', '/'])) {
            if loose.contains(&e) {
                return Ok(vec![e]);
            }
            bail!("{what} is not an unlanded edit of {} or unattributed", self.human);
        }
        let path = what.strip_prefix("./").unwrap_or(what);
        let found: Vec<Id> =
            loose.into_iter().filter(|&e| self.model.path_of_edit(e) == path).collect();
        if found.is_empty()
            && !self.unlanded_of(branch).iter().any(|&e| self.model.path_of_edit(e) == path)
        {
            bail!("{path} has no unlanded edit of {} or unattributed", self.human);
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

    pub fn land_prepare(&mut self, args: &Value, me: &str, author: &str) -> Result<Reply> {
        let plan = self.plan_landing(args, me, author)?;
        if args["dry"] == true {
            let mine = plan.branch == author;
            return say(self.describe_plan(&plan, if mine { author } else { me }));
        }
        if let Some(stop) = plan.stops.first() {
            bail!("{stop}");
        }
        let Plan { branch, all, set, files, .. } = &plan;
        let tree = write_tree(&self.repo, self.model.head.as_deref(), files)?;
        let with: BTreeSet<&str> = if *all {
            set.iter().filter_map(|&e| Some(&self.model.edit(e)?.0.by.branch[..])).collect()
        } else {
            plan.along.iter().map(|a| &a.branch[..]).collect()
        };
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
        let trailer = if *all { "Branch" } else { "Includes" };
        for other in &with {
            message.push_str(&format!("Clusterfork-{trailer}: {other}\n"));
        }
        let commit = commit_tree(&self.repo, &tree, self.model.head.as_deref(), &message)?;
        if args["dir"].is_string() {
            export(&self.repo, &tree, &self.copy_given(args)?)?;
        }
        let paths: Vec<&String> = files.iter().map(|f| &f.0).collect();
        Ok(Reply {
            text: String::new(),
            data: json!({
                "branch": branch, "commit": commit, "parent": self.model.head, "edits": set,
                "files": paths, "with": with, "along": plan.along, "left": plan.left, "hidden": plan.hidden, "asked": plan.asked,
                "waited": args["waited"], "untested": args["untested"],
            }),
        })
    }

    pub fn land_finish(&mut self, args: &Value, by: &str) -> Result<Reply> {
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
        let reason = format!("cfork land {branch}");
        let old = parent.unwrap_or("0000000000000000000000000000000000000000");
        self.repo.run(&["update-ref", "-m", &reason, "HEAD", commit, old])?;
        self.model.land(by, &edits, commit)?;
        for w in self.waiting.iter_mut().filter(|w| w.after == branch) {
            w.landed = true;
        }
        self.publish_landing(by);
        // So that `git status` does not show the commit as staged for removal.
        if let Err(e) = sync_index(&self.repo, parent, commit) {
            eprintln!("updating the index: {e:#}");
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
        let files = args["files"].as_array().map_or(0, Vec::len);
        let mut out = format!("Landed {branch} as {short}: {}", plural(files, "file"));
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
        let left: Vec<String> = serde_json::from_value(args["left"].clone()).unwrap_or_default();
        if !left.is_empty() {
            out.push_str(&format!(
                "\nLeft out, as not yours:\n  {}\nIf a command of yours made one of them, \
                 `cfork land {branch} --with <file>` commits it.",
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
        if args["untested"] == true && self.model.store.load::<bool>("told:test")?.is_empty() {
            self.model.store.save("told:test", &true)?;
            out.push_str(
                "\nNothing was run on it. `git config cfork.test \"<command>\"` makes every \
                 landing run that first, on exactly the files to be committed.",
            );
        }
        if let Some(w) = waited {
            let later = self.unlanded_of(&w.branch);
            let mut text = format!("{} has landed, and then yours by itself. {out}", w.after);
            if !later.is_empty() {
                text.push_str(&format!(
                    "\nNot in it, as you left it out or made it after you asked:\n  {}\n`cfork land {}` commits \
                     that too.",
                    some_lines(&self.files_of(later.iter(), None)),
                    w.branch
                ));
            }
            self.end_wait(&w.branch, &text, !later.is_empty());
        }
        // Whoever landed without waiting any longer needs no second commit.
        let model = &self.model;
        self.waiting.retain(|w| w.edits.iter().any(|e| !model.landed.contains(e)));
        self.save_waiting();
        say(out)
    }

    // ---- landing after somebody else ----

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
        let plan = self.plan_landing(args, me, by)?;
        if let Some(stop) = plan.stops.first() {
            bail!("{stop}");
        }
        let after = self.part_named(args["after"].as_str().unwrap_or_default(), me, by)?;
        if after == plan.branch {
            bail!("{after} cannot wait for itself");
        }
        let theirs = self.unlanded_of(&after);
        if theirs.is_empty() {
            return Ok(Reply {
                text: format!("{after} has nothing uncommitted, so there is nothing to wait for."),
                data: json!({ "now": true }),
            });
        }
        // Two that wait for each other would wait for ever.
        let mut next = Some(after.as_str());
        while let Some(at) = next {
            next = self.waiting.iter().find(|w| w.branch == at).map(|w| &w.after[..]);
            if next == Some(&plan.branch) {
                bail!(
                    "{at} already waits for {} to land. Land without `--after`, and it follows",
                    plan.branch
                );
            }
        }
        // A subagent may be gone by then.
        let key = key.and_then(|k| Some(self.agents.get(&k)?.session.clone()));
        let text = |name: &str| args[name].as_str().map(String::from);
        let wait = Waiting {
            branch: plan.branch.clone(),
            after: after.clone(),
            key,
            by: by.into(),
            edits: plan.own.clone(),
            theirs,
            message: text("message"),
            test: text("test"),
            path: text("path"),
            landed: false,
            warned: false,
            pid: None,
        };
        let test = wait.test.as_ref().map(|t| format!(", if `{t}` passes on it"));
        self.waiting.retain(|w| w.branch != plan.branch);
        self.waiting.push(wait);
        self.save_waiting();
        // Who does not know of it may take their time.
        for a in self.agents.values_mut() {
            if is_lander(a, &after) && a.live() {
                a.push(Item::News(format!("{} lands as soon as you have landed", plan.branch)));
            }
        }
        say(format!(
            "{branch} lands by itself as soon as {after} has{}: {}. You need not wait: you get a \
             message with the result, also after the end of your turn. It commits your work as it \
             is now. You can go on editing; what you change from here on is not part of it and \
             does not stop it. To call it off: `cfork land {branch} --cancel`",
            test.unwrap_or_default(),
            plural(plan.files.len(), "file"),
            branch = plan.branch,
        ))
    }

    pub fn land_cancel(&mut self, args: &Value, me: &str, author: &str) -> Result<Reply> {
        let branch = self.part_named(args["branch"].as_str().unwrap_or_default(), me, author)?;
        self.waited(&branch)?;
        self.waiting.retain(|w| w.branch != branch);
        self.save_waiting();
        say(format!("{branch} no longer waits to be landed; its work stays uncommitted"))
    }

    /// What the process that lands a waiting branch has to do.
    pub fn land_waited(&mut self, branch: &str) -> Result<Reply> {
        let w = self.waited(branch)?;
        let data = json!({ "message": w.message, "test": w.test });
        Ok(Reply { text: String::new(), data })
    }

    pub fn land_failed(&mut self, args: &Value) -> Result<Reply> {
        let branch = args["waited"].as_str().context("waited")?;
        let after = self.waited(branch)?.after.clone();
        let text = format!(
            "{after} has landed, but {branch} could not land after it: {}\nIt is not tried again \
             by itself: put it right, then `cfork land {branch}`.",
            args["text"].as_str().unwrap_or("no reason given")
        );
        self.end_wait(branch, &text, true);
        say("told")
    }

    /// Takes a landing off the list and tells whoever asked for it how it went.
    fn end_wait(&mut self, branch: &str, text: &str, todo: bool) {
        let Some(i) = self.waiting.iter().position(|w| w.branch == branch) else { return };
        let w = self.waiting.remove(i);
        self.save_waiting();
        self.tell_asker(&w, text, todo);
    }

    fn tell_asker(&mut self, w: &Waiting, text: &str, todo: bool) {
        if let Some(key) = &w.key
            && self.agents.contains_key(key)
        {
            if self.wake(key, &format!("[clusterfork] {text}")) {
                return;
            }
            let agent = self.agents.get_mut(key).expect("just checked");
            agent.push(if todo { Item::Todo(text.into()) } else { Item::News(text.into()) });
            let here = agent.live();
            self.touch(key);
            if here {
                return;
            }
        }
        // Nobody else is there to read it.
        let to = self.human.clone();
        let entry = Entry::Tell { from: w.branch.clone(), to, text: text.into() };
        if let Err(e) = self.model.store.note(self.model.pos(), &entry) {
            eprintln!("noting how {} landed: {e:#}", w.branch);
        }
    }

    fn save_waiting(&self) {
        if let Err(e) = self.model.store.save("landings", &self.waiting) {
            eprintln!("saving the landings that wait: {e:#}");
        }
    }

    /// Starts the next waiting landing whose time has come, in a process of its own: a test can
    /// take long, and it outlives a daemon that is replaced. One at a time, as each moves HEAD.
    /// Returns the process to look after.
    pub fn start_landing(&mut self) -> Option<(String, Child)> {
        if self.waiting.iter().any(|w| w.pid.is_some_and(is_landing)) {
            return None;
        }
        // Committed by hand, with whatever else was in the folder.
        let model = &self.model;
        let done = |w: &&Waiting| w.edits.iter().all(|e| model.landed.contains(e));
        if let Some(branch) = self.waiting.iter().find(done).map(|w| w.branch.clone()) {
            let text =
                format!("{branch} no longer waits to be landed: a commit made by hand has it");
            self.end_wait(&branch, &text, false);
        }
        let open = |e: &Id| !self.model.landed.contains(e);
        let ready = self.waiting.iter().position(|w| {
            // Landed in part only, it may still lack what this one builds on.
            let needed = self.model.land_set_of(w.edits.clone());
            (w.landed || !w.theirs.iter().any(open))
                && !needed.iter().any(|&e| {
                    let edit = self.model.edit(e);
                    edit.is_some_and(|(e, _)| self.owner(e, &w.after) == w.after)
                })
        });
        let Some(i) = ready else {
            self.warn_of_the_gone();
            return None;
        };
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
                w.pid = Some(child.id());
                self.save_waiting();
                Some((branch, child))
            }
            Err(e) => {
                let _ = self.land_failed(&json!({ "waited": branch, "text": e.to_string() }));
                None
            }
        }
    }

    /// An agent whose session is over will not land any more. Said once; it may come back.
    fn warn_of_the_gone(&mut self) {
        let gone = |w: &&mut Waiting| {
            let mut of = self.agents.values().filter(|a| is_lander(a, &w.after));
            !w.warned && w.after != self.human && of.all(|a| !a.live())
        };
        let told: Vec<Waiting> = self
            .waiting
            .iter_mut()
            .filter(gone)
            .map(|w| {
                w.warned = true;
                w.clone()
            })
            .collect();
        if told.is_empty() {
            return;
        }
        self.save_waiting();
        for w in told {
            let text = format!(
                "{} ended without landing, and {} still waits for it. `cfork land {}` commits \
                 yours now, with what it builds on.",
                w.after, w.branch, w.branch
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
                    "{0} no longer waits for {1}: Clusterfork was replaced and started a new log. \
                     Run `cfork land {0} --after {1}` again.",
                    w.branch, w.after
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
        let Some(agent) = self.agents.get(key) else { return };
        // The main agent is the one who lands.
        let (key, branch) = (agent.session.clone(), agent.branch.clone());
        let on = edits.iter().flat_map(|&e| self.model.builds_on(e));
        let on: BTreeSet<String> = on
            .filter(|e| !self.model.landed.contains(e))
            .filter_map(|e| Some(self.model.edit(e)?.0.by.branch.clone()))
            // Of unclear origin, it may be the agent's own.
            .filter(|b| *b != branch && b != UNATTRIBUTED)
            .collect();
        let Some(agent) = self.agents.get_mut(&key) else { return };
        let new: Vec<String> =
            on.into_iter().filter(|b| agent.leans.insert((b.clone(), path.into()))).collect();
        for other in new {
            agent.push(Item::News(format!(
                "your edit to {path} builds on uncommitted lines of {other}. If you land first, \
                 they come along; `cfork land {branch} --after {other}` waits for theirs"
            )));
        }
        self.touch(&key);
    }

    // ---- copies to run something in ----

    /// What a check or a landing runs on, and who asks, so that two do not use one copy at once.
    pub fn copy_named(&self, args: &Value, me: &str, by: &str) -> Result<Reply> {
        let view = if args["land"] == true {
            let name = match args["waited"].as_str() {
                Some(branch) => branch.into(),
                None if args["all"] == true => EVERYBODY.into(),
                None => self.part_named(args["branch"].as_str().unwrap_or_default(), me, by)?,
            };
            format!("land-{}", name.replace('/', "-"))
        } else {
            format!("check-{}", self.view_to_check(args, me, by)?.0.replace('/', "-"))
        };
        Ok(Reply { text: String::new(), data: json!({ "view": view, "by": by }) })
    }

    /// The copy that whoever asks has taken for this.
    fn copy_given(&self, args: &Value) -> Result<PathBuf> {
        let dir = PathBuf::from(args["dir"].as_str().context("no directory")?);
        ensure!(builds::is_kept(&self.repo, &dir), "{} is not a copy of ours", dir.display());
        Ok(dir)
    }

    fn view_to_check(&self, args: &Value, me: &str, by: &str) -> Result<(String, At)> {
        Ok(if let Some(b) = args["without"].as_str() {
            let branch = self.part_named(b, me, by)?;
            let one = self.is_subagent(&branch);
            let all = (1..=self.model.pos()).filter(|&e| {
                self.model.edit(e).is_some_and(|(x, _)| {
                    let whose = if one { &x.by.author } else { &x.by.branch };
                    *whose != branch && !self.model.is_hidden(&x.by.branch)
                        || self.model.landed.contains(&e)
                })
            });
            (format!("without-{branch}"), At::set(all.collect::<Vec<_>>(), self.model.pos()))
        } else if let Some(b) = args["branch"].as_str() {
            let part = self.part_named(b, me, by)?;
            let at = if self.is_subagent(&part) {
                // What may be its own belongs there too, or its work has holes.
                let mut own = self.unlanded_of(&part);
                own.extend(self.unclear_near(&part));
                let set = self.model.land_set_of(own);
                At::set(self.model.landed.iter().copied().chain(set), self.model.pos())
            } else {
                self.part_at(&part)
            };
            (part, at)
        } else {
            ("merged".into(), self.model.merged())
        })
    }

    /// A real directory with one view, to run something in.
    pub fn check_prepare(&mut self, args: &Value, me: &str, by: &str) -> Result<Reply> {
        let (name, at) = self.view_to_check(args, me, by)?;
        let files = land_files(&self.model, &self.repo, &self.model.landed_at(), &at)?;
        let tree = write_tree(&self.repo, self.model.head.as_deref(), &files)?;
        export(&self.repo, &tree, &self.copy_given(args)?)?;
        Ok(Reply { text: String::new(), data: json!({ "view": name }) })
    }
}

/// Whether a path is this file or in this folder.
fn is_in(path: &str, what: &str) -> bool {
    let what = what.strip_prefix("./").unwrap_or(what).trim_end_matches('/');
    path.strip_prefix(what).is_some_and(|rest| rest.is_empty() || rest.starts_with('/'))
}

/// Whether this is who commits a branch, or the subagent of that name.
fn is_lander(a: &Agent, part: &str) -> bool {
    if a.sub.is_none() { a.branch == part } else { a.name == part }
}

/// Somebody else committed between the preparation of a landing and its end.
pub const MOVED: &str = "HEAD moved in the meantime";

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
pub fn hold(repo: &Repo, copy: &Value, command: &str) -> Result<Kept> {
    let short: String = command.lines().next().unwrap_or_default().chars().take(80).collect();
    let who = format!("{}, who runs `{short}`", copy["by"].as_str().unwrap_or_default());
    Kept::take(repo, builds::RUN, copy["view"].as_str().context("no view")?, &who, true)
}

/// Runs something in a copy and says whether it went well.
pub fn run_in(dir: &Path, command: &mut Command) -> Result<std::process::ExitStatus> {
    builds::environment(command, dir);
    Ok(command.current_dir(dir).status()?)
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
