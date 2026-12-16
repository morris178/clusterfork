//! What agents are told, and in which words. Short, only what concerns them, never their own work.

use crate::agents::{Agent, Copy, Issue, Item};
use crate::core::{Core, UNATTRIBUTED};
use crate::kinds;
use crate::measure::Measure;
use crate::model::{is_below, lead_of};
use crate::names::defines;
use crate::store::Meta;
use crate::util::{self, ago, show};
use cfork_core::{Clash, Edit, FileId, Id, Kind};
use std::collections::{BTreeMap, BTreeSet};
use std::ops::Range;

/// Changed lines shown per file, and lines per delivery.
const FILE_LINES: usize = 16;
const TOTAL_LINES: usize = 48;
/// The same for a file whose edit a tool refused, to spare reading it again.
const WHOLE_LINES: usize = 120;
/// A file that somebody else created first is shown whole up to this length.
const CREATED_LINES: usize = 80;
/// Somebody's edits older than this do not mean they are still at it.
const RECENT: i64 = 10 * 60 * 1000;

/// What goes into one delivery, by whether the agent has to do something.
#[derive(Default)]
struct Parts {
    first: Option<String>,
    todo: Vec<String>,
    /// From other agents and the person. What to do about them is for the reader to judge.
    messages: Vec<String>,
    news: Vec<String>,
}

impl Parts {
    fn lines(&self) -> usize {
        let all = self.first.iter().chain(&self.todo).chain(&self.messages).chain(&self.news);
        all.map(|p| p.lines().count()).sum()
    }

    fn text(&self) -> Option<String> {
        let group = |head: &str, parts: &[String]| {
            let gap = if parts.len() == 1 { " " } else { "\n" };
            (!parts.is_empty()).then(|| format!("[clusterfork]{head}{gap}{}", parts.join("\n")))
        };
        let groups = [
            group("", self.first.as_slice()),
            group(" To do:", &self.todo),
            group("", &self.messages),
            group(" No action needed:", &self.news),
        ];
        let groups: Vec<String> = groups.into_iter().flatten().collect();
        (!groups.is_empty()).then(|| groups.join("\n"))
    }
}

impl Core {
    pub fn who(&self, author: &str) -> String {
        match author {
            UNATTRIBUTED => "a shell command of unclear origin".into(),
            "git" => "Git (new commit)".into(),
            a if a == self.human => format!("{a} (human)"),
            a => a.into(),
        }
    }

    /// Everything an agent has not been told yet, as one text.
    pub fn deliver(&mut self, key: &str) -> Option<String> {
        self.deliver_after(key, None, &BTreeSet::new())
    }

    /// The same below a first line. `whole` are files whose changes are shown in full, because
    /// that line says so.
    pub fn deliver_after(
        &mut self,
        key: &str,
        first: Option<String>,
        whole: &BTreeSet<String>,
    ) -> Option<String> {
        let agent = self.agents.get_mut(key)?;
        let inbox = std::mem::take(&mut agent.inbox);
        let watch = std::mem::take(&mut agent.watch);
        if inbox.is_empty() && watch.is_empty() && first.is_none() {
            return None;
        }
        self.touch(key);
        let mut parts = Parts { first, ..Parts::default() };
        let mut present: BTreeMap<String, Vec<String>> = BTreeMap::new();
        let open = self.model.clashes();
        let mut clashes: Vec<&Clash> = Vec::new();
        let mut left: Vec<String> = Vec::new();
        for item in &inbox {
            match item {
                Item::News(text) => parts.news.push(text.clone()),
                Item::Todo(text) => parts.todo.push(text.clone()),
                Item::Left(branch) => left.push(branch.clone()),
                Item::Issue(id) => {
                    if let Some(issue) = self.issues.get_mut(id) {
                        issue.read.insert(key.into());
                        parts.todo.push(issue.told());
                    }
                }
                Item::Tell { from, text, to } => {
                    let to = to.as_ref().map(|t| format!(" for {t}")).unwrap_or_default();
                    parts.messages.push(format!("message from {}{to}: {text}", self.who(from)));
                }
                Item::Clash { loser, lost } => {
                    if let Some(c) = open.iter().find(|c| c.loser == *loser) {
                        let to = if *lost { &mut parts.todo } else { &mut parts.news };
                        let text = self.describe_clash(c, *lost);
                        // A subagent that has finished cannot settle it any more.
                        let by = self.model.edit(c.loser).map(|(e, _)| &e.by.author);
                        let of = by.filter(|by| *lost && is_below(by, &self.agents[key].name));
                        to.push(match of {
                            Some(by) => format!("in place of {by}, which has finished: {text}"),
                            None => text,
                        });
                        clashes.push(c);
                        self.agents.get_mut(key)?.shown.insert(c.loser);
                    }
                }
                Item::Presence { branch, path } => {
                    present.entry(branch.clone()).or_default().push(path.clone());
                }
            }
        }
        let mut shown: BTreeSet<String> = clashes.iter().map(|c| c.path.clone()).collect();
        // What was asked for or promised first; the rest can wait for the next step.
        let (first, rest): (Vec<_>, Vec<_>) = watch.into_iter().partition(|p| whole.contains(p));
        // Files that get one line for all of them: what happened and by whom, then the paths.
        let mut brief: BTreeMap<(&str, String), Vec<String>> = BTreeMap::new();
        for path in first.into_iter().chain(rest) {
            if let Some(new) = self.created(key, &path) {
                if let Some((by, names)) = new {
                    let has = format!("{path} (has {names})");
                    brief.entry(("new file", by)).or_default().push(has);
                    shown.insert(path.clone());
                }
                self.forget_unread(key, &path);
                continue;
            }
            if let Some(by) = self.generated_again(key, &path, &mut parts) {
                if let Some(by) = by {
                    brief.entry(("generated again", by)).or_default().push(path.clone());
                    shown.insert(path);
                }
                continue;
            }
            if let Some(by) = self.formatted(key, &path) {
                if let Some(by) = by {
                    brief.entry(("only reformatted", by)).or_default().push(path);
                }
                continue;
            }
            if parts.lines() > TOTAL_LINES && !whole.contains(&path) {
                self.agents.get_mut(key)?.watch.insert(path);
                continue;
            }
            let here: Vec<&Clash> = clashes.iter().filter(|c| c.path == path).copied().collect();
            let created =
                |c: &&Clash| self.model.edit(c.loser).is_some_and(|e| e.0.kind == Kind::Create);
            if here.iter().any(created) {
                // All of it is shown with the clash, or it has to be read.
                self.mind_is_current(key, &path);
                continue;
            }
            let room = if whole.contains(&path) { WHOLE_LINES } else { FILE_LINES };
            if self.describe_changes(key, &path, &here, room, &mut parts).is_some() {
                shown.insert(path.clone());
            }
            self.forget_unread(key, &path);
        }
        parts.news.extend(self.describe_left(left));
        for ((what, by), paths) in brief {
            parts.news.push(format!("{what} by {by}: {}", some(&paths)));
        }
        for (branch, paths) in present {
            let paths = paths.into_iter().filter(|p| !shown.contains(p)).collect();
            parts.news.extend(self.describe_presence(key, &branch, paths));
        }
        let text = parts.text()?;
        let name = self.agents.get(key)?.name.clone();
        self.measure(Measure::new("note", &name).size(text.len()).detail(&text));
        Some(text)
    }

