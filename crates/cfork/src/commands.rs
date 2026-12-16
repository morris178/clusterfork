//! What the command line and the MCP server ask of the daemon.

use crate::agents::{Agent, Copy, Harness, Hooks, Item};
use crate::core::{Core, UNATTRIBUTED, apply_tool};
use crate::measure::Measure;
use crate::model::{self, Change};
use crate::shell::{self, Shell};
use crate::store::{Entry, Meta};
use crate::util::{self, ago, plural, show};
use anyhow::{Context, Result, anyhow, bail};
use cfork_core::{At, Event, Id, Kind, Target};
use serde_json::{Value, json};
use std::collections::{BTreeMap, BTreeSet};
use std::path::Path;

pub struct Reply {
    pub text: String,
    pub data: Value,
}

pub fn say(text: impl Into<String>) -> Result<Reply> {
    Ok(Reply { text: text.into(), data: Value::Null })
}

pub fn session(env: &Value) -> Option<&str> {
    sessions(env).into_iter().next()
}

/// More than one if an agent has started another one in its shell: that has both names.
fn sessions(env: &Value) -> Vec<&str> {
    let var = |name: &str| env[name].as_str().filter(|v| !v.is_empty());
    if let Some(one) = var("CFORK_SESSION") {
        return vec![one];
    }
    // Codex's own name for a subagent is the thread; the session is the one all of them share.
    let codex = var("CODEX_SESSION_ID").or_else(|| var("CODEX_THREAD_ID"));
    codex.into_iter().chain(var("CLAUDE_CODE_SESSION_ID")).collect()
}

impl Core {
    pub fn command(&mut self, name: &str, args: &Value, env: &Value) -> Result<Reply> {
        if name == "dev-note" {
            crate::dev::note(self, args)?;
            return say("ok");
        }
        if name == "app-health" {
            self.app_health(args)?;
            return say("ok");
        }
        let caller = self.caller(args, env);
        let looks = ["ping", "status", "why", "doctor", "report", "stop"];
        if caller.is_none() && !sessions(env).is_empty() && !looks.contains(&name) {
            bail!(
                "several agents of this session are running this same script, so it is not clear \
                 whose `cfork` this is. Run cfork itself as your command, not through a script."
            );
        }
        let me = match &caller {
            Some(key) => self.agents[key].branch.clone(),
            None => self.human.clone(),
        };
        let author = caller.as_ref().map_or(self.human.clone(), |k| self.agents[k].name.clone());
        let text = |name: &str| args[name].as_str().unwrap_or_default();
        if !matches!(name, "read" | "edit" | "write") {
            self.sync();
            for branch in self.private.keys().cloned().collect::<Vec<_>>() {
                self.sync_private(&branch, None);
            }
        }
        if caller.is_some() {
            let m = Measure::new("command", &author).tool(name).detail(text("to"));
            self.measure(m);
        }
        match name {
            "ping" => {
                if let Some(init) = args["init"].as_bool() {
                    self.sync();
                    self.opening = init;
                }
                if args["trusted"] == true {
                    self.silence = Default::default();
                }
                say("ok")
            }
            "status" => self.status(&me),
            "why" => self.why(text("place"), &me),
            "tell" => self.tell(&author, text("to"), text("text")),
            "log" => {
                self.log(args["count"].as_u64().unwrap_or(30) as usize, args["what"].as_str(), &me)
            }
            "diff" => {
                let part = self.part_named(text("branch"), &me, &author)?;
                say(self.diff(&self.model.landed_at(), &self.part_at(&part)))
            }
            "hide" | "unhide" => {
                self.hide(&author, &me, text("what"), name == "hide", args["yes"] == true)
            }
            "yield" => self.yield_(&author, &me, text("clash")),
            "try" => self.try_hidden(caller.as_deref(), &author, args["name"].as_str()),
            "copy" => self.copy_named(args, &me, &author),
            "land_prepare" => self.land_prepare(args, &me, &author),
            "land_finish" => self.land_finish(args, &author),
            "land_after" => self.land_after(args, &me, caller, &author),
            "land_cancel" => self.land_cancel(args, &me, &author),
            "land_waited" => self.land_waited(text("waited")),
            "land_failed" => self.land_failed(args),
            "check_prepare" => self.check_prepare(args, &me, &author),
            "eject" => self.eject(text("to")),
            "doctor" => self.doctor(),
            "report" => {
                let since = args["last"].as_i64().map_or(0, |m| util::now_ms() - m * 60_000);
                self.report(since).map(|(text, data)| Reply { text, data })
            }
            "stop" => {
                self.stopping = true;
                say("stopped")
            }
            "read" | "edit" | "write" => {
                let key = caller.ok_or_else(|| {
                    anyhow!("no session: CLAUDE_CODE_SESSION_ID or CFORK_SESSION is not set")
                })?;
                let mut text = match name {
                    "read" => self.read(&key, args)?,
                    _ => self.write(&key, name, args)?,
                };
                // With hooks the notes come with the batch; without them this is the only way.
                if !self.agents[&key].introduced
                    && let Some(news) = self.deliver(&key)
                {
                    text = format!("{text}\n\n{news}");
                }
                say(text)
            }
            other => bail!("this daemon does not know `{other}`"),
        }
    }

