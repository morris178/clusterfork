//! The daemon's side of the hooks of Claude Code and Codex. What only Codex does is in `codex.rs`.
//!
//! What was found out by trying (Claude Code 2.1.347), and what follows from it:
//! - Edit works on a file that changed since it was read if `old_string` still matches, and then
//!   tells the model to read the file again. The hook can take that advice back, by returning the
//!   same output with `staleRecovered` off, and gives the changed lines instead.
//! - If `old_string` no longer matches, or for Write on any changed file, the tool refuses before
//!   PreToolUse runs and no PostToolUse or PostToolUseFailure follows. Only PostToolBatch reports
//!   it, with the full input. There the edit is applied to the copy the model had read.
//! - Nothing in a subagent's shell names the subagent, so its commands are signed. An assignment
//!   in front would break permission rules; a comment after the command does not, neither for
//!   `allow` nor for `deny`, and the rules Claude Code offers to add come without it. Only the
//!   question to the person shows it.
//! - What a SessionStart hook writes to `CLAUDE_ENV_FILE` runs in front of every command of the
//!   session, also in subagents. The rules don't see it. No hook that comes later in an ordinary
//!   session can do this, but such a session does run hooks that were added to its settings.
//! - If two hooks change a command, both have seen the original, and the one that ends last gets
//!   its way. PostToolUse has what was run in the end.
//! - SubagentStop can hold a subagent once. Its last message is its report to the main agent, so
//!   it is asked to give the report again.

use crate::agents::{Agent, Codex, Copy, Harness, Hooks, Item, Pending};
use crate::core::{Core, apply_tool, same_text};
use crate::kinds;
use crate::measure::Measure;
use crate::model::{self, Change};
use crate::relay::{self, CFORK, cfork};
use crate::running::Running;
use crate::shell::{self, Shell};
use crate::store::Meta;
use crate::util;
use cfork_core::{At, Clash, Id};
use serde_json::{Value, json};
use std::collections::BTreeSet;
use std::path::{Path, PathBuf};

pub const EDITS: &[&str] = &["Edit", "Write", "MultiEdit", "NotebookEdit"];

impl Core {
    /// Returns what the hook should print, or null.
    pub fn hook(&mut self, input: &Value, env: &Value) -> Value {
        // What we have added to a command is no concern of whatever looks at it here.
        if let Some(command) = input["tool_input"]["command"].as_str() {
            if let Some((command, _)) = shell::signed(command) {
                let mut input = input.clone();
                input["tool_input"]["command"] = command.into();
                return self.hook_unsigned(&input, env);
            }
            self.see_rewritten(input, command);
        }
        self.hook_unsigned(input, env)
    }

    /// A command that was run as something else than what we left it as: the person has a hook
    /// that changes commands, too. From now on a missing signature means nothing, and commands of
    /// that kind are left to that hook.
    fn see_rewritten(&mut self, input: &Value, ran: &str) {
        let after = input["hook_event_name"].as_str().is_some_and(|e| e.starts_with("PostToolUse"));
        let call = input["tool_use_id"].as_str().unwrap_or_default();
        let Some(shell) = self.shells.iter_mut().find(|s| after && s.call == call) else { return };
        let Some(agent) = self.agents.get(&shell.agent) else { return };
        let before = shell.given.clone().unwrap_or_else(|| shell.command.clone());
        if agent.harness != Harness::Claude || !shell.signed && before == ran {
            return;
        }
        let session = agent.session.clone();
        (shell.signed, shell.given) = (false, Some(ran.into()));
        let Some(main) = self.agents.get_mut(&session) else { return };
        main.rewrites.programs.extend(shell::main_program(&before));
        if let Some((front, back)) = ran.split_once(&before) {
            main.rewrites.around.insert((front.into(), back.into()));
        }
        self.touch(&session);
    }

    fn hook_unsigned(&mut self, input: &Value, env: &Value) -> Value {
        let event = input["hook_event_name"].as_str().unwrap_or_default().to_string();
        let Some(key) = self.identify(input, env, &event) else { return Value::Null };
        let tool = input["tool_name"].as_str().unwrap_or_default();
        if !tool.is_empty() {
            self.agents.get_mut(&key).expect("identified").acted = true;
        }
        let output = match event.as_str() {
            "SessionStart" => {
                let agent = self.agents.get_mut(&key).expect("identified");
                let same = agent.passed_on && input["source"] == "compact";
                agent.passed_on = same || env["CFORK_PASSED_ON"] == true;
                // After a compaction the model no longer has the files it read in front of it.
                if matches!(input["source"].as_str(), Some("compact" | "clear")) {
                    let agent = self.agents.get_mut(&key).expect("identified");
                    let paths: Vec<String> = std::mem::take(&mut agent.knows).into_keys().collect();
                    agent.watch.clear();
                    paths.iter().for_each(|p| self.mark_known(&key, p));
                }
                Value::Null
            }
            "UserPromptSubmit" => {
                self.all_done(&key);
                let agent = self.agents.get_mut(&key).expect("identified");
                agent.idle = false;
                let first = !std::mem::replace(&mut agent.introduced, true);
                let id = env["CFORK_PROMPT_ID"].as_str();
                if first {
                    agent.first_prompt = id.map(String::from);
                }
                let retry = id.is_some() && agent.first_prompt.as_deref() == id;
                if first {
                    self.want_title(&key, input["prompt"].as_str().unwrap_or_default());
                }
                self.want_thread(&key, input["prompt"].as_str().unwrap_or_default());
                let hello = if first || retry { self.introduction(&key) } else { None };
                let news = self.deliver(&key);
                context(&event, [hello, news].into_iter().flatten().collect::<Vec<_>>())
            }
            "PreToolUse" => self.before_tool(&key, tool, input, env),
            "PostToolUse" if self.is_codex(&key) => {
                // No event for a whole group of calls, so every one brings what is new.
                let old = match tool {
                    "apply_patch" => self.after_patch(&key, input),
                    _ => {
                        self.after_tool(&key, tool, input, false);
                        BTreeSet::new()
                    }
                };
                let hello = self.hello(&key);
                let news = self.deliver_after(&key, None, &old);
                context(&event, [hello, news].into_iter().flatten().collect())
            }
            "PostToolUse" | "PostToolUseFailure" => {
                let mut out = self.after_tool(&key, tool, input, event == "PostToolUseFailure");
                let agent = self.agents.get_mut(&key).expect("identified");
                agent.unbatched += 1;
                if agent.unbatched > 20 {
                    // No batch events here, so this is the place for notes.
                    let sub = self.agents[&key].sub.is_some();
                    let hello = if sub { self.hello(&key) } else { None };
                    let news: Vec<String> =
                        [hello, self.deliver(&key)].into_iter().flatten().collect();
                    if !news.is_empty() {
                        out["additionalContext"] = news.join("\n").into();
                    }
                }
                if out.is_null() {
                    Value::Null
                } else {
                    out["hookEventName"] = event.clone().into();
                    json!({ "hookSpecificOutput": out })
                }
            }
            "PostToolBatch" => {
                self.agents.get_mut(&key).expect("identified").unbatched = 0;
                let (first, whole) = self.recover_refused(&key, &input["tool_calls"]);
                let sub = self.agents[&key].sub.is_some();
                let hello = if sub { self.hello(&key) } else { None };
                let news = self.deliver_after(&key, first, &whole);
                context(&event, [hello, news].into_iter().flatten().collect())
            }
            "Stop" | "SubagentStop" => self.before_stop(&key, input),
            "SessionEnd" => {
                self.sync();
                let session = input["session_id"].as_str().unwrap_or_default();
                let mut gone: Vec<String> = Vec::new();
                for a in self.agents.values_mut().filter(|a| a.session == session) {
                    (a.ended, a.idle) = (true, true);
                    gone.push(a.key.clone());
                }
                gone.iter().for_each(|k| self.touch(k));
                self.shells.retain(|s| !gone.contains(&s.agent));
                Value::Null
            }
            _ => Value::Null,
        };
        self.touch(&key);
        let said = &output["hookSpecificOutput"];
        let said = said["additionalContext"].as_str().or(said["permissionDecisionReason"].as_str());
        if let Some(said) = said.or(output["reason"].as_str()) {
            // The harness does not show these to anybody but the agent.
            eprintln!("to {} on {event}: {said}", self.agents[&key].name);
        }
        output
    }