    /// Subagents that have finished without having committed all they did. Said once: whether and
    /// when to commit is for whoever started them, or for the person.
    fn describe_left(&self, branches: Vec<String>) -> Option<String> {
        let mut files: Vec<String> = Vec::new();
        let mut of: Vec<String> = Vec::new();
        for branch in branches {
            let edits = self.model.unlanded(&branch);
            let paths: BTreeSet<String> = edits
                .difference(&self.passing(&edits))
                .map(|&e| self.model.path_of_edit(e))
                .collect();
            if !paths.is_empty() {
                files.extend(paths);
                of.push(branch);
            }
        }
        let first = of.first()?;
        let one = if of.len() == 1 {
            format!("`cfork land {first}`")
        } else {
            "`cfork land <name>`".into()
        };
        let mut out = format!(
            "{} finished with uncommitted edits in {}. To commit them when it is time: {one}, or \
             `cfork land --with-subagents` for yours and theirs in one commit",
            of.join(" and "),
            some(&files)
        );
        // Otherwise the command would be refused, and nobody has said why.
        for branch in &of {
            if let Some(uses) = self.lacks_now(branch) {
                out.push_str(&format!(
                    ". By itself {branch} lands only once this is committed, as it uses that: {uses}"
                ));
            }
        }
        Some(out)
    }

    // ---- problems that come and go ----

    /// Tells those who can fix a problem of it, once. `key` names the cause; the same cause with
    /// another text is told again. `to` are names of agents.
    pub fn raise(&mut self, key: &str, to: &BTreeSet<String>, text: &str) {
        let old = self.issues.get(key);
        // A line further down, or another time taken, is the same problem.
        let words = |t: &str| t.replace(|c: char| c.is_ascii_digit(), "");
        let same = old.is_some_and(|i| words(&i.text) == words(text));
        let known = old.filter(|_| same).map(|i| i.to.clone()).unwrap_or_default();
        for name in to.difference(&known) {
            let Some(agent) = self.answers_for(name) else { continue };
            self.agents.get_mut(&agent).expect("found").push(Item::Issue(key.into()));
            self.touch(&agent);
        }
        let issue = self.issues.entry(key.into()).or_insert_with(|| Issue {
            text: String::new(),
            to: BTreeSet::new(),
            read: BTreeSet::new(),
            since: util::now_ms(),
            server: None,
        });
        issue.text = text.into();
        if !same {
            issue.to.clear();
            issue.read.clear();
            issue.since = util::now_ms();
        }
        issue.to.extend(to.iter().cloned());
    }