    /// The agent that runs this command, or `None` for a person.
    pub fn caller(&mut self, args: &Value, env: &Value) -> Option<String> {
        if let Some(call) = args["call"].as_str()
            && let Some((_, key)) = self.calls.iter().find(|(id, _)| id == call)
        {
            return Some(key.clone());
        }
        let sessions = sessions(env);
        let session = sessions.first()?.to_string();
        // Codex says which subagent it is.
        if let Some(thread) = env["CODEX_THREAD_ID"].as_str()
            && let sub = format!("{session}/{thread}")
            && self.agents.contains_key(&sub)
            && sessions.len() == 1
        {
            return Some(sub);
        }
        // A subagent has its parent's session; the shell that it runs in gives it away. So does
        // that of an agent which another one has started in its own.
        match self.by_shell(&sessions, env)[..] {
            [] => {}
            [ref key] => {
                let key = key.clone();
                if let Some(agent) = self.agents.get_mut(&key) {
                    agent.last = util::now_ms();
                }
                self.learn_thread(&key, env);
                return Some(key);
            }
            _ => return None,
        }
        if !self.agents.contains_key(&session) {
            self.meet(&session, env, None);
        }
        let agent = self.agents.get_mut(&session)?;
        if let Some(pid) = env["cli_pid"].as_u64()
            && !agent.introduced
        {
            agent.hooks = match agent.hooks {
                Hooks::Unknown => Hooks::FirstCommand(pid as u32),
                Hooks::FirstCommand(first) if pid != u64::from(first) => Hooks::Missing,
                state => state,
            };
        }
        agent.last = util::now_ms();
        agent.ended = false;
        agent.acted = true;
        self.learn_thread(&session, env);
        self.touch(&session);
        Some(session)
    }

    /// The agents that may have started the shell a command runs in. More than one only if they
    /// run the same script at the same time.
    fn by_shell(&self, sessions: &[&str], env: &Value) -> Vec<String> {
        for line in env["shells"].as_array().into_iter().flatten().filter_map(Value::as_str) {
            if let Some((_, id)) = shell::signed(line) {
                let mut keys = sessions.iter().map(|s| format!("{s}/{id}"));
                if let Some(key) = keys.find(|k| self.agents.contains_key(k)) {
                    return vec![key];
                }
            }
            let of = |s: &&Shell| {
                self.agents.get(&s.agent).is_some_and(|a| sessions.contains(&&a.session[..]))
                    && shell::runs(line, &s.command)
            };
            let fits: Vec<&Shell> = self.shells.iter().filter(of).collect();
            // `ls` is in the command line of a longer command, too.
            let longest = fits.iter().map(|s| s.command.len()).max();
            let fits = fits.iter().filter(|s| Some(s.command.len()) == longest);
            let fits: BTreeSet<&String> = fits.map(|s| &s.agent).collect();
            if !fits.is_empty() {
                return fits.into_iter().cloned().collect();
            }
        }
        vec![]
    }

    /// T3 Code runs all its Codex threads in one process, so hooks cannot say which one it is.
    /// The agent's own commands can.
    fn learn_thread(&mut self, key: &str, env: &Value) {
        let var = |name: &str| env[name].as_str().filter(|v| !v.is_empty()).map(String::from);
        if let Some(thread) = var("T3CODE_THREAD_ID")
            && let Some(agent) = self.agents.get_mut(key)
            && agent.harness == Harness::Codex
            && agent.sub.is_none()
            && agent.thread.is_none()
            && env["CODEX_THREAD_ID"].as_str() == Some(&agent.session)
        {
            agent.thread = Some(thread);
            agent.t3 = agent.t3.take().or_else(|| var("T3CODE_CLI_PATH"));
            self.touch(key);
        }
    }

    /// The agent of this name; of several, the one at work.
    fn named(&self, name: &str) -> Option<&Agent> {
        self.agents.values().filter(|a| a.name == name).max_by_key(|a| (a.live(), a.last))
    }

    pub fn branch_named(&self, text: &str, me: &str) -> Result<String> {
        match text {
            "" | "me" | "mine" => return Ok(me.into()),
            "human" => return Ok(self.human.clone()),
            _ => {}
        }
        let mut all: BTreeSet<&String> = self.model.branches().collect();
        all.extend(self.agents.values().map(|a| &a.branch));
        if let Some(b) = all.iter().find(|b| **b == text) {
            return Ok(b.to_string());
        }
        if let Some(a) = self.agents.values().find(|a| a.was.contains(text)) {
            return Ok(a.branch.clone());
        }
        let fits: Vec<&&String> = all.iter().filter(|b| b.contains(text)).collect();
        match fits[..] {
            [one] => Ok(one.to_string()),
            _ => {
                let names = all.iter().map(|b| b.as_str()).collect::<Vec<_>>().join(", ");
                bail!("no single branch fits \"{text}\"; there are: {names}")
            }
        }
    }

    // ---- looking ----