    /// A hook call that came while no daemon was there. Nobody waits for an answer any more, so
    /// notes stay where they are.
    pub fn missed(&mut self, input: &Value, env: &Value) {
        let event = input["hook_event_name"].as_str().unwrap_or_default();
        if event.starts_with("PostToolUse") || event == "SessionEnd" {
            self.hook(input, env);
            return;
        }
        let Some(key) = self.identify(input, env, event) else { return };
        if event == "PostToolBatch" {
            let (first, _) = self.recover_refused(&key, &input["tool_calls"]);
            if let Some(first) = first {
                self.agents.get_mut(&key).expect("identified").push(Item::News(first));
            }
        } else if matches!(event, "Stop" | "SubagentStop") {
            self.has_stopped(&key);
        }
        self.touch(&key);
    }

    // ---- who ----

    /// The name of the agent a hook call came from.
    pub fn name_of(&self, input: &Value) -> String {
        let session = input["session_id"].as_str().unwrap_or_default();
        let sub = input["agent_id"].as_str().map(|s| format!("{session}/{s}"));
        let agent = sub.and_then(|s| self.agents.get(&s)).or_else(|| self.agents.get(session));
        agent.map_or_else(String::new, |a| a.name.clone())
    }

    /// Sets a session aside that keeps no transcript and has done nothing yet. After a turn T3
    /// Code has such a one draft the user's next message (`thread/sample` of Codex, which is a
    /// fork of the thread). It is no agent: it needs no name, and a note would end up in the
    /// draft. `codex exec --ephemeral` looks the same until it uses a tool.
    fn set_aside(&mut self, session: &str, input: &Value, env: &Value) -> bool {
        let acts = input["tool_name"].is_string() || input["agent_id"].is_string();
        let traceless = input.get("transcript_path").is_some_and(Value::is_null);
        if env["CFORK_HARNESS"] != "codex"
            || !traceless
            || acts
            || self.agents.contains_key(session)
        {
            return false;
        }
        if let Some(prompt) = input["prompt"].as_str() {
            self.aside.retain(|(s, _)| s != session);
            self.aside.push((session.into(), prompt.into()));
            let more = self.aside.len().saturating_sub(64);
            self.aside.drain(..more);
        } else if input["hook_event_name"] == "SessionEnd" {
            self.aside.retain(|(s, _)| s != session);
        }
        true
    }

    /// The agent behind a hook or command, registered if new.
    fn identify(&mut self, input: &Value, env: &Value, event: &str) -> Option<String> {
        let session = input["session_id"].as_str()?;
        let sub = input["agent_id"].as_str();
        let now = util::now_ms();
        if self.set_aside(session, input, env) {
            return None;
        }
        let before = self.aside.iter().position(|(s, _)| s == session);
        let before = before.map(|i| self.aside.remove(i).1);
        if event == "UserPromptSubmit"
            || event == "SessionStart"
            || !self.agents.contains_key(session)
        {
            let prompt = input["prompt"].as_str().or(before.as_deref());
            self.meet(session, env, prompt);
        }
        // Even a subagent hook proves that the session has hooks here.
        self.agents.get_mut(session)?.hooks = Hooks::Seen;
        self.touch(session);
        let key = match sub {
            None => session.to_string(),
            Some(sub) => {
                self.subagent_key(session, sub, input["agent_type"].as_str().unwrap_or("helper"))?
            }
        };
        let agent = self.agents.get_mut(&key)?;
        agent.last = now;
        let back = event != "SessionEnd" && std::mem::replace(&mut agent.ended, false);
        if event == "SessionEnd" {
            agent.ended = true;
        }
        if !matches!(event, "Stop" | "SessionStart" | "SubagentStop" | "SessionEnd") {
            agent.idle = false;
        }
        if back && sub.is_some() {
            // Whoever started it has something more for it. It still knows the files as they were.
            agent.watch.extend(agent.knows.keys().cloned());
            agent.since = now;
        }
        Some(key)
    }

    pub fn subagent_key(&mut self, session: &str, sub: &str, kind: &str) -> Option<String> {
        let key = format!("{session}/{sub}");
        if !self.agents.contains_key(&key) {
            let lead = self.agents.get(session)?.clone();
            let plain = matches!(kind, "general-purpose" | "default");
            let kind = if plain { "helper" } else { kind };
            let kind = util::slug(kind).unwrap_or_else(|| "helper".into());
            let mut taken = self.taken();
            taken.extend(self.agents.values().map(|a| a.name.clone()));
            let name = util::unique(&format!("{}/{kind}", lead.branch), &taken);
            // In a private copy there is one branch. There it works with whoever started
            // it, or it would not see what it is to go on with.
            let hidden = self.model.is_hidden(&lead.branch);
            let agent = Agent {
                key: key.clone(),
                sub: Some(sub.into()),
                branch: if hidden { lead.branch.clone() } else { name.clone() },
                name,
                introduced: false,
                since: util::now_ms(),
                idle: false,
                rewrites: Default::default(),
                // What the other one is at may be any part of it.
                doing: String::new(),
                was: BTreeSet::new(),
                inbox: vec![],
                watch: BTreeSet::new(),
                shown: BTreeSet::new(),
                leans: BTreeSet::new(),
                helpers: BTreeSet::new(),
                knows: Default::default(),
                ..lead
            };
            self.agents.insert(key.clone(), agent);
        }
        Some(key)
    }