    /// The problem is gone: takes the note back, and says so to those who have read it, unless
    /// `why` is empty.
    pub fn settle_issue(&mut self, key: &str, why: &str) {
        let Some(issue) = self.issues.remove(key) else { return };
        let item = Item::Issue(key.into());
        let waiting = self.agents.values_mut().filter(|a| a.inbox.contains(&item));
        let mut touched: Vec<String> = Vec::new();
        for agent in waiting {
            agent.inbox.retain(|i| *i != item);
            touched.push(agent.key.clone());
        }
        for agent in issue.read.iter().filter(|_| !why.is_empty()) {
            if let Some(agent) = self.agents.get_mut(agent).filter(|a| a.live()) {
                agent.push(Item::News(why.into()));
                touched.push(agent.key.clone());
            }
        }
        touched.iter().for_each(|k| self.touch(k));
    }

    /// Nobody will say that a problem is over if the server that found it has ended.
    pub fn forget_issues(&mut self) {
        let alive = |pid: i32| {
            let pid = rustix::process::Pid::from_raw(pid);
            pid.is_some_and(|p| rustix::process::test_kill_process(p).is_ok())
        };
        let gone = self.issues.iter().filter(|(_, i)| i.server.is_some_and(|p| !alive(p)));
        let gone = gone.map(|(k, i)| (k.clone(), i.text.lines().next().unwrap_or("").to_string()));
        for (key, text) in gone.collect::<Vec<_>>() {
            self.settle_issue(&key, &format!("the server that found this has ended: {text}"));
        }
    }

    /// Who hears what is for an agent: itself, or if it is a subagent that has finished, the
    /// agent that started it.
    pub fn reach(&self, key: &str) -> String {
        match self.agents.get(key) {
            Some(a) if a.sub.is_some() && a.ended && self.agents.contains_key(&a.session) => {
                a.session.clone()
            }
            _ => key.into(),
        }
    }

    /// The agent of this name, or if it is gone whoever goes on with its branch.
    pub fn answers_for(&self, name: &str) -> Option<String> {
        let found = self.agents.values().find(|a| a.name == name && !a.ended);
        let branch = lead_of(name);
        let found = found.or_else(|| {
            let of = |a: &&Agent| a.branch == branch && a.sub.is_none() && a.live();
            self.agents.values().filter(of).max_by_key(|a| a.last)
        });
        found.map(|a| a.key.clone())
    }

    fn mind_is_current(&mut self, key: &str, path: &str) {
        let at = self.model.merged();
        let text = self.model.content(&at, path).and_then(|t| String::from_utf8(t).ok());
        if let Some(text) = text
            && let Some(know) = self.agents.get_mut(key).and_then(|a| a.knows.get_mut(path))
        {
            know.update(Copy { at, text });
            self.mark_known(key, path);
        }
    }

    /// Who else changed a file since this version of it, by name. `None` in place of a name if it
    /// was the agent itself or may have been.
    fn others_since(&self, key: &str, path: &str, since: Id) -> BTreeSet<Option<String>> {
        let now = self.model.merged();
        let Some(me) = self.agents.get(key) else { return BTreeSet::new() };
        let file = self.model.files(&now).get(path).copied();
        let edits = (since + 1..=now.pos).filter_map(|p| self.model.edit(p));
        let edits = edits.filter(|(e, _)| Some(e.file) == file);
        edits
            .map(|(e, meta)| (whose(me, e, meta) == Whose::Others).then(|| self.who(&e.by.author)))
            .collect()
    }

    /// The same as text for a note, or `None` if nobody else did.
    fn by_others(&self, key: &str, path: &str) -> Option<String> {
        let since = self.agents.get(key)?.knows.get(path)?.mind.at.pos;
        let names: Vec<String> =
            self.others_since(key, path, since).into_iter().flatten().collect();
        (!names.is_empty()).then(|| names.join(" and "))
    }

    /// For a file made since the agent last heard of it: by whom, and which names in it its own
    /// edits use already. It can read it if that is of interest; what a new file begins with
    /// rarely is. `None` if it is not new, nothing inside if there is nothing to say.
    fn created(&self, key: &str, path: &str) -> Option<Option<(String, String)>> {
        let me = self.agents.get(key)?;
        let know = me.knows.get(path).filter(|k| k.unread && k.mind.text.is_empty())?;
        if self.model.files(&know.mind.at).contains_key(path) {
            return None;
        }
        let text = self.model.content(&self.model.merged(), path);
        let text = text.unwrap_or_default();
        let names = util::lines(&text).into_iter().filter_map(|l| defines(path, l));
        let names: BTreeSet<String> = names.filter(|n| self.uses(&me.branch, n)).collect();
        let by = self.by_others(key, path).filter(|_| !names.is_empty());
        Some(by.map(|by| (by, quoted(&names))))
    }

    /// Having been told of a change in a file is not having read it.
    fn forget_unread(&mut self, key: &str, path: &str) {
        if let Some(agent) = self.agents.get_mut(key)
            && agent.knows.get(path).is_some_and(|k| k.unread)
        {
            agent.knows.remove(path);
            self.mark_known(key, path);
        }
    }