    fn status(&mut self, me: &str) -> Result<Reply> {
        let merged = self.model.merged();
        let files = self.model.files(&merged);
        let names: BTreeMap<_, _> = files.iter().map(|(p, f)| (*f, p.clone())).collect();
        let head = self.model.head.as_deref().map_or("no commit yet", |h| &h[..h.len().min(9)]);
        let mut out = format!("{} is the merged view, on {head}\n", self.repo.root.display());
        let mut branches: BTreeSet<String> = self.model.branches().cloned().collect();
        let agents = self.agents.values().filter(|a| a.live() && a.counts());
        branches.extend(agents.map(|a| a.branch.clone()));
        let mut rows = Vec::new();
        for branch in branches {
            let edits = self.model.unlanded(&branch);
            let hidden = self.model.is_hidden(&branch);
            let passing = if hidden { BTreeSet::new() } else { self.passing(&edits) };
            let edits: BTreeSet<Id> = edits.difference(&passing).copied().collect();
            let paths: BTreeSet<String> = edits
                .iter()
                .filter_map(|&e| {
                    let file = self.model.edit(e)?.0.file;
                    Some(names.get(&file).cloned().unwrap_or_else(|| self.model.path_of_edit(e)))
                })
                .collect();
            let agent = self.agents.values().filter(|a| a.branch == branch && a.sub.is_none());
            let agent = agent.max_by_key(|a| a.last);
            let state = match agent {
                Some(a) if a.busy() => "working",
                Some(a) if !a.ended => "idle",
                Some(_) => "ended",
                None => "",
            };
            if edits.is_empty() && matches!(state, "ended" | "") && !hidden {
                continue;
            }
            let mut helpers: BTreeMap<String, usize> = BTreeMap::new();
            for &e in &edits {
                let by = self.model.edit(e).map(|(e, _)| e.by.author.clone()).unwrap_or_default();
                if by.strip_prefix(&branch[..]).is_some_and(|rest| rest.starts_with('/')) {
                    *helpers.entry(by).or_default() += 1;
                }
            }
            rows.push(json!({
                "branch": branch,
                "helpers": helpers,
                "human": branch == self.human,
                "mine": branch == me,
                "hidden": hidden,
                "state": state,
                "last": agent.map(|a| a.last),
                "doing": agent.map(|a| a.doing.clone()),
                "edits": edits.len(),
                "files": paths,
                "private": self.private.get(&branch).map(|t| t.root.clone()),
                "thread": agent.and_then(|a| a.thread.clone()),
                "lands_after": self.waiting.iter().find(|w| w.branch == branch).map(|w| &w.after),
            }));
        }
        if rows.is_empty() {
            out.push_str("nothing unlanded, nobody at work\n");
        }
        let width =
            rows.iter().map(|r| r["branch"].as_str().unwrap_or("").len()).max().unwrap_or(0);
        for r in &rows {
            let branch = r["branch"].as_str().unwrap_or_default();
            let files: Vec<&str> =
                r["files"].as_array().into_iter().flatten().filter_map(|f| f.as_str()).collect();
            out.push_str(&format!(
                "  {branch:width$}  {} in {}",
                plural(r["edits"].as_u64().unwrap_or(0) as usize, "edit"),
                match files[..] {
                    [] => "no files".into(),
                    [a] => a.to_string(),
                    [a, b] => format!("{a}, {b}"),
                    [a, b, ..] => format!("{a}, {b} and {} more", files.len() - 2),
                }
            ));
            let mut notes = Vec::new();
            if r["human"] == true {
                notes.push("human".to_string());
            }
            if r["mine"] == true && r["human"] != true {
                notes.push("you".into());
            }
            if let Some(dir) = r["private"].as_str() {
                notes.push(format!("hidden, works in {dir}"));
            } else if r["hidden"] == true {
                notes.push("hidden".into());
            }
            if let Some(after) = r["lands_after"].as_str() {
                notes.push(format!("lands after {after}"));
            }
            if let Some(last) = r["last"].as_i64() {
                notes.push(format!("{}, {}", r["state"].as_str().unwrap_or_default(), ago(last)));
            }
            if let Some(doing) = r["doing"].as_str().filter(|d| !d.is_empty()) {
                notes.push(format!("\"{doing}\""));
            }
            out.push_str(&format!("  ({})\n", notes.join("; ")));
            let helpers: Vec<String> = r["helpers"]
                .as_object()
                .into_iter()
                .flatten()
                .map(|(name, n)| format!("{} {n}", name.rsplit('/').next().unwrap_or(name)))
                .collect();
            let first = r["helpers"].as_object().and_then(|h| h.iter().next());
            // One who did it all needs no line of its own.
            if let Some((name, _)) = first.filter(|(_, n)| **n != r["edits"]) {
                out.push_str(&format!(
                    "    of these by {}; `cfork land {name}` commits one's part only\n",
                    helpers.join(", ")
                ));
            }
        }
        let clashes = self.model.clashes();
        let mut open = Vec::new();
        for c in &clashes {
            let branch = |id: Id| self.model.edit(id).map(|(e, _)| e.by.branch.clone());
            let mut winners: Vec<String> = c.winners.iter().filter_map(|&w| branch(w)).collect();
            winners.dedup();
            let (id, place) = (self.clash_id(c.loser), self.place(c));
            let loser = branch(c.loser).unwrap_or_default();
            let against =
                if winners.is_empty() { "the file there".into() } else { winners.join(", ") };
            out.push_str(&format!("clash {id}  {place}: {loser} lost to {against}; to settle\n"));
            let lines = |l: &[cfork_core::Line]| l.iter().map(|l| show(l)).collect::<Vec<_>>();
            open.push(json!({
                "id": id, "place": place, "loser": loser, "winners": winners,
                "in_file": lines(&c.winner_lines), "left_out": lines(&c.loser_lines),
            }));
        }
        let broken = self.broken(me, None);
        for line in &broken {
            out.push_str(&format!("{line}\n"));
        }
        for (path, why) in &self.stuck {
            out.push_str(&format!("cannot write {path}: {why}\n"));
        }
        let messages: Vec<String> = self
            .model
            .store
            .journal()?
            .into_iter()
            .filter_map(|(_, time, e)| match e {
                Entry::Tell { from, to, text } if to == self.human => {
                    Some(format!("message from {from}, {}: {text}", ago(time)))
                }
                _ => None,
            })
            .collect();
        if me == self.human {
            for m in messages.iter().rev().take(5) {
                out.push_str(&format!("{m}\n"));
            }
        }
        let warnings = self.agents.values().filter_map(Agent::hook_warning);
        let warnings: Vec<_> = warnings.chain(self.silence.warning.clone()).collect();
        for warning in &warnings {
            out.push_str(&format!("{warning}\n"));
        }
        let data = json!({
            "warnings": warnings,
            "root": self.repo.root, "head": self.model.head, "position": merged.pos,
            "branches": rows, "clashes": open, "messages": messages, "stuck": self.stuck,
            "broken": broken,
        });
        Ok(Reply { text: out, data })
    }