    /// Registers a session, or learns its name from its first prompt.
    pub fn meet(&mut self, session: &str, env: &Value, prompt: Option<&str>) {
        let text = |name: &str| env[name].as_str().filter(|v| !v.is_empty()).map(String::from);
        // Claude Code reports the end of a subagent as if it were typed. What it says is no task.
        let notice = |p: &&str| {
            let starts = ["<task-notification>", "[SYSTEM NOTIFICATION"];
            starts.iter().any(|s| p.trim_start().starts_with(s))
        };
        let prompt = prompt.filter(|p| !notice(p));
        let taken = self.taken();
        let wanted = text("CFORK_BRANCH").and_then(|b| util::slug(&b));
        let others = self.agents.values().filter(|a| a.key != session && a.live());
        let others = others.flat_map(|a| a.said.iter().cloned()).collect();
        let task = prompt.and_then(|p| util::task(p, &others, &taken));
        let said = || prompt.map(util::tasks).into_iter().flatten().map(|t| t.0).collect();
        let doing = task.as_ref().map(|(_, sentence)| util::short(sentence));
        let thread = text("T3CODE_THREAD_ID");
        let of_codex = |name: &str| env[name].as_str() == Some(session);
        let codex = env["CFORK_HARNESS"] == "codex"
            || env["CFORK_HARNESS"].is_null()
                && (of_codex("CODEX_SESSION_ID") || of_codex("CODEX_THREAD_ID"));
        if !self.agents.contains_key(session) {
            // A thread that got a new session goes on with its branch, unless the other session
            // is still at it: then this one was started by it.
            let before = thread.as_ref().and_then(|t| {
                let same = self
                    .agents
                    .values()
                    .filter(|a| a.sub.is_none() && a.thread.as_ref() == Some(t));
                same.max_by_key(|a| a.last).filter(|a| a.ended)
            });
            let was = before.map(|a| a.was.clone()).unwrap_or_default();
            let (branch, named, titled) = match (&wanted, before) {
                (Some(b), _) => (b.clone(), true, true),
                (None, Some(a)) => (a.branch.clone(), a.named, a.titled),
                (None, None) => match task {
                    Some((name, _)) => (name, true, false),
                    None => {
                        let short = session.chars().take(4).collect::<String>();
                        (util::unique(&format!("agent-{short}"), &taken), false, false)
                    }
                },
            };
            let names = self.agents.values().filter(|a| !a.ended).map(|a| a.name.clone()).collect();
            let agent = Agent {
                key: session.into(),
                harness: if codex { Harness::Codex } else { Harness::Claude },
                session: session.into(),
                sub: None,
                name: util::unique(&branch, &names),
                branch,
                named,
                titled,
                was,
                doing: doing.unwrap_or_default(),
                said: said(),
                thread,
                t3: text("T3CODE_CLI_PATH"),
                codex: None,
                last: util::now_ms(),
                since: 0,
                idle: false,
                ended: false,
                inbox: vec![],
                watch: BTreeSet::new(),
                shown: BTreeSet::new(),
                leans: BTreeSet::new(),
                helpers: BTreeSet::new(),
                hooks: Hooks::Unknown,
                acted: false,
                introduced: false,
                first_prompt: None,
                unbatched: 0,
                left: 0,
                passed_on: false,
                rewrites: Default::default(),
                knows: Default::default(),
            };
            self.agents.insert(session.into(), agent);
        } else if prompt.is_some() {
            let used = self.is_used(&self.agents[session].branch);
            let agent = self.agents.get_mut(session).expect("checked");
            if let Some(doing) = doing {
                agent.doing = doing;
            }
            if agent.said.is_empty() {
                agent.said = said();
            }
            if !agent.named
                && !used
                && let Some((name, _)) = task
            {
                let old = std::mem::replace(&mut agent.branch, name);
                agent.name = agent.branch.clone();
                agent.named = true;
                let new = agent.branch.clone();
                self.rename_below(session, &old, &new);
            }
        }
        if let Some(program) = text("CFORK_CODEX") {
            let agent = self.agents.get_mut(session).expect("there by now");
            agent.codex = Some(Codex { program, home: text("CODEX_HOME") });
        }
        self.touch(session);
    }

    // ---- before ----

    fn before_tool(&mut self, key: &str, tool: &str, input: &Value, env: &Value) -> Value {
        let args = &input["tool_input"];
        let call = input["tool_use_id"].as_str().unwrap_or_default().to_string();
        let branch = self.agents[key].branch.clone();
        // Codex tells a subagent's commands which one it is.
        let id = self.agents[key].sub.clone().filter(|_| !self.is_codex(key) && tool == "Bash");
        let main = self.agents.get(&self.agents[key].session);
        let left = main.map(|a| a.rewrites.programs.clone()).unwrap_or_default();
        let sign = |args: &mut Value| {
            let command = args["command"].as_str().filter(|c| shell::may_call(c))?;
            // Of two hooks that change it only one gets its way, and this one is the person's.
            if shell::main_program(command).is_some_and(|p| left.contains(&p)) {
                return None;
            }
            args["command"] = shell::sign(command, id.as_ref()?)?.into();
            Some(())
        };
        let signed = || {
            let mut args = args.clone();
            let out = sign(&mut args)
                .map(|()| json!({ "hookEventName": "PreToolUse", "updatedInput": args }));
            out.map(|out| json!({ "hookSpecificOutput": out }))
        };
        // A crash after saving a PreToolUse but before answering causes
        // the client to retry. One post must retire the entire call.
        if !call.is_empty()
            && (self.pending.values().flatten().any(|p| p.agent == key && p.call == call)
                || self.shells.iter().any(|s| s.agent == key && s.call == call))
        {
            return signed().unwrap_or_default();
        }
        if tool.starts_with("mcp__cfork__") {
            // The request may arrive at a new daemon. Keep recent
            // identities in arrival order, independent of how IDs sort.
            if !call.is_empty() {
                self.calls.retain(|(id, _)| id != &call);
                self.calls.push_back((call, key.into()));
                if self.calls.len() > 64 {
                    self.calls.pop_front();
                }
            }
            return Value::Null;
        }
        if tool == "Bash"
            && let Some(command) = args["command"].as_str()
            && let Some(reason) = git_guard(
                command,
                &self.dir_of(input),
                &self.repo.root,
                (&branch, &self.agents[key].name),
                &|path| self.only_by_hand(path, &branch),
            )
        {
            return deny(&reason);
        }
        if tool == "apply_patch" {
            #[cfg(feature = "relay")]
            if self.is_codex(key) {
                return self.relay_patch(key, input);
            }
            return self.before_patch(key, input);
        }
        if self.private.contains_key(&branch) {
            let Some(mut args) = self.redirect(&branch, tool, input) else { return Value::Null };
            if tool == "Bash" && !self.is_codex(key) {
                // Its edits are found elsewhere. This is for telling whose command it is.
                let given = args["command"].as_str().map(String::from);
                let is_signed = sign(&mut args).is_some();
                self.start_shell(key, &input["tool_input"], input, util::now_ms());
                let shell = self.shells.last_mut().expect("just started");
                (shell.signed, shell.given) = (is_signed, given);
                self.expect_shell(key, &call, args["command"].as_str(), env);
            }
            let mut out = json!({ "hookEventName": "PreToolUse", "updatedInput": args });
            if self.is_codex(key) {
                // Codex wants this with every new input. It asks the person all the same.
                out["permissionDecision"] = "allow".into();
            }
            return json!({ "hookSpecificOutput": out });
        }
        if relay::ON && EDITS.contains(&tool) {
            return match self.edits_project(args, input) {
                true => deny(&format!("Nothing was changed. {}", relay::HOW)),
                false => Value::Null,
            };
        }
        if EDITS.contains(&tool) {
            let Some(path) = self.path_in(args, input) else { return Value::Null };
            if self.tree.ignored(&path) {
                return Value::Null;
            }
            self.sync_paths(&BTreeSet::from([path.clone()]));
            let pending = Pending {
                agent: key.into(),
                call,
                tool: tool.into(),
                input: args.clone(),
                since: util::now_ms(),
                pos: self.model.pos(),
            };
            self.pending.entry(path).or_default().push(pending);
        } else if tool == "Bash" || tool.starts_with("mcp__") {
            self.sync();
            self.start_shell(key, args, input, util::now_ms());
            let out = signed();
            self.shells.last_mut().expect("just started").signed = out.is_some();
            if tool == "Bash" {
                let new = out.as_ref().map(|o| &o["hookSpecificOutput"]["updatedInput"]);
                self.expect_shell(key, &call, new.unwrap_or(args)["command"].as_str(), env);
            }
            return out.unwrap_or_default();
        }
        Value::Null
    }

    /// Has somebody look whose shell this is, if what it starts will not know by itself.
    fn expect_shell(&self, key: &str, call: &str, text: Option<&str>, env: &Value) {
        let claude = env["CLAUDE_PID"].as_str().and_then(|p| p.parse().ok());
        let session = &self.agents[key].session;
        let knows = self.agents.get(session).is_none_or(|a| a.passed_on);
        if let (Some(claude), Some(text)) = (claude, text)
            && !knows
            && !self.is_codex(key)
            && (shell::may_call(text) || !self.seen.is_prepared(claude))
        {
            self.seen.expect(claude, session, call, text);
        }
    }