    /// `None` if there is more to a change than format. Otherwise who did it, unless that was the
    /// agent itself. Afterwards it counts as seen; an edit based on the old format still goes
    /// through.
    fn formatted(&mut self, key: &str, path: &str) -> Option<Option<String>> {
        let know = self.agents.get(key)?.knows.get(path)?;
        let text = String::from_utf8(self.model.content(&self.model.merged(), path)?).ok()?;
        if !kinds::only_formatted(&know.mind.text, &text) {
            return None;
        }
        let by = self.by_others(key, path);
        self.mind_is_current(key, path);
        Some(by)
    }

    /// Nobody reads what changed in a generated file, so that gets one line. `None` if it is not
    /// one, or is gone.
    fn generated_again(
        &mut self,
        key: &str,
        path: &str,
        parts: &mut Parts,
    ) -> Option<Option<String>> {
        let know = self.agents.get(key)?.knows.get(path)?;
        let text = self.model.content(&self.model.merged(), path)?;
        if !self.is_generated(path, &text) {
            return None;
        }
        if know.mind.text.as_bytes() == text {
            return Some(None);
        }
        let mut by = self.by_others(key, path);
        let (a, b) = (util::lines(know.mind.text.as_bytes()), util::lines(&text));
        let names = self.redefined(key, path, &util::hunks(&a, &b), &a, &b);
        if let Some(by) = by.take_if(|_| !names.is_empty()) {
            parts.todo.push(format!(
                "check your use of {}: changed in {path}, which {by} generated again",
                quoted(&names)
            ));
        }
        self.mind_is_current(key, path);
        Some(by)
    }

    fn has_written(&self, agent: &Agent, file: FileId) -> bool {
        let mut edits = self.model.edits_of(&agent.branch).filter_map(|e| self.model.edit(e));
        edits.any(|(e, m)| e.file == file && whose(agent, e, m) == Whose::Own)
    }

    /// Names the agent's own edits use whose definitions are different now or gone.
    fn redefined(
        &self,
        key: &str,
        path: &str,
        hunks: &[util::Hunk],
        old: &[&[u8]],
        new: &[&[u8]],
    ) -> BTreeSet<String> {
        let Some(me) = self.agents.get(key) else { return BTreeSet::new() };
        let gone = hunks.iter().flat_map(|h| &old[h.old.clone()]);
        let gone = gone.filter(|l| !new.iter().any(|n| n.trim_ascii() == l.trim_ascii()));
        let names = gone.filter_map(|l| defines(path, l));
        names.filter(|n| self.uses(&me.branch, n)).collect()
    }