    fn why(&mut self, place: &str, me: &str) -> Result<Reply> {
        let (path, line) = match place.rsplit_once(':') {
            Some((p, l)) => (p, l.parse::<usize>().with_context(|| format!("line \"{l}\""))?),
            None => bail!("which line? `cfork why <file>:<line>`"),
        };
        let path = self.tree.relative(&self.repo.root.join(path)).unwrap_or_else(|| path.into());
        let merged = self.model.merged();
        let text = self.model.content(&merged, &path);
        let text = text.ok_or_else(|| anyhow!("no {path} in the merged view"))?;
        let lines = util::lines(&text);
        let blame = self.model.blame(&merged, &path);
        let (Some(why), Some(content)) =
            (line.checked_sub(1).and_then(|l| blame.get(l)), lines.get(line.wrapping_sub(1)))
        else {
            bail!("{path} has {}", plural(lines.len(), "line"));
        };
        let mut out = format!("{path}:{line}  {}\n", show(content));
        for line in self.broken(me, Some(&path)) {
            out.push_str(&format!("{line}\n"));
        }
        let Some((_, _)) = self.model.edit(why.edit) else {
            out.push_str(&self.git_blame(&path, &text, line - 1));
            return say(out);
        };
        for &id in [why.edit].iter().chain(&why.also) {
            let Some((e, meta)) = self.model.edit(id) else { continue };
            let agent = self.agents.values().find(|a| a.name == e.by.author);
            let doing = agent.map(|a| a.doing.as_str()).filter(|d| !d.is_empty());
            out.push_str(&format!(
                "{} by {}, {} ({}){}\n",
                self.model.label(id),
                self.who(&e.by.author),
                ago(meta.time),
                meta.detail.as_deref().map_or(meta.how.clone(), |d| format!(
                    "{}: {}",
                    meta.how,
                    show(d.as_bytes())
                )),
                doing.map(|d| format!(", working on \"{d}\"")).unwrap_or_default(),
            ));
            if let Some(a) = agent.filter(|a| a.busy()) {
                out.push_str(&format!(
                    "{} is still at it (last action {}); ask with `cfork tell {} \"...\"`\n",
                    a.name,
                    ago(a.last),
                    a.name
                ));
            }
            if self.model.landed.contains(&id) {
                out.push_str("already committed\n");
            }
        }
        for l in why.replaced.iter().take(8) {
            out.push_str(&format!("replaced: {}\n", show(l)));
        }
        say(out)
    }

    /// For a line nobody has touched: what Git knows.
    fn git_blame(&self, path: &str, text: &[u8], line: usize) -> String {
        let old = self.model.content(&At::merged(0), path).unwrap_or_default();
        let hunks = util::hunks(&util::lines(&old), &util::lines(text));
        let mut at = line as i64;
        for h in hunks.iter().take_while(|h| h.new.end <= line) {
            at += h.old.len() as i64 - h.new.len() as i64;
        }
        let range = format!("{0},{0}", at + 1);
        let commit = self.model.head.as_deref().unwrap_or("HEAD");
        let args = ["blame", "-L", &range, "--porcelain", commit, "--", path];
        let found = self.repo.text(&args).unwrap_or_default();
        let field =
            |name: &str| found.lines().find_map(|l| l.strip_prefix(name)).unwrap_or_default();
        if field("summary ").is_empty() {
            return "unchanged since the last commit\n".into();
        }
        let id = found.get(..9).unwrap_or_default();
        format!("unchanged here; from commit {id} by {}: {}\n", field("author "), field("summary "))
    }