    fn start_shell(&mut self, key: &str, args: &Value, input: &Value, since: i64) {
        let call = input["tool_use_id"].as_str().unwrap_or_default();
        let command = args["command"].as_str().map_or_else(|| args.to_string(), String::from);
        let dir = self.dir_of(input);
        let mut shell = Shell::new(key, call, &command, &dir, since);
        // One that was not would have been refused. Tools of other servers may write anywhere.
        shell.confined = relay::ON && input["tool_name"] == "Bash";
        self.shells.push(shell);
    }

    pub fn dir_of(&self, input: &Value) -> PathBuf {
        input["cwd"].as_str().map_or(self.repo.root.clone(), PathBuf::from)
    }

    fn path_in(&self, args: &Value, input: &Value) -> Option<String> {
        let path = args["file_path"].as_str().or_else(|| args["notebook_path"].as_str())?;
        let cwd = input["cwd"].as_str().map_or(self.repo.root.clone(), Into::into);
        self.tree.relative(&cwd.join(path))
    }

    /// Whether a file tool is about to change something that is not ignored, also by way of a
    /// link.
    fn edits_project(&mut self, args: &Value, input: &Value) -> bool {
        let named = self.path_in(args, input);
        let path = args["file_path"].as_str().or_else(|| args["notebook_path"].as_str());
        let real = path.and_then(|p| self.dir_of(input).join(p).canonicalize().ok());
        let real = real.and_then(|p| self.tree.relative(&p));
        named.into_iter().chain(real).any(|p| !self.tree.ignored(&p))
    }

    /// The same tool call, in the private directory of a hidden branch.
    fn redirect(&self, branch: &str, tool: &str, input: &Value) -> Option<Value> {
        let dir = &self.private.get(branch)?.root;
        let mut args = input["tool_input"].clone();
        let cwd = input["cwd"].as_str().and_then(|c| self.tree.relative(Path::new(c)));
        let cwd = dir.join(cwd.unwrap_or_default());
        let root = self.repo.root.to_str()?;
        if tool == "Bash" {
            let command = args["command"].as_str()?;
            // A path inside the project that is followed by something else is another path.
            let moved = command.replace(&format!("{root}/"), &format!("{}/", dir.display()));
            let cwd = cwd.display().to_string().replace('\'', "'\\''");
            args["command"] = format!("cd '{cwd}' || exit 1\n{moved}").into();
            return Some(args);
        }
        let name = match tool {
            "Grep" | "Glob" => "path",
            "NotebookEdit" => "notebook_path",
            "Read" | "Edit" | "Write" | "MultiEdit" => "file_path",
            _ => return None,
        };
        let path = match args[name].as_str() {
            Some(path) => {
                let inside = self.tree.relative(Path::new(path));
                let inside = inside.or_else(|| (path == root).then(String::new));
                if Path::new(path).is_relative() { cwd.join(path) } else { dir.join(inside?) }
            }
            None => cwd,
        };
        args[name] = path.display().to_string().into();
        Some(args)
    }

    // ---- after ----

    /// Returns hook-specific output, or null.
    fn after_tool(&mut self, key: &str, tool: &str, input: &Value, failed: bool) -> Value {
        let (args, response) = (&input["tool_input"], &input["tool_response"]);
        let call = input["tool_use_id"].as_str().unwrap_or_default();
        if tool.starts_with("mcp__cfork__") {
            self.calls.retain(|(id, _)| id != call);
            return Value::Null;
        }
        if tool == "Bash" {
            self.seen.over(call);
            self.settle_shells(key);
        }
        let branch = self.agents[key].branch.clone();
        if self.private.contains_key(&branch) {
            if tool != "Read" {
                self.sync_private(&branch, Some(key));
            }
            let background = response["backgroundTaskId"].is_string();
            self.shells.retain(|s| s.call != call || background && s.given.is_some());
            return Value::Null;
        }
        if tool == "Read" && !failed {
            if let Some(path) = self.path_in(args, input) {
                self.read_by_tool(key, &path, &response["file"]);
            }
        } else if EDITS.contains(&tool) {
            let Some(path) = self.path_in(args, input) else { return Value::Null };
            let pending = self.take_pending(call);
            if failed {
                self.sync_paths(&BTreeSet::from([path]));
                return Value::Null;
            }
            if self.tree.ignored(&path) {
                return Value::Null;
            }
            let at = self.repo.root.join(&path);
            let before = response["originalFile"].as_str().map(str::as_bytes);
            let wrote = match tool {
                "Write" => args["content"].as_str().map(|c| c.as_bytes().to_vec()),
                _ => before.and_then(|b| apply_tool(tool, args, b)),
            };
            // Only use the live file as the tool result when it agrees, or
            // when the response gives no way to reconstruct what was saved.
            // Another writer may already have truncated or removed it.
            let disk = crate::tree::settled_read(&at);
            let present = disk.as_ref().ok().and_then(|b| b.as_deref());
            // Validation succeeded, but the tool read again between an
            // editor's truncate and write. An unchanged empty replacement
            // cannot be the result of the requested nonempty substitution.
            // Treat it like a refused edit, not a human deletion.
            if tool == "Edit"
                && before == Some(&[])
                && args["old_string"].as_str().is_some_and(|s| !s.is_empty())
                && !self.model.has_call(call)
            {
                let known = self.tree.known(&path).map(|(h, e)| (h.to_string(), e));
                // Another hook may already have published over the empty
                // copy. Account for just one copy per confirmed Edit.
                let waiting = &mut self.tree.pending_empty;
                let displaced = pending.as_ref().and_then(|p| {
                    waiting.iter().rposition(|r| r.found.path == path && r.through >= p.pos)
                });
                let live = displaced.is_none() && present == before;
                if let Some(i) = displaced {
                    waiting.swap_remove(i).recorded();
                } else if live {
                    self.tree
                        .adopt(&path, Some((util::hash(&[]), known.as_ref().is_some_and(|k| k.1))));
                    // A crash after logging the recovered Edit but before
                    // publishing it leaves this copy in the folder. The
                    // call is then complete and cannot explain it again.
                    self.save_disk();
                    self.later.remove(&path);
                }
                if self.apply_to_copy(key, &path, tool, args, call, "recovered").is_none() && live {
                    self.tree.adopt(&path, known);
                    self.save_disk();
                }
                return Value::Null;
            }
            let actual = present.filter(|b| wrote.as_ref().is_none_or(|w| same_text(w, b)));
            if let Some(bytes) = actual.or(wrote.as_deref()) {
                use std::os::unix::fs::PermissionsExt;
                let from = self.model.pos();
                let known = self.tree.known(&path).map(|(h, e)| (h.to_string(), e));
                let exec = std::fs::metadata(&at)
                    .map(|m| m.permissions().mode() & 0o100 != 0)
                    .unwrap_or_else(|_| known.as_ref().is_some_and(|k| k.1));
                let pending = pending.unwrap_or_else(|| Pending {
                    agent: key.into(),
                    call: call.into(),
                    tool: tool.into(),
                    input: args.clone(),
                    since: util::now_ms(),
                    pos: self.model.pos(),
                });
                if let Some(input) = before {
                    self.model.observe_input(&path, input, pending.pos);
                }
                self.record_tool(&pending, &path, before, bytes, exec, None);
                let paths = BTreeSet::from([path.clone()]);
                if disk.as_ref().is_err_and(|e| e.kind() == std::io::ErrorKind::NotFound) {
                    // Record the subsequent disappearance too. Do not
                    // resurrect the file solely because its hook was late.
                    self.sync_paths(&paths);
                } else if actual.is_none() {
                    self.tree.adopt(&path, known);
                }
                self.settle(from, paths, "");
            }
            self.presence(key, &path);
            if response["staleRecovered"] == true {
                // "Read it before edits that depend on surrounding content." The next note has
                // what changed, so that is not needed.
                let mut response = response.clone();
                response["staleRecovered"] = false.into();
                response["contentNotInModelContext"] = false.into();
                return json!({ "updatedToolOutput": response });
            }
        } else if tool == "Bash" || tool.starts_with("mcp__") {
            let from = self.model.pos();
            if !self.shells.iter().any(|s| s.call == call) {
                // The daemon was not there when it started.
                let time = input["duration_ms"].as_i64().unwrap_or(60_000);
                self.start_shell(key, args, input, util::now_ms() - time - 1000);
            }
            let background = response["backgroundTaskId"].is_string();
            for s in self.shells.iter_mut().filter(|s| s.call == call) {
                s.done = !background;
            }
            self.sync();
            let Some(i) = self.shells.iter().position(|s| s.call == call) else {
                return Value::Null;
            };
            if background {
                let path = response["backgroundOutputPath"].as_str().map(String::from);
                let task = response["backgroundTaskId"].as_str().unwrap_or_default();
                let output = path.unwrap_or_else(|| format!("/{task}.output"));
                let shell = &mut self.shells[i];
                let detached = shell.detached().is_some();
                shell.running = Some(Running::new(Some(output), detached, util::now_ms()));
                shell.background = true;
                return Value::Null;
            }
            let shell = self.shells.remove(i);
            self.keep_for_open_files(&shell);
            let output = response.as_str().or(response["stdout"].as_str()).unwrap_or_default();
            if self.is_codex(key) {
                self.stopped_by_others(key, args, output);
            }
            self.read_by_shell(key, &shell, from, output);
            // `pnpm dev &` goes on, and writes files now and then.
            if let Some(mut left) = shell.detached() {
                if !self.is_codex(key) {
                    left.running = Some(Running::new(None, true, util::now_ms()));
                }
                self.shells.retain(|s| s.agent != key || s.command != left.command);
                self.shells.push(left);
            }
        }
        Value::Null
    }