    /// Adds what is new in a file since the agent last saw it. Afterwards it counts as seen,
    /// unless nothing was said.
    fn describe_changes(
        &mut self,
        key: &str,
        path: &str,
        clashes: &[&Clash],
        room: usize,
        parts: &mut Parts,
    ) -> Option<()> {
        let agent = self.agents.get(key)?;
        let know = agent.knows.get(path)?;
        let now = self.model.merged();
        let since = know.mind.at.clone();
        let Some(bytes) = self.model.content(&now, path) else {
            self.agents.get_mut(key)?.knows.remove(path);
            self.mark_known(key, path);
            let file = self.model.files(&since).get(path).copied()?;
            let to = self.model.path_of(file);
            let (last, meta) = (1..=now.pos)
                .rev()
                .find_map(|p| self.model.edit(p).filter(|(e, _)| e.file == file))?;
            if whose(self.agents.get(key)?, last, meta) != Whose::Others {
                return None;
            }
            let by = self.who(&last.by.author);
            parts.news.push(match to {
                Some(to) => format!("{path} was moved to {to} by {by}"),
                None => format!("{path} was deleted by {by}"),
            });
            return Some(());
        };
        let new = String::from_utf8(bytes).ok()?;
        let old = know.mind.text.clone();
        if old == new {
            return None;
        }
        let (a, b) = (util::lines(old.as_bytes()), util::lines(new.as_bytes()));
        let hunks = util::hunks(&a, &b);
        let redefined = self.redefined(key, path, &hunks, &a, &b);
        let file = self.model.files(&now).get(path).copied();
        let own = |e: &Edit, m: &Meta| whose(agent, e, m) == Whose::Own;
        // Others who changed the file since, for lines that are gone.
        let others: BTreeSet<String> =
            self.others_since(key, path, since.pos).into_iter().flatten().collect();
        // Somebody who has only read a file has no lines in it that others could be close to.
        let wrote = file.is_some_and(|f| self.has_written(agent, f));
        if !wrote && room < WHOLE_LINES {
            let text = self.describe_read(key, path, &hunks, &a, &b, &others)?;
            if redefined.is_empty() {
                parts.news.push(text);
            } else {
                parts.todo.push(text);
            }
            return Some(());
        }
        let blame = self.model.blame(&now, path);
        let author = |line: usize| {
            let why = blame.get(line)?;
            let mut edits = std::iter::once(&why.edit).chain(&why.also);
            edits.find_map(|&e| self.model.edit(e))
        };
        struct Shown {
            text: Vec<String>,
            near: bool,
            place: String,
        }
        let regions: Vec<Range<usize>> =
            clashes.iter().filter_map(|c| Some(self.clash_region(c)?.0)).collect();
        let mut all = Vec::new();
        let mut unclear = false;
        for h in &hunks {
            if regions.iter().any(|r| h.new.start < r.end && r.start < h.new.end || h.new == *r) {
                continue; // Shown with the clash.
            }
            let by: Vec<(&Edit, &Meta)> = h.new.clone().filter_map(author).collect();
            let theirs: BTreeSet<String> = by
                .iter()
                .filter(|(e, m)| whose(agent, e, m) == Whose::Others)
                .map(|(e, _)| self.who(&e.by.author))
                .collect();
            if theirs.is_empty() && (!by.is_empty() || others.is_empty()) {
                unclear |= by.iter().any(|(e, m)| whose(agent, e, m) == Whose::Unclear);
                continue;
            }
            let time = by.iter().map(|(_, m)| m.time).max();
            let names = if theirs.is_empty() { &others } else { &theirs };
            let names = names.iter().cloned().collect::<Vec<_>>().join(" and ");
            let mine = h.new.start.saturating_sub(3)..(h.new.end + 3).min(b.len());
            let near = mine.clone().any(|l| author(l).is_some_and(|(e, m)| own(e, m)))
                || a[h.old.clone()]
                    .iter()
                    .chain(&b[h.new.clone()])
                    .any(|l| defines(path, l).is_some());
            let place = match (h.new.len(), h.new.start + 1) {
                (0, at) => format!("after line {}", at - 1),
                (1, at) => format!("line {at}"),
                (_, at) => format!("lines {at}-{}", h.new.end),
            };
            let when = time.map(|t| format!(", {}", ago(t))).unwrap_or_default();
            let mut text = vec![format!("{place}, by {names}{when}:")];
            text.extend(a[h.old.clone()].iter().map(|l| format!("-{}", show(l))));
            text.extend(b[h.new.clone()].iter().map(|l| format!("+{}", show(l))));
            let place = format!("{place} (by {names})");
            all.push(Shown { text, near, place });
        }
        self.agents.get_mut(key)?.knows.get_mut(path)?.update(Copy { at: now, text: new });
        self.mark_known(key, path);
        if unclear {
            // Told as somebody's it would be wrong as often as not.
            parts.news.push(format!(
                "{path} changed while a command of yours ran, so that is probably your own change"
            ));
        }
        if all.is_empty() {
            return unclear.then_some(());
        }
        // Closest to the agent's own lines first, then as many of the others as fit.
        let small = all.iter().map(|s| s.text.len() - 1).sum::<usize>() <= room;
        let mut room = room;
        let (mut shown, mut rest) = (Vec::new(), Vec::new());
        for s in all {
            let size = s.text.len() - 1;
            if small || (s.near && size <= room) {
                room = room.saturating_sub(size);
                shown.extend(s.text);
            } else {
                rest.push(s.place);
            }
        }
        let mut out = format!("{path} changed");
        if shown.is_empty() {
            out.push_str(&format!(" in parts away from yours: {}", some(&rest)));
        } else {
            out.push_str(" (these are the new lines, no need to read it again)");
            for line in shown {
                out.push_str(&format!("\n{line}"));
            }
            if !rest.is_empty() {
                out.push_str(&format!("\nalso changed, away from your lines: {}", some(&rest)));
            }
        }
        if redefined.is_empty() {
            parts.news.push(out);
        } else {
            parts.todo.push(format!("check your use of {}: {out}", quoted(&redefined)));
        }
        Some(())
    }