    fn log(&mut self, count: usize, what: Option<&str>, me: &str) -> Result<Reply> {
        // A branch, or a file.
        let path = what.filter(|w| self.model.files(&self.model.merged()).contains_key(*w));
        let branch =
            what.filter(|_| path.is_none()).map(|w| self.part_named(w, me, me)).transpose()?;
        let mut out = Vec::new();
        for pos in (1..=self.model.pos()).rev() {
            if out.len() >= count {
                break;
            }
            let Some((event, meta)) = self.model.event(pos) else { continue };
            let label = self.model.label(pos);
            let line = match event {
                Event::Edit(e) => {
                    let at = self.model.path_of_edit(pos);
                    if path.is_some_and(|p| p != at)
                        || branch.as_ref().is_some_and(|b| *b != e.by.branch && *b != e.by.author)
                    {
                        continue;
                    }
                    let added: usize = e.ops.iter().map(|o| o.insert.len()).sum();
                    let removed: usize = e.ops.iter().map(|o| o.delete.len()).sum();
                    let did = match e.kind {
                        Kind::Text => format!("{at} +{added} -{removed}"),
                        Kind::Binary => format!("{at} (whole file)"),
                        Kind::Create => {
                            format!("{at} created, {}", plural(added.saturating_sub(1), "line"))
                        }
                        Kind::Delete => format!("{at} deleted"),
                        Kind::Rename => format!("moved to {}", show(&e.ops[0].insert[0])),
                    };
                    let mut notes = vec![meta.how.clone()];
                    if let Some(d) = &meta.detail {
                        notes.push(show(util::lines(d.as_bytes())[0]));
                    }
                    if meta.guess {
                        notes.push("author inferred".into());
                    }
                    if self.model.landed.contains(&pos) {
                        notes.push("landed".into());
                    }
                    format!("{}  {did}  ({})", e.by.author, notes.join("; "))
                }
                _ if what.is_some() => continue,
                Event::Hide { by, target } => format!("{by}  hid {}", self.target_name(target)),
                Event::Unhide { by, target } => format!("{by}  unhid {}", self.target_name(target)),
                Event::Yield { by, loser, .. } => {
                    format!("{by}  yielded {}", self.clash_id(*loser))
                }
            };
            out.push(format!("{label:>6}  {:>10}  {line}", ago(meta.time)));
        }
        say(if out.is_empty() { "nothing recorded yet".into() } else { out.join("\n") })
    }

    fn target_name(&self, t: &Target) -> String {
        match t {
            Target::Branch(b) => b.clone(),
            Target::Edit(e) => self.model.label(*e),
        }
    }

    /// A patch from one view to another.
    pub fn diff(&self, from: &At, to: &At) -> String {
        let mut out = String::new();
        for path in self.model.differing(from, to) {
            let (a, b) = (self.model.content(from, &path), self.model.content(to, &path));
            out.push_str(&patch(&path, a.as_deref(), b.as_deref()));
        }
        out
    }

    // ---- talking ----

    fn tell(&mut self, from: &str, to: &str, text: &str) -> Result<Reply> {
        if text.trim().is_empty() {
            bail!("tell them what? `cfork tell <agent> \"...\"`");
        }
        if to == "human" || to == self.human {
            let to = self.human.clone();
            self.model.store.note(
                self.model.pos(),
                &Entry::Tell { from: from.into(), to, text: text.into() },
            )?;
            return say("They will see it in `cfork status`.");
        }
        let keys: Vec<String> = if to == "all" {
            // Subagents at work, too. Whoever started the one that writes hears from it anyway.
            let lead = from.split('/').next();
            let all = self.agents.values().filter(|a| {
                let there = if a.sub.is_some() { a.busy() } else { a.live() };
                there && a.name != from && Some(&a.name[..]) != lead
            });
            all.map(|a| a.key.clone()).collect()
        } else if let Some(a) = self.named(to).filter(|a| a.live() || a.sub.is_some()) {
            vec![a.key.clone()]
        } else {
            let branch = self.branch_named(to, "")?;
            let of = |a: &&crate::agents::Agent| a.branch == branch && a.sub.is_none();
            // A session that has ended may still be reached.
            let found = self.agents.values().filter(of).max_by_key(|a| (a.live(), a.last));
            found.map(|a| a.key.clone()).into_iter().collect()
        };
        if keys.is_empty() {
            bail!("nobody by that name is at work; see `cfork status`");
        }
        let mut said = Vec::new();
        for key in keys {
            let reached = self.reach(&key);
            let meant = (reached != key).then(|| self.agents[&key].name.clone());
            let about = meant.as_ref().map(|m| format!(" for {m}")).unwrap_or_default();
            let item = Item::Tell { from: from.into(), text: text.into(), to: meant.clone() };
            let key = reached;
            if let Some(meant) = &meant {
                said.push(format!(
                    "{meant} has finished, so this goes to {}.",
                    self.agents[&key].name
                ));
            }
            let agent = &self.agents[&key];
            if to == "all" && !agent.counts() {
                // If it is an agent after all, it finds this with its first step.
                self.agents.get_mut(&key).expect("listed above").push(item.clone());
                self.touch(&key);
                continue;
            }
            // Whoever is written to by name is meant, and must hear it before their turn ends.
            self.agents.get_mut(&key).expect("listed above").acted = true;
            let agent = &self.agents[&key];
            let name = agent.name.clone();
            let entry = Entry::Tell { from: from.into(), to: name.clone(), text: text.into() };
            let (idle, live) = (agent.idle, agent.live());
            let resume = match agent.harness {
                Harness::Codex => format!("codex resume {}", agent.session),
                _ => format!("claude --resume {}", agent.session),
            };
            // Nothing would reach an idle agent before its next prompt. Where its host can do that, this is one.
            if self.wake(&key, &format!("[clusterfork] message from {from}{about}: {text}")) {
                said.push(if live {
                    format!("{name} was idle, so it gets this as a new turn.")
                } else {
                    format!(
                        "{name} was no longer at work, so it gets this as a new turn in its thread."
                    )
                });
                self.model.store.note(self.model.pos(), &entry)?;
                continue;
            }
            said.push(if !live {
                format!("{name} is no longer at work. It only sees this if somebody opens its session again: `{resume}`.")
            } else if idle {
                format!("{name} is idle and will see it with its next prompt.")
            } else {
                format!("{name} will see it with its next step.")
            });
            self.agents.get_mut(&key).expect("listed above").push(item.clone());
            self.touch(&key);
            self.model.store.note(self.model.pos(), &entry)?;
        }
        if said.is_empty() {
            return say("Nobody else has done anything here yet. Whoever starts to will see it.");
        }
        say(said.join("\n"))
    }