    fn read_by_tool(&mut self, key: &str, path: &str, file: &Value) {
        let Some(content) = file["content"].as_str() else { return };
        let number = |name: &str| file[name].as_u64().unwrap_or(0) as usize;
        let (start, count, total) = (number("startLine"), number("numLines"), number("totalLines"));
        let whole = start <= 1 && count >= total;
        let fits = |text: &[u8]| {
            if whole {
                return same_text(text, content.as_bytes());
            }
            let text = String::from_utf8_lossy(text);
            let part: Vec<&str> =
                text.split('\n').skip(start.saturating_sub(1)).take(count).collect();
            same_text(part.join("\n").as_bytes(), content.as_bytes())
        };
        let find =
            |core: &Core| core.model.versions(path, 8).into_iter().find(|(_, text)| fits(text));
        let mut found = find(self);
        let newest = self.model.content(&self.model.merged(), path);
        if found.is_none() || found.as_ref().map(|f| &f.1) != newest.as_ref() {
            // Saved by somebody just before, and not noticed yet. It may be as it was once before.
            self.sync_paths(&BTreeSet::from([path.to_string()]));
            found = find(self).or_else(|| {
                let at = self.model.merged();
                Some((at.clone(), self.model.content(&at, path)?))
            });
        }
        let Some((at, text)) = found else { return };
        if let Ok(text) = String::from_utf8(text)
            && text.len() <= 1 << 20
        {
            let before = self.agents.get(key).and_then(|a| a.knows.get(path));
            let what = match before {
                None => "first",
                Some(k) if k.mind.text == text => "same",
                Some(_) => "changed",
            };
            let name = self.agents.get(key).map_or(String::new(), |a| a.name.clone());
            self.measure(Measure::new("read", &name).tool(what).path(path));
            self.after_read(key, path, Copy { at, text }, whole);
            // The file may have moved on while the hook was on its way.
            if let Some(agent) = self.agents.get_mut(key) {
                agent.watch.insert(path.into());
            }
            self.presence(key, path);
        }
    }

    /// A command that names a file has probably shown it, as with `cat` and `sed -n`. Its output
    /// says which version that was: the file may have changed since.
    fn read_by_shell(&mut self, key: &str, shell: &Shell, from: u64, output: &str) {
        let merged = self.model.merged();
        let files = self.model.files(&merged);
        let named = shell.shows(&self.repo.root);
        let named = named.into_iter().filter(|p| files.contains_key(p)).take(20);
        let named: Vec<String> = named.collect();
        let alone = named.len() == 1;
        for path in named {
            // What its own command wrote is no news to it.
            let file = files.get(&path).copied();
            let name = self.agents[key].name.clone();
            let own = (from + 1..=merged.pos).any(|p| {
                self.model.edit(p).is_some_and(|(e, _)| Some(e.file) == file && e.by.author == name)
            });
            let mut versions = self.model.versions(&path, 8);
            versions.retain(|(_, text)| text.len() <= 1 << 20);
            let shown = shown_by(&versions, output, alone).unwrap_or_else(|| {
                // Nothing to go by. Then it was the oldest of those it can have been, so that
                // nobody's change counts as seen by mistake. The version at `pos` was current
                // until the next event.
                let time = |pos: u64| self.model.event(pos + 1).map(|(_, meta)| meta.time);
                let in_time = |v: &&(At, Vec<u8>)| time(v.0.pos).is_none_or(|t| t >= shell.since);
                (versions.iter().take_while(in_time).count().saturating_sub(1), false)
            });
            let (which, whole) = if own { (0, true) } else { shown };
            let Some((at, text)) = versions.into_iter().nth(which) else { continue };
            let Ok(text) = String::from_utf8(text) else { continue };
            self.after_read(key, &path, Copy { at, text }, whole);
            if which > 0
                && let Some(agent) = self.agents.get_mut(key)
            {
                agent.watch.insert(path.clone());
            }
            self.presence(key, &path);
        }
    }

    /// A build in the folder everybody shares can fail at what somebody else is in the middle of.
    /// Agents then waited or worked around it, because nothing told them that they need not.
    fn stopped_by_others(&mut self, key: &str, args: &Value, output: &str) {
        let command = args["command"].as_str().unwrap_or_default();
        let agent = &self.agents[key];
        let (branch, name) = (agent.branch.clone(), agent.name.clone());
        // In a copy already, or a search that prints columns.
        let other = relay::calls(command, &["check", "land"])
            || ["--column", "--vimgrep"].iter().any(|o| command.contains(o));
        if self.private.contains_key(&branch) || other {
            return;
        }
        let merged = self.model.merged();
        let files = self.model.files(&merged);
        let has = |p: &str| files.contains_key(p);
        let places: BTreeSet<(String, usize)> = output
            .lines()
            .filter(|l| l.len() < 2000)
            .filter_map(|l| crate::health::complaint(l, &has))
            .take(20)
            .collect();
        for (path, line) in places {
            let blame = self.model.blame(&merged, &path);
            let Some(why) = line.checked_sub(1).and_then(|l| blame.get(l)) else { continue };
            let Some((edit, meta)) = self.model.edit(why.edit) else { continue };
            let of = self.model.branch_of(why.edit).unwrap_or(&edit.by.branch);
            let own = [of, &edit.by.branch].contains(&&branch[..]) || meta.may.contains(&name);
            if own || of == "git" || self.model.landed.contains(&why.edit) {
                continue;
            }
            let theirs = of.to_string();
            let (now, who) = (util::now_ms(), self.author_of(why.edit));
            let told = self.hinted.entry((key.into(), theirs)).or_insert(0);
            if now - std::mem::replace(told, now) < 600_000 {
                return;
            }
            let text = format!(
                "{path}:{line}, where that command found an error, is unfinished work of {who}. You \
                 need not wait for it or work around it: `{CFORK} check --mine -- <command>` runs \
                 the same on your work and what it needs, without what others have not finished."
            );
            self.agents.get_mut(key).expect("identified").push(Item::News(text));
            return;
        }
    }