    /// The same for a file the agent has only read: the definitions its own edits use, with their
    /// lines. Of others only that they are not what it read any more, once. Where else something
    /// changed does not concern it, and it will hear of that if it starts to edit the file.
    fn describe_read(
        &mut self,
        key: &str,
        path: &str,
        hunks: &[util::Hunk],
        a: &[&[u8]],
        b: &[&[u8]],
        others: &BTreeSet<String>,
    ) -> Option<String> {
        if others.is_empty() {
            return None;
        }
        let by = others.iter().cloned().collect::<Vec<_>>().join(" and ");
        let branch = self.agents.get(key)?.branch.clone();
        let names =
            |lines: &[&[u8]]| lines.iter().filter_map(|l| defines(path, l)).collect::<Vec<_>>();
        let mut used = BTreeSet::new();
        let mut lines = Vec::new();
        for h in hunks {
            let all = [names(&a[h.old.clone()]), names(&b[h.new.clone()])].concat();
            let here: Vec<String> = all.into_iter().filter(|n| self.uses(&branch, n)).collect();
            if !here.is_empty() {
                let matters = |l: &&&[u8]| defines(path, l).is_some_and(|n| here.contains(&n));
                let (old, new) = (&a[h.old.clone()], &b[h.new.clone()]);
                // From the first definition it uses. Of one that is only added, that line.
                let from = |side: &[&[u8]]| side.iter().position(|l| matters(&l)).unwrap_or(0);
                if old.iter().any(|l| matters(&l)) {
                    lines.extend(old[from(old)..].iter().map(|l| format!("\n-{}", show(l))));
                    lines.extend(new[from(new)..].iter().map(|l| format!("\n+{}", show(l))));
                } else {
                    let added = new.iter().filter(matters);
                    lines.extend(added.map(|l| format!("\n+{}", show(l))));
                }
                used.extend(here);
            }
        }
        if !used.is_empty() {
            let more = lines.len().saturating_sub(FILE_LINES);
            lines.truncate(FILE_LINES);
            if more > 0 {
                lines.push(format!("\n... {more} more lines"));
            }
            self.mind_is_current(key, path);
            let gone = self.redefined(key, path, hunks, a, b);
            let (what, names) =
                if gone.is_empty() { ("", &used) } else { ("check your use of ", &gone) };
            let names = quoted(names);
            return Some(format!("{what}{names}, changed by {by} in {path}:{}", lines.concat()));
        }
        let gone = hunks.iter().flat_map(|h| names(&a[h.old.clone()]));
        let know = self.agents.get_mut(key)?.knows.get_mut(path)?;
        let gone: BTreeSet<String> = gone.filter(|n| !know.outdated.contains(n)).collect();
        if gone.is_empty() {
            return None;
        }
        know.outdated.extend(gone.iter().cloned());
        self.mark_known(key, path);
        Some(format!("{path}, which you have read, has another {} now (by {by})", quoted(&gone)))
    }

    pub fn describe_clash(&self, c: &Clash, lost: bool) -> String {
        let id = self.clash_id(c.loser);
        let names = |ids: &[Id]| {
            let names = ids.iter().map(|&w| match self.model.edit(w) {
                Some((e, _)) => self.who(&e.by.author),
                None => "the file that was there".into(),
            });
            names.collect::<BTreeSet<_>>().into_iter().collect::<Vec<_>>().join(" and ")
        };
        let lines = |lines: &[&[u8]], from: Option<usize>| {
            let number = |i: usize| from.map(|f| format!("{:>5}  ", f + i)).unwrap_or_default();
            let most = if from.is_some() || lines.len() < 12 { 24 } else { 12 };
            let shown = lines.iter().take(most).enumerate();
            let mut out: Vec<String> =
                shown.map(|(i, l)| format!("    {}{}", number(i), show(l))).collect();
            if lines.is_empty() {
                out.push("    (nothing: deleted)".into());
            } else if lines.len() > most {
                out.push(format!("    ... {} more lines", lines.len() - most));
            }
            out.join("\n")
        };
        let (winners, loser) = (names(&c.winners), names(&[c.loser]));
        let loser_lines: Vec<&[u8]> = c.loser_lines.iter().map(|l| &l[..]).collect();
        let winner_lines: Vec<&[u8]> = c.winner_lines.iter().map(|l| &l[..]).collect();
        let now = self.model.content(&self.model.merged(), &c.path).unwrap_or_default();
        if self.is_generated(&c.path, &now) {
            let path = &c.path;
            return if lost {
                format!(
                    "clash {id}: {winners} generated {path} too, and the file has theirs. Generate \
                     it again now that both changes are in; if the clash stays open after that, \
                     run `cfork yield {id}`."
                )
            } else {
                format!("clash {id}: {loser} generated {path} too and was asked to settle it.")
            };
        }
        let path_clash = c.loser_lines.len() <= 1 && c.winner_lines.is_empty();
        if lost && let Some(text) = self.describe_created_twice(c, &id, &winners) {
            return text;
        }
        if lost {
            let region = self.clash_region(c);
            let place = match &region {
                Some((at, _)) if at.len() > 1 => format!("{}:{}-{}", c.path, at.start + 1, at.end),
                _ => self.place(c),
            };
            let mut out = format!(
                "clash {id} at {place}: {winners} changed this first, and your edit {} was made \
                 without seeing that. The file has their lines; yours are kept but not in it.",
                self.model.label(c.loser)
            );
            let (theirs, yours) = match &region {
                Some((at, yours)) => (
                    lines(&util::lines(&now)[at.clone()], Some(at.start + 1)),
                    lines(&yours.iter().map(|l| &l[..]).collect::<Vec<_>>(), None),
                ),
                None => (lines(&winner_lines, None), lines(&loser_lines, None)),
            };
            if region.is_none() && path_clash {
                out.push_str(&format!("\n  yours:\n{yours}"));
            } else {
                out.push_str(&format!("\n  in the file now:\n{theirs}\n  yours:\n{yours}"));
            }
            out.push_str(&format!(
                "\n  Settle it now: edit the lines in the file so that both intentions hold, or \
                 run `cfork yield {id}` if theirs is enough."
            ));
            out
        } else {
            format!(
                "clash {id} at {}: {loser} also changed lines you changed. Yours are in the \
                 file; {loser} was asked to settle it. Theirs:\n{}",
                self.place(c),
                lines(&loser_lines, None)
            )
        }
    }