    /// Gives an idle agent a text as a new turn, where the host can do that. Costs tokens, so only
    /// for what cannot wait for its next prompt.
    pub fn wake(&self, key: &str, text: &str) -> bool {
        let Some(agent) = self.agents.get(key).filter(|a| a.idle) else { return false };
        let mut command = match (&agent.thread, &agent.t3, &agent.codex) {
            (Some(thread), Some(t3), _) => {
                let mut c = std::process::Command::new(t3);
                c.args(["thread", "send", thread, text]);
                c
            }
            // An open session looks into its queue every few seconds. In T3 Code that would be a
            // turn T3 Code knows nothing of.
            (None, None, Some(codex)) if !agent.ended && agent.sub.is_none() => {
                let mut c = std::process::Command::new(&codex.program);
                c.args(["queue", "--thread", &agent.session, "--message", text]);
                if let Some(home) = &codex.home {
                    c.env("CODEX_HOME", home);
                }
                c
            }
            _ => return false,
        };
        let null = std::process::Stdio::null;
        let sent = command.stdin(null()).stdout(null()).stderr(null()).spawn();
        let Ok(mut sent) = sent else { return false };
        std::thread::spawn(move || sent.wait());
        true
    }

    // ---- hiding ----

    fn hide(&mut self, by: &str, me: &str, what: &str, hide: bool, yes: bool) -> Result<Reply> {
        let edit = what.starts_with('e').then(|| self.model.parse_label(what)).flatten();
        let target = match edit.filter(|&e| self.model.edit(e).is_some()) {
            Some(e) => Target::Edit(e),
            None => Target::Branch(self.branch_named(what, me)?),
        };
        let name = self.target_name(&target);
        let already = self.hidden_targets().contains(&target);
        if already == hide {
            return say(format!("{name} is {} already", if hide { "hidden" } else { "visible" }));
        }
        let mut taken: BTreeMap<String, Vec<String>> = BTreeMap::new();
        if hide {
            let own = |id: Id| match &target {
                Target::Branch(b) => self.model.edit(id).is_some_and(|(e, _)| e.by.branch == *b),
                Target::Edit(e) => id == *e,
            };
            for id in self.model.would_hide(&target).into_iter().filter(|&id| !own(id)) {
                if let Some((e, _)) = self.model.edit(id) {
                    taken.entry(e.by.branch.clone()).or_default().push(self.model.label(id));
                }
            }
            if !taken.is_empty() && !yes {
                let list = taken.iter().map(|(b, e)| format!("  {b}: {}", e.join(", ")));
                bail!(
                    "this would also hide work that builds on it:\n{}\nRun it again with --yes to go ahead",
                    list.collect::<Vec<_>>().join("\n")
                );
            }
        }
        if let Target::Branch(b) = &target
            && !hide
        {
            self.sync_private(b, None);
        }
        let from = self.model.pos();
        self.model.hide(by, target.clone(), hide)?;
        let mut changed = self.model.changed(&cfork_core::View::Merged, from, self.model.pos());
        changed.sort();
        let mut out = format!(
            "{} {name}; {} changed",
            if hide { "Hid" } else { "Unhid" },
            plural(changed.len(), "file")
        );
        if let Target::Branch(branch) = &target {
            let keys: Vec<String> = self
                .agents
                .values()
                .filter(|a| a.branch == *branch && !a.ended)
                .map(|a| a.key.clone())
                .collect();
            let news = if hide {
                if !keys.is_empty() {
                    self.open_private(branch)?;
                }
                let dir = self.repo.views().join(branch);
                out.push_str(&format!("\nIts agents go on in {}", dir.display()));
                format!(
                    "{by} took your branch out of the shared folder. Go on as before: your tools \
                     now work on a private copy with only your work, {}. Others do not see it.",
                    dir.display()
                )
            } else {
                if self.private.remove(branch).is_some() {
                    let _ = std::fs::remove_dir_all(self.repo.views().join(branch));
                }
                format!(
                    "{by} put your branch back into the shared folder, {}. Work there again.",
                    self.repo.root.display()
                )
            };
            for key in keys {
                let agent = self.agents.get_mut(&key).expect("listed above");
                agent.push(Item::News(news.clone()));
                agent.watch.clear();
                let known: Vec<String> = std::mem::take(&mut agent.knows).into_keys().collect();
                known.iter().for_each(|p| self.mark_known(&key, p));
                self.touch(&key);
            }
        }
        for (branch, edits) in &taken {
            for a in self
                .agents
                .values_mut()
                .filter(|a| a.branch == *branch && a.sub.is_none() && a.live())
            {
                a.push(Item::News(format!(
                    "{by} hid {name}, and with it your edits {} that build on it",
                    edits.join(", ")
                )));
            }
        }
        self.settle(from, BTreeSet::new(), by);
        for c in self.model.clashes() {
            if self.model.event(self.model.pos()).is_some()
                && !hide
                && self.belongs(c.loser, &target)
            {
                out.push_str(&format!("\nclash {} at {}", self.clash_id(c.loser), self.place(&c)));
            }
        }
        say(out)
    }

    fn belongs(&self, id: Id, target: &Target) -> bool {
        match target {
            Target::Branch(b) => self.model.edit(id).is_some_and(|(e, _)| e.by.branch == *b),
            Target::Edit(e) => id == *e,
        }
    }