    /// "Read-only file system" doesn't say what to do instead. Once in a while is enough.
    fn met_read_only(&mut self, key: &str, args: &Value, output: &str) {
        const SIGNS: &[&str] =
            &["Read-only file system", "read-only file system", "EROFS", "os error 30"];
        let command = args["command"].as_str().unwrap_or_default();
        // In a copy already.
        let other = relay::calls(command, &["check", "run"])
            || self.private.contains_key(&self.agents[key].branch);
        if other || !SIGNS.iter().any(|s| output.contains(s)) {
            return;
        }
        let now = util::now_ms();
        let told = self.hinted.entry((key.into(), "read-only".into())).or_insert(0);
        if now - *told < 300_000 {
            return;
        }
        *told = now;
        let text = format!(
            "Your commands see this project read-only. {} For a build or test that writes to the \
             project: `{CFORK} check merged -- <command>`.",
            relay::HOW
        );
        self.agents.get_mut(key).expect("identified").push(Item::News(text));
    }

    pub fn take_pending(&mut self, call: &str) -> Option<Pending> {
        let mut taken = None;
        self.pending.retain(|_, calls| {
            if let Some(i) = calls.iter().position(|p| p.call == call) {
                taken = Some(calls.remove(i));
            }
            !calls.is_empty()
        });
        taken
    }

    /// Applies edits the harness refused because the file had changed in the meantime. Not in the
    /// relay build: there it would have been refused anyway, and the agent is told how to ask.
    fn recover_refused(&mut self, key: &str, calls: &Value) -> (Option<String>, BTreeSet<String>) {
        let mut paths = BTreeSet::new();
        let mut to_ask: BTreeSet<String> = BTreeSet::new();
        let by_asking = relay::ON && !self.private.contains_key(&self.agents[key].branch);
        for call in calls.as_array().into_iter().flatten() {
            let id = call["tool_use_id"].as_str().unwrap_or_default();
            let tool = call["tool_name"].as_str().unwrap_or_default();
            let (args, response) = (&call["tool_input"], &call["tool_response"]);
            self.take_pending(id);
            self.seen.over(id);
            self.shells.retain(|s| s.call != id || s.background);
            let text = response.as_str().unwrap_or_default();
            if tool == "Bash" {
                self.stopped_by_others(key, args, text);
                if relay::ON {
                    self.met_read_only(key, args, text);
                }
            }
            let refused = text.starts_with("<tool_use_error>")
                && ["modified since read", "String to replace not found", "content has changed"]
                    .iter()
                    .any(|m| text.contains(m));
            if !refused || !matches!(tool, "Edit" | "Write" | "MultiEdit") {
                continue;
            }
            let path = args["file_path"].as_str().map(Path::new);
            let path = path.and_then(|p| self.tree.relative(&self.repo.root.join(p)));
            if by_asking {
                to_ask.extend(path.filter(|p| !self.tree.ignored(p)));
            } else if let Some(path) = path {
                let done = self.apply_to_copy(key, &path, tool, args, id, "recovered");
                let what = match done {
                    Some(false) => "applied",
                    Some(true) => "clash",
                    None => "no copy fits",
                };
                let name = self.agents[key].name.clone();
                self.measure(Measure::new("refused", &name).tool(tool).path(&path).detail(what));
                if done.is_some() {
                    paths.insert(path);
                }
            }
        }
        if !to_ask.is_empty() {
            let names = to_ask.into_iter().collect::<Vec<_>>().join(", ");
            let text = format!(
                "Nothing was changed in {names}. Don't read it again to repeat that: Edit and Write \
                 are refused here in any case. {}",
                relay::HOW
            );
            return (Some(text), paths);
        }
        let first = (!paths.is_empty()).then(|| {
            let names: Vec<&str> = paths.iter().map(|p: &String| &p[..]).collect();
            format!(
                "Ignore the tool's error: what you changed in {} went through. Clusterfork applied \
                 it and merged it with what others had changed meanwhile. Don't repeat it. There is \
                 no need to read the file again before the next edit: whatever is in it that you \
                 haven't seen is shown here.",
                names.join(", "),
            )
        });
        (first, paths)
    }

    /// Makes an edit on the copy its author had read and merges the result. `None` if the edit
    /// fits none of the author's copies, otherwise whether it lost a clash.
    pub fn apply_to_copy(
        &mut self,
        key: &str,
        path: &str,
        tool: &str,
        args: &Value,
        call: &str,
        how: &str,
    ) -> Option<bool> {
        if self.model.has_call(call) {
            return Some(false);
        }
        self.sync_paths(&BTreeSet::from([path.to_string()]));
        let agent = self.agents.get(key)?;
        let by = model::agent(&agent.name, &agent.branch);
        let (seen, new) = self.on_copy(key, path, tool, args)?;
        let from = self.model.pos();
        let meta = Meta { how: how.into(), call: Some(call.into()), ..Meta::default() };
        let exec = (relay::ON && args["executable"] == true).then_some(true);
        let change = Change::Write { path, bytes: &new, exec };
        let done = match self.apply(Some(key), &by, change, seen.as_ref(), meta) {
            Ok(done) => done,
            Err(e) => {
                eprintln!("{path}: {e:#}");
                return None;
            }
        };
        self.after_write(Some(key), path, &done, Some((tool, args)));
        self.settle(from, BTreeSet::from([path.to_string()]), "");
        let mine =
            |c: &Clash| c.dependents.iter().chain([&c.loser]).any(|e| done.edits.contains(e));
        let lost: Vec<Id> = done.clashes.iter().filter(|c| mine(c)).map(|c| c.loser).collect();
        for &loser in &lost {
            // Also if it has been told before: this edit is left out as well.
            if let Some(agent) = self.agents.get_mut(key) {
                agent.push(Item::Clash { loser, lost: true });
            }
        }
        Some(!lost.is_empty())
    }

