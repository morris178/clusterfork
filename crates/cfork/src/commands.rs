//! What the command line and the MCP server ask of the daemon.

use crate::agents::{Agent, Copy, Harness, Hooks, Item};
use crate::core::{Core, UNATTRIBUTED, apply_tool};
use crate::measure::Measure;
use crate::model::{self, Change};
use crate::shell::{self, Shell};
use crate::store::{Entry, Meta};
use crate::tree::Tree;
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

/// Whose these commands are. `ls` is in the command line of a longer command, too, so the longest
/// of them counts.
fn agents(fits: &[&Shell]) -> Vec<String> {
    let length = |s: &Shell| shell::letters(&s.command).len();
    let longest = fits.iter().map(|s| length(s)).max();
    let fits = fits.iter().filter(|s| Some(length(s)) == longest);
    fits.map(|s| s.agent.clone()).collect::<BTreeSet<_>>().into_iter().collect()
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
                "it is not clear which agent of this session runs this, so nothing was done: the \
                 shell that started it has ended, or several run the same at the same time. Run \
                 `cfork` itself as your command. If it has to be a script, start it without \
                 `&` or `nohup`; `run_in_background` is fine."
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
                let branches = self.group_named(text("branch"), &me, args)?;
                say(self.diff(&self.model.landed_at(), &self.group_at(&branches)))
            }
            "hide" | "unhide" => self.hide(&author, &me, args, name == "hide"),
            "yield" => self.yield_(&author, &me, text("clash")),
            "try" => self.try_hidden(caller.as_deref(), &author, args["name"].as_str()),
            "copy" => self.copy_named(args, &me, &author),
            "land_prepare" => self.land_prepare(args, &me),
            "land_finish" => self.land_finish(args, &author),
            "land_after" => self.land_after(args, &me, caller, &author),
            "land_cancel" => self.land_cancel(args, &me),
            "land_waited" => self.land_waited(text("waited")),
            "land_failed" => self.land_failed(args),
            "check_prepare" => self.check_prepare(args, &me),
            "whose" => self.whose(args, &me),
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
                let agent = &self.agents[&key];
                if !agent.introduced
                    && agent.sub.is_none()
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

    /// The agents that may run this command: none if that is the session itself, and more than one
    /// if it can't be told.
    fn by_shell(&self, sessions: &[&str], env: &Value) -> Vec<String> {
        let claude = env["CLAUDE_CODE_SESSION_ID"].as_str().unwrap_or_default();
        let Some(lines) = env["shells"].as_array().filter(|_| sessions.contains(&claude)) else {
            return vec![];
        };
        let lines: Vec<&str> = lines.iter().filter_map(Value::as_str).collect();
        let sub = |id: &str| {
            let key = format!("{claude}/{id}");
            self.agents.contains_key(&key).then_some(key)
        };
        if sessions.len() > 1 {
            // One has started the other in its shell. It is the one whose shell is nearest.
            let signed = |l: &str| shell::signer(l).and_then(sub).is_some();
            let mut near =
                lines.iter().take_while(|l| !signed(l)).map(|l| self.running(l, sessions));
            let near = near.find(|fits| !fits.is_empty()).unwrap_or_default();
            let other = |s: &&Shell| self.agents[&s.agent].session != claude;
            if near.iter().any(other) || near.is_empty() && !lines.iter().any(|l| signed(l)) {
                return agents(&near);
            }
        }
        // Of another session if an agent has started a second Claude Code without our hooks.
        let told = env["CFORK_AGENT"].as_str();
        let told = told.and_then(|t| t.strip_prefix(claude)?.strip_prefix('/'));
        let signer = match told {
            Some(id) => sub(id),
            None => lines.iter().find_map(|l| sub(shell::signer(l)?)),
        };
        if let Some(key) = signer {
            return vec![key];
        }
        let whole = env["shells_whole"] == true;
        if whole && lines.is_empty() {
            // Started by Claude Code itself, without a shell.
            return vec![];
        }
        let outer = lines.last().filter(|_| whole);
        self.without_signature(claude, outer.copied(), told.is_some())
    }

    /// The same for a command without a signature, or whose signature is lost. `outer` is the
    /// shell of the harness that it runs in, if that is still there. `sure` is whether it never
    /// had one.
    fn without_signature(&self, session: &str, outer: Option<&str>, sure: bool) -> Vec<String> {
        let shells = self.shells.iter().filter(|s| self.is_of(s, &[session]));
        let shells = shells.filter(|s| shell::may_call(&s.command));
        // It is none of the commands that have one, unless a hook of the person's takes them off.
        let unsigned = |s: &&Shell| self.rewritten || !s.signed;
        let keys = |shells: Vec<&Shell>| shells.iter().map(|s| s.agent.clone()).collect();
        let mut may: BTreeSet<String> = if let Some(outer) = outer {
            // This line has the whole command. A script that it runs may be one that another
            // agent runs at the same time.
            let given = |s: &&Shell| shell::is_given(outer, &s.command);
            let fits: Vec<&Shell> = shells.filter(|s| shell::runs(outer, &s.command)).collect();
            let own: Vec<&Shell> = fits.iter().copied().filter(unsigned).collect();
            if own.iter().any(given) {
                return agents(&own);
            }
            // Commands in a private directory are not among these, but they begin with its path.
            let is_in = |t: &Tree| t.root.to_str().is_some_and(|root| outer.contains(root));
            let hidden = self.private.iter().filter(|(_, tree)| is_in(tree));
            if let Some((branch, _)) = hidden.max_by_key(|(_, tree)| tree.root.as_os_str().len()) {
                let of = |a: &&Agent| a.session == session && a.branch == *branch;
                return self.agents.values().find(of).map(|a| a.key.clone()).into_iter().collect();
            }
            // Such a hook makes another command of it, in which the first one can still be seen.
            if self.rewritten && !fits.is_empty() {
                return agents(&fits);
            }
            keys(fits)
        } else if sure && !self.rewritten {
            keys(shells.filter(unsigned).collect())
        } else {
            let all = self.agents.values().filter(|a| a.session == session);
            all.map(|a| a.key.clone()).collect()
        };
        may.insert(session.into());
        if may.len() > 1 { may.into_iter().collect() } else { vec![] }
    }

    /// The commands of these sessions that a process with this command line may belong to.
    fn running(&self, line: &str, sessions: &[&str]) -> Vec<&Shell> {
        let fits = |s: &&Shell| self.is_of(s, sessions) && shell::runs(line, &s.command);
        self.shells.iter().filter(fits).collect()
    }

    fn is_of(&self, shell: &Shell, sessions: &[&str]) -> bool {
        self.agents.get(&shell.agent).is_some_and(|a| sessions.contains(&&a.session[..]))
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
        // "helper-2" in the caller's own group, or the only one of that name.
        let ends = |b: &&&String| b.strip_suffix(text).is_some_and(|rest| rest.ends_with('/'));
        let found: Vec<&&String> = all.iter().filter(ends).collect();
        let near = found.iter().find(|b| model::lead_of(b) == model::lead_of(me));
        if let Some(one) = near.or(found.first().filter(|_| found.len() == 1)) {
            return Ok(one.to_string());
        }
        // Part of a name means the agent, not one of its subagents.
        let fits: Vec<&&String> = all.iter().filter(|b| b.contains(text)).collect();
        let leads = || fits.iter().filter(|b| !b.contains('/')).collect::<Vec<_>>();
        match (&fits[..], &leads()[..]) {
            ([one], _) => Ok(one.to_string()),
            (_, [one]) => Ok(one.to_string()),
            _ => {
                let names = all.iter().map(|b| b.as_str()).collect::<Vec<_>>().join(", ");
                bail!("no single branch fits \"{text}\"; there are: {names}")
            }
        }
    }

    /// The same, with the branches of all its subagents if that was asked for.
    pub fn group_named(&self, text: &str, me: &str, args: &Value) -> Result<BTreeSet<String>> {
        let one = self.branch_named(text, me)?;
        let mut all = BTreeSet::new();
        if args["group"] == true {
            let names = self.model.branches().chain(self.agents.values().map(|a| &a.branch));
            all.extend(names.filter(|b| model::is_below(b, &one)).cloned());
        }
        all.insert(one);
        Ok(all)
    }

    /// The latest commit plus the work of these and what it builds on.
    pub fn group_at(&self, branches: &BTreeSet<String>) -> At {
        let own = branches.iter().flat_map(|b| self.model.unlanded(b)).collect();
        let set = self.model.land_set_of(own);
        At::set(self.model.landed.iter().copied().chain(set), self.model.pos())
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
        // Subagents right below whoever started them, not below "shop-2".
        let mut branches: Vec<String> = branches.into_iter().collect();
        branches.sort_by(|a, b| a.split('/').cmp(b.split('/')));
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
            let agent = self.agents.values().filter(|a| a.branch == branch);
            let agent = agent.max_by_key(|a| (a.sub.is_none(), a.last));
            let state = match agent {
                Some(a) if a.busy() => "working",
                Some(a) if !a.ended => "idle",
                Some(_) => "ended",
                None => "",
            };
            if edits.is_empty() && matches!(state, "ended" | "") && !hidden {
                continue;
            }
            let lead = model::lead_of(&branch);
            rows.push(json!({
                "branch": branch,
                "started_by": (lead != branch).then_some(lead),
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
                let state = match r["state"].as_str().unwrap_or_default() {
                    "ended" if r["started_by"].is_string() => "finished",
                    state => state,
                };
                notes.push(format!("{state}, {}", ago(last)));
            }
            if let Some(doing) = r["doing"].as_str().filter(|d| !d.is_empty()) {
                notes.push(format!("\"{doing}\""));
            }
            out.push_str(&format!("  ({})\n", notes.join("; ")));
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
            what.filter(|_| path.is_none()).map(|w| self.branch_named(w, me)).transpose()?;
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
            let branch = self.branch_named(to, from)?;
            let of = |a: &&Agent| a.branch == branch;
            // A session that has ended may still be reached.
            let found = self.agents.values().filter(of);
            let found = found.max_by_key(|a| (a.sub.is_none(), a.live(), a.last));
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
        // A subagent has no thread of its own.
        let agent = self.agents.get(key).filter(|a| a.idle && a.sub.is_none());
        let Some(agent) = agent else { return false };
        let mut command = match (&agent.thread, &agent.t3, &agent.codex) {
            (Some(thread), Some(t3), _) => {
                let mut c = std::process::Command::new(t3);
                c.args(["thread", "send", thread, text]);
                c
            }
            // An open session looks into its queue every few seconds. In T3 Code that would be a
            // turn T3 Code knows nothing of.
            (None, None, Some(codex)) if !agent.ended => {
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

    fn hide(&mut self, by: &str, me: &str, args: &Value, hide: bool) -> Result<Reply> {
        let what = args["what"].as_str().unwrap_or_default();
        let edit = what.starts_with('e').then(|| self.model.parse_label(what)).flatten();
        let mut targets: Vec<Target> = match edit.filter(|&e| self.model.edit(e).is_some()) {
            Some(e) => vec![Target::Edit(e)],
            None => self.group_named(what, me, args)?.into_iter().map(Target::Branch).collect(),
        };
        let names = |targets: &[Target]| {
            targets.iter().map(|t| self.target_name(t)).collect::<Vec<_>>().join(" and ")
        };
        let name = names(&targets);
        let hidden = self.hidden_targets();
        targets.retain(|t| hidden.contains(t) != hide);
        if targets.is_empty() {
            return say(format!("{name} is {} already", if hide { "hidden" } else { "visible" }));
        }
        let name = names(&targets);
        let mut taken: BTreeMap<String, BTreeSet<Id>> = BTreeMap::new();
        if hide {
            for id in targets.iter().flat_map(|t| self.model.would_hide(t)) {
                if !targets.iter().any(|t| self.belongs(id, t))
                    && let Some((e, _)) = self.model.edit(id)
                {
                    taken.entry(e.by.branch.clone()).or_default().insert(id);
                }
            }
        }
        let labels = |edits: &BTreeSet<Id>| {
            edits.iter().map(|&e| self.model.label(e)).collect::<Vec<_>>().join(", ")
        };
        let taken: Vec<(String, String)> =
            taken.into_iter().map(|(b, edits)| (b, labels(&edits))).collect();
        if !taken.is_empty() && args["yes"] != true {
            let list = taken.iter().map(|(b, e)| format!("  {b}: {e}"));
            bail!(
                "this would also hide work that builds on it:\n{}\nRun it again with --yes to go ahead",
                list.collect::<Vec<_>>().join("\n")
            );
        }
        for target in &targets {
            if let Target::Branch(b) = target
                && !hide
            {
                self.sync_private(b, None);
            }
        }
        let from = self.model.pos();
        for target in &targets {
            self.model.hide(by, target.clone(), hide)?;
        }
        let mut changed = self.model.changed(&cfork_core::View::Merged, from, self.model.pos());
        changed.sort();
        let mut out = format!(
            "{} {name}; {} changed",
            if hide { "Hid" } else { "Unhid" },
            plural(changed.len(), "file")
        );
        for target in &targets {
            if let Target::Branch(branch) = target {
                out.push_str(&self.move_agents(by, branch, hide)?);
            }
        }
        for (branch, edits) in &taken {
            if let Some(key) = self.answers_for(branch)
                && let Some(agent) = self.agents.get_mut(&key)
            {
                let of = if agent.branch == *branch { "your" } else { &format!("{branch}'s") };
                agent.push(Item::News(format!(
                    "{by} hid {name}, and with it {of} edits {edits} that build on it"
                )));
                self.touch(&key);
            }
        }
        self.settle(from, BTreeSet::new(), by);
        for c in self.model.clashes() {
            if self.model.event(self.model.pos()).is_some()
                && !hide
                && targets.iter().any(|t| self.belongs(c.loser, t))
            {
                out.push_str(&format!("\nclash {} at {}", self.clash_id(c.loser), self.place(&c)));
            }
        }
        say(out)
    }

    /// Between the folder that everybody shares and a private copy: the agents of a branch that
    /// was hidden or is shown again. Returns what whoever did that should know.
    fn move_agents(&mut self, by: &str, branch: &str, hide: bool) -> Result<String> {
        let of = self.agents.values().filter(|a| a.branch == branch && !a.ended);
        let keys: Vec<String> = of.map(|a| a.key.clone()).collect();
        let dir = self.private_dir(branch);
        let (news, said) = if hide {
            if !keys.is_empty() {
                self.open_private(branch)?;
            }
            let news = format!(
                "{by} took your branch out of the shared folder. Go on as before: your tools \
                 now work on a private copy with only your work, {}. Others do not see it.",
                dir.display()
            );
            (news, format!("\nIts agents go on in {}", dir.display()))
        } else {
            if self.private.remove(branch).is_some() {
                let _ = std::fs::remove_dir_all(&dir);
            }
            let news = format!(
                "{by} put your branch back into the shared folder, {}. Work there again.",
                self.repo.root.display()
            );
            (news, String::new())
        };
        for key in keys {
            let agent = self.agents.get_mut(&key).expect("listed above");
            agent.push(Item::News(news.clone()));
            agent.watch.clear();
            let known: Vec<String> = std::mem::take(&mut agent.knows).into_keys().collect();
            known.iter().for_each(|p| self.mark_known(&key, p));
            self.touch(&key);
        }
        Ok(said)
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
        if owner != me && !model::is_below(&owner, me) && me != self.human {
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
        agent.name = name.clone();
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
                self.private_dir(&name).display()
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
                let file = dir.join(format!("hidden-{}.patch", branch.replace('/', "-")));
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