    /// Two agents made the same new file, or one was moved to where another is.
    fn describe_created_twice(&self, c: &Clash, id: &str, winners: &str) -> Option<String> {
        let (edit, _) = self.model.edit(c.loser)?;
        let path = &c.path;
        let mut out = match edit.kind {
            Kind::Create => format!(
                "clash {id}: {winners} created {path} before you did, and you had not seen that. \
                 The folder has their file; yours is kept but not in it."
            ),
            Kind::Rename => format!(
                "clash {id}: you moved a file to {path}, where {winners} already had one. The \
                 folder has theirs there."
            ),
            _ => return None,
        };
        let now = self.model.content(&self.model.merged(), path).unwrap_or_default();
        let lines = util::lines(&now);
        if now.contains(&0) || lines.len() > CREATED_LINES {
            out.push_str(&format!("\n  Theirs has {} lines; read it.", lines.len()));
        } else {
            out.push_str("\n  It now reads:");
            for (i, line) in lines.iter().enumerate().take(lines.len().saturating_sub(1)) {
                out.push_str(&format!("\n    {:>4}  {}", i + 1, show(line)));
            }
        }
        out.push_str(&format!(
            "\n  Settle it now: edit {path} so that it has what both of you need, or run `cfork \
             yield {id}` if theirs is enough."
        ));
        Some(out)
    }

    /// The lines a clash is about, as both sides see them: where they are in the file now, and
    /// what the losing edit has there.
    fn clash_region(&self, c: &Clash) -> Option<(Range<usize>, Vec<Vec<u8>>)> {
        let now = self.model.content(&self.model.merged(), &c.path)?;
        let lost = self.model.as_written(c.loser)?;
        if now.contains(&0) || lost.contains(&0) {
            return None;
        }
        let (a, b) = (util::lines(&lost), util::lines(&now));
        let line = self.clash_line(c);
        let hunks = util::hunks(&a, &b);
        let hunk = hunks.into_iter().find(|h| match line {
            Some(line) => h.new.contains(&line),
            None => h.old.clone().any(|l| c.loser_lines.iter().any(|m| &m[..] == a[l])),
        })?;
        Some((hunk.new, a[hunk.old].iter().map(|l| l.to_vec()).collect()))
    }

    pub fn clash_id(&self, loser: Id) -> String {
        self.model.label(loser).replacen('e', "c", 1)
    }

    fn clash_line(&self, c: &Clash) -> Option<usize> {
        let blame = self.model.blame(&self.model.merged(), &c.path);
        blame.iter().position(|w| {
            c.winners.contains(&w.edit) && w.edit != 0
                || w.also.iter().any(|e| c.winners.contains(e))
        })
    }

    /// "path:line" of what won a clash.
    pub fn place(&self, c: &Clash) -> String {
        match self.clash_line(c) {
            Some(line) => format!("{}:{}", c.path, line + 1),
            None => c.path.clone(),
        }
    }

    /// Tells an agent who else is at work in a file it has opened.
    pub fn presence(&mut self, key: &str, path: &str) {
        let Some(me) = self.agents.get(key) else { return };
        let merged = self.model.merged();
        let Some(file) = self.model.files(&merged).get(path).copied() else { return };
        let now = util::now_ms();
        let told = me.knows.get(path).map(|k| k.told.clone()).unwrap_or_default();
        let mut found = Vec::new();
        let others = self.model.branches();
        let others: Vec<String> =
            others.filter(|b| **b != me.branch && !is_below(b, &me.branch)).cloned().collect();
        for branch in others {
            let recent = self.model.unlanded(&branch).into_iter().rev().find_map(|e| {
                let (edit, meta) = self.model.edit(e)?;
                // Not what lay there uncommitted before anybody started.
                let theirs = edit.file == file && meta.how != "init";
                (theirs && now - meta.time < RECENT).then_some(())
            });
            if recent.is_none() {
                continue;
            }
            let agent = self.agents.values().find(|a| a.branch == branch);
            let active = branch == self.human || agent.is_some_and(|a| a.busy());
            if !active || told.get(&branch).is_some_and(|t| now - t < RECENT) {
                continue;
            }
            found.push(branch);
        }
        // Nobody works on a generated file by hand.
        let text = || self.model.content(&merged, path).unwrap_or_default();
        if found.is_empty() || self.is_generated(path, &text()) {
            return;
        }
        let Some(agent) = self.agents.get_mut(key) else { return };
        for branch in found {
            agent.push(Item::Presence { branch: branch.clone(), path: path.into() });
            if let Some(know) = agent.knows.get_mut(path) {
                know.told.insert(branch, now);
            }
        }
        self.touch(key);
        self.mark_known(key, path);
    }