    /// Find a version this applies to, without recording anything yet. A relay
    /// patch needs to do this for every file before changing the first one.
    pub fn on_copy(
        &self,
        key: &str,
        path: &str,
        tool: &str,
        args: &Value,
    ) -> Option<(Option<At>, Vec<u8>)> {
        let agent = self.agents.get(key)?;
        let by = model::agent(&agent.name, &agent.branch);
        let home = self.model.home(&agent.branch);
        let mut copies: Vec<(At, Vec<u8>)> = Vec::new();
        let know = agent.knows.get(path);
        let whole = args["content"].as_str().filter(|_| tool == "Write");
        if let Some(text) = whole {
            let last = self.last_edit(&by, path, self.model.pos());
            let from = know.iter().flat_map(|k| k.bases(text.as_bytes()));
            let from = from.filter(|c| c.at.pos >= last || c.at.plus.contains(&last));
            copies.extend(from.map(|c| (c.at.clone(), c.text.clone().into_bytes())));
        } else {
            let all = know.iter().flat_map(|k| k.copies());
            copies.extend(all.map(|c| (c.at.clone(), c.text.clone().into_bytes())));
        }
        if let Some(text) = self.model.content(&home, path) {
            copies.push((home.clone(), text));
        }
        let (seen, before, new) = if tool == "Write" {
            let new = args["content"].as_str()?.as_bytes().to_vec();
            let before = copies.first().map(|c| c.1.clone()).unwrap_or_default();
            let seen = if self.settles(key, path) {
                Some(home.clone())
            } else if copies.len() == 1
                && let Some(then) = self.before_creation(path, &by.branch)
            {
                Some(then)
            } else {
                self.closest(copies, path, &new)
            };
            (seen, before, new)
        } else {
            let fits = copies.into_iter().find_map(|(at, text)| {
                let new = apply_tool(tool, args, &text)?;
                Some((at, text, new))
            });
            let (at, text, new) = fits?;
            (Some(at), text, new)
        };
        // If all that happened to the file since is a formatter, every line of it has changed.
        // Make the edit to what the formatter left rather than clash with it.
        let text = |b: &[u8]| String::from_utf8(b.to_vec()).ok();
        let latest = self.model.content(&home, path).map(|t| (home.clone(), t));
        let mind = self.agents[key].knows.get(path).map(|k| &k.mind);
        let mind = mind.map(|c| (c.at.clone(), c.text.clone().into_bytes()));
        let carried = latest.into_iter().chain(mind).find_map(|(at, now)| {
            let new = kinds::carry_over(&text(&before)?, &text(&new)?, &text(&now)?)?;
            Some((Some(at), now, new.into_bytes()))
        });
        let (seen, before, new) = carried.unwrap_or((seen, before, new));
        // The engine compares with its own idea of the copy. If that differs from what the model
        // had, use the changes alone.
        match seen {
            Some(at)
                if tool == "Write" || self.model.content(&at, path).as_ref() == Some(&before) =>
            {
                Some((Some(at), new))
            }
            _ => {
                let current = self.model.content(&home, path).unwrap_or_default();
                Some((Some(home), util::merge3(&before, &current, &new)?))
            }
        }
    }

    /// Between two turns none of its tools run, even if the end of one was never reported.
    fn all_done(&mut self, key: &str) {
        let mine = |s: &Shell| s.agent == key && !s.background;
        if self.shells.iter().any(mine) {
            self.shells.iter_mut().filter(|s| mine(s)).for_each(|s| s.done = true);
            self.sync();
            if self.is_codex(key) {
                // Codex lets a command go on after the turn, and reports its end when it looks
                // at it again.
                self.shells.iter_mut().filter(|s| mine(s)).for_each(|s| s.background = true);
            } else {
                self.shells.retain(|s| !mine(s));
            }
        }
        self.pending.retain(|_, calls| {
            calls.retain(|p| p.agent != key);
            !calls.is_empty()
        });
    }

    /// Keeps an agent from finishing with a clash or a message it has not seen. Once.
    fn before_stop(&mut self, key: &str, input: &Value) -> Value {
        self.all_done(key);
        let agent = self.agents.get_mut(key).expect("identified");
        let open: BTreeSet<u64> = self.model.clashes().iter().map(|c| c.loser).collect();
        let urgent = agent.inbox.iter().any(|i| match i {
            Item::Clash { loser, lost } => *lost && open.contains(loser),
            Item::Tell { .. } | Item::Todo(_) => true,
            Item::Issue(key) => self.issues.contains_key(key),
            Item::News(_) | Item::Presence { .. } | Item::Helper { .. } | Item::Left(_) => false,
        });
        // A text that somebody waits for must not become an answer to our notes.
        if urgent
            && agent.counts()
            && input["stop_hook_active"] != true
            && let Some(news) = self.deliver(key)
        {
            let reason = match self.agents[key].sub {
                // Its last message is all that is left of its work for whoever started it.
                Some(_) => format!("{news}\nThen give your whole final report once more."),
                None => news,
            };
            return json!({ "decision": "block", "reason": reason });
        }
        self.has_stopped(key);
        Value::Null
    }

    /// A subagent is gone with its turn, unless whoever started it has something more for it.
    /// What it has not heard yet is theirs to hear.
    fn has_stopped(&mut self, key: &str) {
        let agent = self.agents.get_mut(key).expect("identified");
        agent.idle = true;
        if agent.sub.is_none() {
            return;
        }
        agent.ended = true;
        agent.watch.clear();
        let (inbox, name) = (std::mem::take(&mut agent.inbox), agent.name.clone());
        // Work on its own branch that nobody has committed must not be overlooked.
        let last = self.model.unlanded(&name).last().copied();
        let left = last.filter(|e| *e > std::mem::replace(&mut agent.left, *e));
        let lead = self.reach(key);
        for item in inbox {
            let item = match item {
                Item::Tell { from, text, to: None } => {
                    Item::Tell { from, text, to: Some(name.clone()) }
                }
                Item::News(_)
                | Item::Presence { .. }
                | Item::Helper { .. }
                | Item::Clash { lost: false, .. } => continue,
                item => item,
            };
            if let Some(agent) = self.agents.get_mut(&lead).filter(|_| lead != key) {
                agent.push(item);
            }
        }
        if left.is_some()
            && let Some(agent) = self.agents.get_mut(&lead).filter(|_| lead != key)
        {
            agent.push(Item::Left(name));
        }
        self.touch(&lead);
    }
}

/// Which version of a file a command has printed, and whether all of it.
fn shown_by(versions: &[(At, Vec<u8>)], output: &str, alone: bool) -> Option<(usize, bool)> {
    let output = output.replace('\r', "");
    // As `nl` and `cat -n` do it.
    let bare = |l: &str| {
        let rest = l.trim_start().trim_start_matches(|c: char| c.is_ascii_digit());
        match rest.len() < l.trim_start().len() {
            true => rest.strip_prefix('\t').or(rest.strip_prefix("  ")).map(String::from),
            false => None,
        }
    };
    let numbered: Option<Vec<String>> = output.lines().map(bare).collect();
    let numbered = numbered.map(|l| l.join("\n")).unwrap_or_default();
    let texts = || versions.iter().map(|v| String::from_utf8_lossy(&v.1).replace('\r', ""));
    for output in [&output, &numbered] {
        let all = |t: &String| !t.trim().is_empty() && has_lines(output, t.trim_end());
        if let Some(i) = texts().position(|t| all(&t)) {
            return Some((i, true));
        }
        let part = output.trim_matches('\n');
        if alone
            && !part.trim().is_empty()
            && let Some(i) = texts().position(|t| has_lines(&t, part))
        {
            return Some((i, false));
        }
    }
    None
}

/// Whether the lines of one text follow each other in another.
fn has_lines(text: &str, part: &str) -> bool {
    text.match_indices(part).any(|(i, _)| {
        let rest = &text[i + part.len()..];
        (i == 0 || text[..i].ends_with('\n')) && (rest.is_empty() || rest.starts_with('\n'))
    })
}

fn context(event: &str, parts: Vec<String>) -> Value {
    if parts.is_empty() {
        return Value::Null;
    }
    json!({ "hookSpecificOutput": {
        "hookEventName": event,
        "additionalContext": parts.join("\n"),
    }})
}

/// Keeps a tool from running, and tells the agent why.
pub fn deny(reason: &str) -> Value {
    json!({ "hookSpecificOutput": {
        "hookEventName": "PreToolUse",
        "permissionDecision": "deny",
        "permissionDecisionReason": reason,
    }})
}