    pub fn hidden_targets(&self) -> BTreeSet<Target> {
        let mut out = BTreeSet::new();
        for pos in 1..=self.model.pos() {
            match self.model.event(pos) {
                Some((Event::Hide { target, .. }, _)) => {
                    out.insert(target.clone());
                }
                Some((Event::Unhide { target, .. }, _)) => {
                    out.remove(target);
                }
                _ => {}
            }
        }
        out
    }

    fn yield_(&mut self, by: &str, me: &str, clash: &str) -> Result<Reply> {
        let loser = self.model.parse_label(clash);
        let open = self.model.clashes();
        let found = open.iter().find(|c| Some(c.loser) == loser);
        let Some(c) = found else {
            let ids: Vec<String> = open.iter().map(|c| self.clash_id(c.loser)).collect();
            bail!(
                "no open clash \"{clash}\"; open: {}",
                if ids.is_empty() { "none".into() } else { ids.join(", ") }
            );
        };
        let owner = self.model.edit(c.loser).map(|(e, _)| e.by.branch.clone()).unwrap_or_default();
        if owner != me && me != self.human {
            bail!("{clash} is for {owner} to settle; tell them with `cfork tell {owner} \"...\"`");
        }
        let (from, place) = (self.model.pos(), self.place(c));
        self.model.yield_clash(by, c.loser)?;
        self.settle(from, BTreeSet::new(), by);
        say(format!("Settled: {place} keeps what is in the file."))
    }

    fn try_hidden(&mut self, caller: Option<&str>, by: &str, name: Option<&str>) -> Result<Reply> {
        let mut taken: BTreeSet<String> = self.model.branches().cloned().collect();
        taken.extend(self.agents.values().map(|a| a.branch.clone()));
        let name = name.and_then(util::slug);
        let name = match (name, caller) {
            (Some(n), _) => n,
            (None, Some(key)) => format!("{}-try", self.agents[key].branch),
            (None, None) => "try".into(),
        };
        let name = util::unique(&name, &taken);
        let from = self.model.pos();
        self.model.hide(by, Target::Branch(name.clone()), true)?;
        self.settle(from, BTreeSet::new(), by);
        let Some(key) = caller else {
            return Ok(Reply {
                text: format!("Start the agent for it with:\n  CFORK_BRANCH={name} claude"),
                data: json!({ "branch": name }),
            });
        };
        let agent = self.agents.get_mut(key).expect("caller exists");
        let before = std::mem::replace(&mut agent.branch, name.clone());
        if agent.sub.is_none() {
            agent.name = name.clone();
        }
        agent.named = true;
        agent.watch.clear();
        let known: Vec<String> = std::mem::take(&mut agent.knows).into_keys().collect();
        known.iter().for_each(|p| self.mark_known(key, p));
        self.touch(key);
        self.open_private(&name)?;
        let left = self.model.unlanded(&before).len();
        let note = if left > 0 {
            format!(" What you did so far stays in {before} and is not in the copy.")
        } else {
            String::new()
        };
        Ok(Reply {
            text: format!(
                "You now work on the hidden branch {name}: your tools use a private copy, {}, that no \
                 one else sees. `cfork unhide {name}` brings the work into the shared folder.{note}",
                self.repo.views().join(&name).display()
            ),
            data: json!({ "branch": name }),
        })
    }

    // ---- leaving ----

    /// Writes out what the folder does not show, before the log is put aside.
    fn eject(&mut self, to: &str) -> Result<Reply> {
        let dir = Path::new(to);
        std::fs::create_dir_all(dir)?;
        let mut kept = Vec::new();
        let branches: Vec<String> = self.model.branches().cloned().collect();
        for branch in branches.iter().filter(|b| self.model.is_hidden(b)) {
            let patch = self.diff(&self.model.landed_at(), &self.model.branch_at(branch));
            if !patch.is_empty() {
                let file = dir.join(format!("hidden-{branch}.patch"));
                std::fs::write(&file, patch)?;
                kept.push(format!("{}: the hidden branch {branch}", file.display()));
            }
        }
        for c in self.model.clashes() {
            let id = self.clash_id(c.loser);
            let path = self.model.path_of_edit(c.loser);
            if let Some(bytes) = self.model.as_written(c.loser) {
                let file = dir.join(format!("{id}-{}", path.replace('/', "_")));
                std::fs::write(&file, bytes)?;
                kept.push(format!(
                    "{}: {path} as the losing side of clash {id} wrote it",
                    file.display()
                ));
            }
        }
        let text = if kept.is_empty() { String::new() } else { kept.join("\n") };
        Ok(Reply { text, data: json!({ "kept": kept.len() }) })
    }