    fn describe_presence(&self, key: &str, branch: &str, paths: Vec<String>) -> Option<String> {
        if paths.is_empty() {
            return None;
        }
        let merged = self.model.merged();
        let mine = |e: Id| self.model.edit(e).is_some_and(|(e, _)| e.by.branch == branch);
        let files = self.model.files(&merged);
        // Where exactly matters only to somebody who works in the file too.
        let me = self.agents.get(key)?;
        let wrote = |path: &str| files.get(path).is_some_and(|&f| self.has_written(me, f));
        let files = paths.iter().map(|path| {
            if !wrote(path) {
                return path.clone();
            }
            let blame = self.model.blame(&merged, path);
            let lines = blame.iter().enumerate().filter(|(_, w)| w.edit != 0 && mine(w.edit));
            match &ranges(lines.map(|(i, _)| i + 1))[..] {
                [] => path.clone(),
                places => format!("{path} ({})", some(places)),
            }
        });
        let files = files.collect::<Vec<_>>().join(", ");
        // Their task, if this is the first the agent hears of them.
        let before = self.agents.get(key)?.knows.iter();
        let mut before = before.filter(|(p, _)| !paths.contains(p));
        let known = before.any(|(_, k)| k.told.contains_key(branch));
        // Of a subagent, what whoever started it is at. One of the same group knows that.
        let lead = lead_of(branch);
        let agent = self.agents.values().find(|a| a.branch == lead && a.sub.is_none());
        let agent = agent.filter(|_| lead != lead_of(&me.branch));
        let doing = agent.map(|a| &a.doing).filter(|d| !d.is_empty() && !known);
        let doing = doing.map(|d| format!(". Their task: \"{d}\"")).unwrap_or_default();
        Some(format!("{} is also changing {files}{doing}", self.who(branch)))
    }

    /// What an agent has to know, the first time it is of use to it. A subagent needs it only if
    /// it changes something.
    pub fn hello(&mut self, key: &str) -> Option<String> {
        let agent = self.agents.get_mut(key).filter(|a| !a.introduced)?;
        if agent.sub.is_none() {
            agent.introduced = true;
            return self.introduction(key);
        }
        self.model.edits_of(&agent.name).next()?;
        agent.introduced = true;
        Some(format!(
            "[clusterfork] Your edits are recorded as branch `{}`. If you are to commit them, run \
             `cfork land -m \"...\"`, because `git commit` would take everybody's.",
            agent.name
        ))
    }

    /// Said once, with the first prompt.
    pub fn introduction(&self, key: &str) -> Option<String> {
        let me = self.agents.get(key)?;
        let mut out = format!(
            "[clusterfork] You share this folder with other agents. Your edits are recorded as \
             branch `{}`; to commit them run `cfork land {} -m \"...\"`, because `git commit` \
             would take everybody's.",
            me.name, me.name
        );
        let others = self.agents.values().filter(|a| {
            let there = a.busy() && a.counts() && a.sub.is_none();
            there && a.branch != me.branch && !a.doing.is_empty()
        });
        let others: Vec<String> = others
            .map(|a| {
                let mut files: Vec<String> = Vec::new();
                for e in self.model.unlanded(&a.branch).into_iter().rev() {
                    let path = self.model.path_of_edit(e);
                    if !files.contains(&path) && files.len() < 3 {
                        files.push(path);
                    }
                }
                let files = if files.is_empty() {
                    String::new()
                } else {
                    format!(", in {}", files.join(", "))
                };
                format!("\n- {}: \"{}\"{files}", a.branch, a.doing)
            })
            .collect();
        if !others.is_empty() {
            out.push_str(&format!(" Also at work:{}", others.concat()));
        }
        Some(out)
    }
}

/// Who made an edit, from one agent's point of view.
#[derive(Clone, Copy, PartialEq, Eq)]
enum Whose {
    /// Its own or its subagents'.
    Own,
    /// By a command that may have been its own.
    Unclear,
    Others,
}

fn whose(me: &Agent, edit: &Edit, meta: &Meta) -> Whose {
    let mine = |name: &str| name == me.name || is_below(name, &me.name);
    if mine(&edit.by.author) {
        Whose::Own
    } else if meta.may.iter().any(|n| mine(n)) {
        Whose::Unclear
    } else {
        Whose::Others
    }
}

/// "`a`, `b`".
fn quoted(names: &BTreeSet<String>) -> String {
    some(&names.iter().map(|n| format!("`{n}`")).collect::<Vec<_>>())
}

fn some(items: &[String]) -> String {
    let mut out = items.iter().take(6).cloned().collect::<Vec<_>>().join(", ");
    if items.len() > 6 {
        out.push_str(&format!(" and {} more", items.len() - 6));
    }
    out
}

/// "line 3", "lines 7-9".
pub fn ranges(lines: impl Iterator<Item = usize>) -> Vec<String> {
    let mut out: Vec<(usize, usize)> = Vec::new();
    for l in lines {
        match out.last_mut() {
            Some((_, end)) if l <= *end + 2 => *end = l,
            _ => out.push((l, l)),
        }
    }
    let text = |(a, b): (usize, usize)| {
        if a == b { format!("line {a}") } else { format!("lines {a}-{b}") }
    };
    out.into_iter().map(text).collect()
}