/// Git commands that act on the whole folder would take everybody's work along. People run them
/// themselves; an agent is told what to do instead.
fn git_guard(
    command: &str,
    dir: &Path,
    root: &Path,
    (branch, name): (&str, &str),
    by_hand: &dyn Fn(&str) -> bool,
) -> Option<String> {
    // A subagent shares the branch with others, whose work it is not to take away.
    let hide = if name == branch {
        format!("{CFORK} hide {branch}")
    } else {
        format!("`{CFORK} log {name}` lists your edits, and `{CFORK} hide e12` takes one out")
    };
    if command.contains("CFORK_ALLOW_GIT=1") {
        return None;
    }
    for step in shell::parse(command, dir) {
        let (program, args) = step.program();
        let mut words: Vec<&str> = args.iter().map(String::as_str).collect();
        let mut dir = step.dir.clone();
        if let Some("-C") = words.first().copied() {
            dir = shell::clean(&dir.join(words.get(1).unwrap_or(&".")));
            words = words.split_off(words.len().min(2));
        }
        // Elsewhere it may be another repository.
        if program != "git" || !dir.starts_with(root) {
            continue;
        }
        let has = |w: &str| words.contains(&w);
        // Landing itself asks for this where it can't merge a file into HEAD.
        let asked_for = |file: &&str| {
            let path = shell::clean(&dir.join(file));
            let path = path.strip_prefix(root).ok().and_then(Path::to_str);
            !file.starts_with(':') && !file.contains(['*', '?']) && path.is_some_and(by_hand)
        };
        let instead = match words.first().copied() {
            Some("commit")
                if only_files(&words[1..]).is_some_and(|files| files.iter().all(asked_for)) =>
            {
                continue;
            }
            Some("commit") => format!(
                "git commit would commit every agent's work. Commit yours with: \
                 {CFORK} land {name} -m \"message\""
            ),
            Some("stash") if !has("list") && !has("show") => format!(
                "git stash would take away every agent's work. To test without yours, run the \
                 command on a copy: {CFORK} check --without {branch} -- <command>"
            ),
            Some("reset") if has("--hard") || has("--merge") || has("--keep") => format!(
                "git reset --hard would discard every agent's work. To withdraw yours: \
                 {hide}"
            ),
            Some("clean") if words.iter().any(|w| w.starts_with('-') && w.contains('f')) => {
                let rm = if relay::ON { concat!(cfork!(), " rm") } else { "rm" };
                format!("git clean would delete other agents' new files. Delete your own with {rm}.")
            }
            Some("checkout" | "restore") if has(".") || has("*") || has(":/") => format!(
                "That would revert every agent's work. To withdraw yours: {hide}"
            ),
            Some("checkout" | "switch") if !has("--") && words.len() > 1 && !words[1].contains(['/', '.']) => {
                "Switching branches would change the folder for every agent. Clusterfork keeps your \
                 work on a branch of its own already."
                    .into()
            }
            Some("rebase" | "merge" | "pull" | "cherry-pick" | "revert" | "am") if !has("--abort") => {
                "That would change the folder for every agent. Ask the user to do it.".into()
            }
            _ => continue,
        };
        return Some(format!("You share this folder with other agents. {instead}"));
    }
    None
}

/// The files that `git commit` with these arguments takes, if it takes those that it names and
/// nothing else.
fn only_files<'a>(args: &[&'a str]) -> Option<Vec<&'a str>> {
    let mut files = Vec::new();
    let mut args = args.iter().copied();
    while let Some(arg) = args.next() {
        if arg == "--" {
            files.extend(args.by_ref());
        } else if let Some(long) = arg.strip_prefix("--") {
            let (name, value) = long.split_once('=').map_or((long, None), |(n, v)| (n, Some(v)));
            match name {
                "message" | "file" | "author" | "date" | "trailer" | "cleanup" => {
                    value.or_else(|| args.next())?;
                }
                "quiet" | "verbose" | "signoff" | "only" | "dry-run" => {}
                _ => return None,
            }
        } else if let Some(short) = arg.strip_prefix('-') {
            // The rest of the word is the message, or else the next word.
            let flags = short.trim_start_matches(['q', 'v', 's', 'o']);
            match flags.strip_prefix(['m', 'F']) {
                Some("") => drop(args.next()?),
                Some(_) => {}
                None if flags.is_empty() && !short.is_empty() => {}
                None => return None,
            }
        } else {
            files.push(arg);
        }
    }
    (!files.is_empty()).then_some(files)
}

#[cfg(test)]
mod tests {
    use super::{CFORK, git_guard, shown_by};
    use cfork_core::At;
    use std::path::Path;

    #[test]
    fn output_tells_the_version() {
        let versions = ["a\nb2\nc\n", "a\nb\nc\n"].map(|t| (At::merged(0), t.into()));
        let shown = |output: &str, alone| shown_by(&versions, output, alone);
        assert_eq!(shown("a\nb\nc\n", true), Some((1, true)));
        assert_eq!(shown("x\na\nb2\nc\ny\n", false), Some((0, true)));
        assert_eq!(shown("     1\ta\n     2\tb\n     3\tc\n", true), Some((1, true)));
        assert_eq!(shown("b\nc\n", true), Some((1, false)));
        assert_eq!(shown("b\nc\n", false), None);
        assert_eq!(shown("a.py:2:b\n", true), None);
        assert_eq!(shown("", true), None);
    }

    #[test]
    fn guarded_git() {
        let root = Path::new("/work/shop");
        let by_hand = |path: &str| matches!(path, "a.md" | "src/b.md");
        let hit = |c: &str| git_guard(c, root, root, ("mine", "mine"), &by_hand).is_some();
        // What landing asks for, and nothing beyond it.
        assert!(!hit("git commit -m x -- a.md"));
        assert!(!hit("git commit a.md src/b.md -qm 'x y' --trailer 'A: b'"));
        assert!(!hit("cd src && git commit --message=x b.md ../a.md"));
        assert!(!hit("git commit -m \"$(cat <<'E'\nx\n\ny\nE\n)\" -- a.md"));
        assert!(hit("git commit -m a.md"));
        assert!(hit("git commit -m x -- a.md c.md"));
        assert!(hit("git commit -am x -- a.md"));
        assert!(hit("git commit -i -m x a.md"));
        assert!(hit("git commit --amend -m x a.md"));
        assert!(hit("git commit -m x ."));
        assert!(hit("git commit -m x -- '*.md'"));
        assert!(hit("git commit -m x -- a.md; git commit -m y"));
        assert!(hit("git add -A && git commit -m x"));
        assert!(hit("cd src; git stash; npm test; git stash pop"));
        assert!(hit("git reset --hard HEAD~1"));
        assert!(hit("git checkout -b new-thing"));
        assert!(hit("git checkout -- ."));
        assert!(!hit("git status && git diff"));
        assert!(!hit("git log --oneline"));
        assert!(!hit("git checkout -- src/a.py"));
        assert!(!hit("git -C ../other commit -m x"));
        assert!(!hit("CFORK_ALLOW_GIT=1 git commit -m x"));
        assert!(!hit("echo 'use git commit'"));
        assert!(!hit("cat > README.md <<E\ngit commit -m x\nE"));
        assert!(!hit("cd ../other && git commit -m x"));
        assert!(hit("git -C . commit -m x"));
        assert!(!hit("cd ~/other && git commit -m x"));
        let said = git_guard("git stash", root, root, ("mine", "mine"), &by_hand).unwrap();
        assert!(said.contains(&format!(": {CFORK} check --without mine -- ")), "{said}");
    }
}