    fn doctor(&mut self) -> Result<Reply> {
        let mut out = Vec::new();
        let merged = self.model.merged();
        let files = self.model.files(&merged);
        let wrong: Vec<&String> = files
            .iter()
            .filter(|(p, f)| {
                let disk = std::fs::read(self.repo.root.join(p)).ok();
                disk.map(|d| util::hash(&d)) != Some(self.model.hash(&merged, p, **f))
            })
            .map(|(p, _)| p)
            .collect();
        out.extend(self.agents.values().filter_map(Agent::hook_warning));
        out.extend(self.silence.warning.clone());
        out.push(format!("ok    log: {} events, checksums good", merged.pos));
        match self.model.audit() {
            Ok(()) => out.push("ok    a replay gives the same files".into()),
            Err(e) => out.push(format!("BAD   {e:#}")),
        }
        if wrong.is_empty() {
            out.push(format!(
                "ok    {} on disk as in the merged view",
                plural(files.len(), "file")
            ));
        } else {
            let list = wrong.iter().take(5).map(|p| p.as_str()).collect::<Vec<_>>().join(", ");
            out.push(format!("BAD   on disk unlike the merged view: {list}"));
        }
        let recovered = self.repo.state().join("recovered");
        if recovered.exists() {
            out.push(format!("note  bytes of unclear origin were kept in {}", recovered.display()));
        }
        let count = |how: &str| {
            let all = (1..=merged.pos).filter_map(|p| self.model.edit(p));
            all.filter(|(_, m)| m.how == how).count()
        };
        let unsure = (1..=merged.pos)
            .filter_map(|p| self.model.edit(p))
            .filter(|(e, _)| e.by.branch == UNATTRIBUTED)
            .count();
        out.push(format!(
            "note  edits by tool {}, recovered {}, by shell {}, found on disk {}, unattributed {unsure}",
            count("edit") + count("write") + count("multiedit") + count("patch") + count("mcp"),
            count("recovered"),
            count("shell"),
            count("disk"),
        ));
        say(out.join("\n"))
    }

    // ---- MCP ----

    fn read(&mut self, key: &str, args: &Value) -> Result<String> {
        let path = args["path"].as_str().context("path is missing")?;
        let path = self.tree.relative(&self.repo.root.join(path)).context("outside the project")?;
        self.sync_paths(&BTreeSet::from([path.clone()]));
        let at = self.model.home(&self.agents[key].branch);
        let Some(bytes) = self.model.content(&at, &path) else {
            let text = std::fs::read_to_string(self.repo.root.join(&path));
            return text.map_err(|e| anyhow!("{path}: {e}"));
        };
        let text = String::from_utf8(bytes).map_err(|_| anyhow!("{path} is binary"))?;
        let from = args["offset"].as_u64().unwrap_or(1).max(1) as usize;
        let count = args["limit"].as_u64().unwrap_or(2000) as usize;
        let total = text.split('\n').count();
        let lines = text.split('\n').enumerate().skip(from - 1).take(count);
        let shown: String = lines.map(|(i, l)| format!("{}\t{l}\n", i + 1)).collect();
        self.after_read(key, &path, Copy { at, text }, from == 1 && count >= total);
        self.presence(key, &path);
        Ok(shown)
    }

    fn write(&mut self, key: &str, name: &str, args: &Value) -> Result<String> {
        let path = args["path"].as_str().context("path is missing")?;
        let path = self.tree.relative(&self.repo.root.join(path)).context("outside the project")?;
        if self.tree.ignored(&path) {
            bail!(
                "{path} is ignored by Git, so Clusterfork does not manage it; use your own tools"
            );
        }
        let call = args["call"].as_str().unwrap_or_default();
        if self.model.has_call(call) {
            return Ok(format!("{path} already recorded"));
        }
        self.sync_paths(&BTreeSet::from([path.clone()]));
        let (name_, branch) = (self.agents[key].name.clone(), self.agents[key].branch.clone());
        let home = self.model.home(&branch);
        let current = self.model.content(&home, &path);
        if name == "edit"
            && let Some(new) = current.as_ref().and_then(|c| apply_tool("Edit", args, c))
        {
            let from = self.model.pos();
            let meta = Meta { how: "mcp".into(), call: Some(call.into()), ..Meta::default() };
            let change = Change::Write { path: &path, bytes: &new, exec: None };
            let by = model::agent(&name_, &branch);
            let done = self.apply(Some(key), &by, change, Some(&home), meta)?;
            self.after_write(Some(key), &path, &done, Some(("Edit", args)));
            self.settle(from, BTreeSet::from([path.clone()]), "");
            self.presence(key, &path);
            return Ok(format!("{path} edited"));
        }
        let tool = if name == "edit" { "Edit" } else { "Write" };
        match self.apply_to_copy(key, &path, tool, args, call, "mcp") {
            Some(true) => {
                Ok(format!("{path} was changed, but clashes with another change; see below"))
            }
            Some(false) => {
                Ok(format!("{path} {}", if name == "edit" { "edited" } else { "written" }))
            }
            None => bail!(
                "old_string was not found exactly once in {path}, neither now nor in the version you read"
            ),
        }
    }
}

pub fn patch(path: &str, a: Option<&[u8]>, b: Option<&[u8]>) -> String {
    let (old, new) = (
        a.map_or("/dev/null".into(), |_| format!("a/{path}")),
        b.map_or("/dev/null".into(), |_| format!("b/{path}")),
    );
    let (a, b) = (a.unwrap_or_default(), b.unwrap_or_default());
    let mut out = format!("diff --git a/{path} b/{path}\n");
    if old == "/dev/null" {
        out.push_str("new file mode 100644\n");
    }
    if new == "/dev/null" {
        out.push_str("deleted file mode 100644\n");
    }
    if a.contains(&0) || b.contains(&0) {
        out.push_str("Binary files differ\n");
        return out;
    }
    let (a, b) = (String::from_utf8_lossy(a), String::from_utf8_lossy(b));
    let diff = similar::TextDiff::from_lines(a.as_ref(), b.as_ref());
    out.push_str(&diff.unified_diff().context_radius(3).header(&old, &new).to_string());
    out
}
