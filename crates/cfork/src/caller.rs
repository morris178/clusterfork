//! Which agent runs a command of `cfork`.
//!
//! The variables of Codex say it. Those of Claude Code only tell the session, which an agent
//! shares with its subagents. What says more, in the order in which it counts:
//! 1. The shell that a command runs in, if that is still there. The last line of a subagent's
//!    command is its signature. Where that is missing, the text is compared with the commands
//!    that the hooks have reported.
//! 2. `CFORK_AGENT`, which what a command starts inherits.
//! 3. The process session of a shell that has been seen, see `shells.rs`.
//!
//! Never the likeliest of several. A commit under the wrong name is worse than a command that has
//! to be given again.

use crate::agents::{Harness, Hooks};
use crate::core::Core;
use crate::relay::{self, cfork};
use crate::running::{Around, Given, Process, session_of};
use crate::shell::{self, Shell};
use crate::shells::Seen;
use crate::util;
use serde_json::Value;
use std::collections::BTreeSet;
use std::path::{Path, PathBuf};

/// It can't be told who runs it. A moment later it may: a hook is on its way, or a shell is about
/// to start.
#[derive(Debug)]
pub struct Unclear(&'static str);

impl std::fmt::Display for Unclear {
    fn fmt(&self, f: &mut std::fmt::Formatter) -> std::fmt::Result {
        write!(
            f,
            "it is not clear which agent of this session runs this, so nothing was done: {}",
            self.0
        )
    }
}

impl std::error::Error for Unclear {}

const GONE: Unclear = Unclear(concat!(
    "the shell that started it has ended. Run `",
    cfork!(),
    "` itself as your command. If it has to be a script, start it without `&`, `nohup` or \
     `setsid`; `run_in_background` is fine.",
));
const SEVERAL: Unclear = Unclear(concat!(
    "several have a command under way that this can be, and a hook that changes commands may have \
     taken away what tells them apart. Run `",
    cfork!(),
    "` itself as your command, or wait until the others' are done.",
));
const HOOK: Unclear = Unclear(
    "Claude Code itself has started it, as a hook or a server, and that doesn't say for whom. In a \
     hook, set CFORK_SESSION to the `session_id` of its input, for a subagent to \
     `session_id/agent_id`.",
);
const TERMINAL: Unclear = Unclear(concat!(
    "an agent has started this terminal, or the program that it is in, but a person may be typing \
     here. As yourself, run `env -u CLAUDE_CODE_SESSION_ID ",
    cfork!(),
    " ...`. An agent runs `",
    cfork!(),
    "` as a command of its own.",
));

/// By how many milliseconds the start of a process and what a hook takes for now may differ. A
/// command's shell never starts before its hook has answered.
const CLOCKS: i64 = 20;

const UNTOLD: Unclear = Unclear(concat!(
    "no hook has told of this command, and this session has had subagents. An agent whose command \
     began before `",
    cfork!(),
    " init` can try again with a new one. If that doesn't help, the session runs without the hooks \
     of Clusterfork: restart it. A person who has typed this after `!` can run it in a terminal \
     instead.",
));

type Who = Result<Option<String>, Unclear>;

pub fn session(env: &Value) -> Option<&str> {
    sessions(env).into_iter().next()
}

/// More than one if an agent has started another one in its shell: that has both names.
pub fn sessions(env: &Value) -> Vec<&str> {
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

/// Whether a command line is that of Codex, which has what it is called somewhere at its start.
fn is_codex(line: &str) -> bool {
    let name = |w: &str| w.rsplit('/').next().unwrap_or(w).to_string();
    line.split(' ').take(3).map(name).any(|n| n == "codex" || n.starts_with("codex-"))
}

/// Where Claude Code keeps what belongs to a person.
fn claude_dir(told: Option<&str>) -> Option<PathBuf> {
    let var = |name: &str| std::env::var_os(name).filter(|v| !v.is_empty()).map(PathBuf::from);
    let told = told.filter(|t| !t.is_empty()).map(PathBuf::from);
    told.or_else(|| var("CLAUDE_CONFIG_DIR")).or_else(|| Some(var("HOME")?.join(".claude")))
}

/// Whether a session of Claude Code has ever had a subagent. It writes down what each of them does.
fn has_subagents(session: &str, env: &Value) -> bool {
    let projects = claude_dir(env["CLAUDE_CONFIG_DIR"].as_str()).map(|d| d.join("projects"));
    let all = projects.and_then(|d| std::fs::read_dir(d).ok()).into_iter().flatten().flatten();
    let mut of = all.map(|project| project.path().join(session).join("subagents"));
    of.any(|dir| std::fs::read_dir(dir).is_ok_and(|mut d| d.next().is_some()))
}

/// Whether these settings have a hook before commands that is not ours.
fn has_other_hook(settings: &Value) -> bool {
    let is_ours = |h: &Value| relay::is_hook(h["command"].as_str().unwrap_or_default());
    let for_commands = |entry: &&Value| {
        let tools = entry["matcher"].as_str().unwrap_or_default();
        tools.is_empty() || tools.contains("Bash") || tools.contains('*')
    };
    let entries = settings["hooks"]["PreToolUse"].as_array().into_iter().flatten();
    let mut hooks =
        entries.filter(for_commands).flat_map(|e| e["hooks"].as_array().into_iter().flatten());
    *settings == Value::Bool(true) || hooks.any(|h| !is_ours(h))
}

impl Core {
    /// The agent that runs this command, or `None` for a person.
    pub fn caller(&mut self, args: &Value, env: &Value) -> Who {
        // Full Codex metadata is authoritative, even after the hook's call id
        // has expired. Older clients may send just an id, as Claude Code does.
        let codex_thread = relay::ON
            && env["CFORK_HARNESS"] == "codex"
            && env["CODEX_THREAD_ID"].as_str().is_some_and(|s| !s.is_empty());
        if !codex_thread
            && let Some(call) = args["call"].as_str()
            && let Some((_, key)) = self.calls.iter().find(|(id, _)| id == call)
        {
            return Ok(Some(key.clone()));
        }
        let sessions = sessions(env);
        let mut around = serde_json::from_value::<Around>(env["around"].clone()).ok();
        if relay::ON
            && let Some(around) = &mut around
        {
            // A command in a namespace of its own can't look at the variables of other shells.
            for other in around.others.iter_mut().filter(|o| o.session.is_none()) {
                other.session = session_of(other.process.pid);
            }
        }
        let Some(&first) = sessions.first() else {
            return around.map_or(Ok(None), |a| self.without_variables(&a));
        };
        // Codex says which subagent it is.
        let sub = env["CODEX_THREAD_ID"].as_str().map(|thread| format!("{first}/{thread}"));
        let sub = sub.filter(|key| self.agents.contains_key(key));
        if sub.is_some() && sessions.len() == 1 {
            return Ok(sub);
        }
        let claude = env["CLAUDE_CODE_SESSION_ID"].as_str().filter(|c| sessions.contains(c));
        let key = match (claude, around) {
            (Some(claude), Some(around)) => match self.of_two(&sessions, claude, &around)? {
                Some(key) => sub.unwrap_or(key),
                None => self.of_claude(claude, &around, env)?,
            },
            _ => first.to_string(),
        };
        let is_sub = key.contains('/') && self.agents.contains_key(&key);
        if !is_sub && !self.agents.contains_key(&key) {
            self.meet(&key, env, None);
        }
        let Some(agent) = self.agents.get_mut(&key) else { return Ok(None) };
        agent.last = util::now_ms();
        if !is_sub {
            if relay::ON && agent.harness == Harness::Codex && !matches!(agent.hooks, Hooks::Seen) {
                // PreToolUse runs before either a command or an MCP request. Even
                // the first tool of an ephemeral session has identified it by now.
                agent.hooks = Hooks::Missing;
            } else if let Some(pid) = env["cli_pid"].as_u64()
                && !agent.introduced
            {
                agent.hooks = match agent.hooks {
                    Hooks::Unknown => Hooks::FirstCommand(pid as u32),
                    Hooks::FirstCommand(first) if pid != u64::from(first) => Hooks::Missing,
                    state => state,
                };
            }
            agent.ended = false;
            agent.acted = true;
            self.touch(&key);
        }
        self.learn_thread(&key, env);
        if relay::ON
            && !is_sub
            && self.is_codex(&key)
            && let Some(thread) =
                env["CODEX_THREAD_ID"].as_str().filter(|s| !s.is_empty() && *s != key)
        {
            // A missed hook must never turn a helper's change into its parent's.
            return Ok(self.subagent_key(&key, thread, "helper"));
        }
        Ok(Some(key))
    }

    /// One agent has started another one in its shell, and only one of them is Claude Code. The
    /// inner one is meant. `None` if that is Claude Code.
    fn of_two(&self, sessions: &[&str], claude: &str, around: &Around) -> Who {
        let [codex, _] = sessions[..] else { return Ok(None) };
        let lines = || around.lines.iter().map(String::as_str);
        // Up to Claude Code, or as far as it goes.
        if lines().any(is_codex) {
            return Ok(Some(codex.into()));
        }
        if around.whole || lines().any(|l| shell::signer(l).is_some()) {
            return Ok(None);
        }
        let near = lines().map(|l| self.running(l, sessions)).find(|fits| !fits.is_empty());
        match &agents(&near.unwrap_or_default())[..] {
            [one] if self.agents[one].session == claude => Ok(None),
            [one] => Ok(Some(one.clone())),
            _ => Err(GONE),
        }
    }

    /// The agent of this session of Claude Code.
    fn of_claude(&self, session: &str, around: &Around, env: &Value) -> Result<String, Unclear> {
        let main = || Ok(session.to_string());
        let sub = |id: &str| {
            let key = format!("{session}/{id}");
            self.agents.contains_key(&key).then_some(key)
        };
        if let Some(key) = around.lines.iter().find_map(|l| sub(shell::signer(l)?)) {
            return Ok(key);
        }
        // Claude Code gives its shells no terminal.
        if env["terminal"] == true && !around.whole {
            return Err(TERMINAL);
        }
        let hooked = self.agents.get(session).filter(|a| matches!(a.hooks, Hooks::Seen));
        let subs = || self.agents.values().filter(|a| a.session == session && a.sub.is_some());
        let harness = env["AI_AGENT"].as_str().is_some_and(|a| a.ends_with("_harness"));
        if harness || around.whole && around.lines.is_empty() {
            let alone = if hooked.is_some() {
                !subs().any(|a| a.live())
            } else {
                !has_subagents(session, env)
            };
            return if alone { main() } else { Err(HOOK) };
        }
        // Nothing is known of subagents either, then.
        if hooked.is_none() && has_subagents(session, env) {
            return Err(UNTOLD);
        }
        if let Some(line) = around.lines.last().filter(|_| around.whole) {
            let shell = around.inside.last().copied();
            return self.by_text(session, line, shell, &around.others);
        }
        // Of another session if an agent has started a second Claude Code without our hooks.
        let told = env["CFORK_AGENT"].as_str();
        let told = told.and_then(|t| t.strip_prefix(session)?.strip_prefix('/'));
        if let Some(key) = told.and_then(sub) {
            return Ok(key);
        }
        if subs().next().is_none() {
            return main();
        }
        if let Some(seen) = self.seen.around(&around.inside).filter(|s| s.session == session) {
            return self.of_seen(&seen, &around.others);
        }
        // It had no signature. That is how it is with those of the main agent, as long as there
        // is nobody who takes them off.
        let lost = !self.rewrites(session).programs.is_empty();
        let open = self.under_way(session).filter(|s| s.agent != session);
        let mut open = open.filter(|s| shell::may_call(&s.command));
        if told.is_some() && !lost && open.all(|s| self.is_elsewhere(s, None, &around.others)) {
            return main();
        }
        Err(GONE)
    }

    fn of_seen(&self, seen: &Seen, others: &[Given]) -> Result<String, Unclear> {
        match &seen.agent {
            Some(key) if self.agents.contains_key(key) => Ok(key.clone()),
            None if seen.doubtful => Err(GONE),
            _ => self.by_text(&seen.session, &seen.shell.line, Some(seen.shell.process), others),
        }
    }

    fn rewrites(&self, session: &str) -> crate::agents::Rewrites {
        self.agents.get(session).map(|a| a.rewrites.clone()).unwrap_or_default()
    }

    /// Whose command the shell with this command line runs, which has no signature. So it is one
    /// of the main agent, unless another hook has changed it: then that comes without one.
    fn by_text(
        &self,
        session: &str,
        line: &str,
        shell: Option<Process>,
        others: &[Given],
    ) -> Result<String, Unclear> {
        let began = shell.and_then(|s| s.since(util::now_ms()));
        let rewrites = self.rewrites(session);
        let (mut exact, mut alike, mut open) = (BTreeSet::new(), BTreeSet::new(), BTreeSet::new());
        for s in self.under_way(session) {
            // The shell was there before the command, or the command has another one.
            let early = began.is_some_and(|b| b + CLOCKS < s.since);
            if early || !shell::may_call(&s.command) || self.is_elsewhere(s, shell, others) {
                continue;
            }
            let text = s.given.as_ref().unwrap_or(&s.command);
            let known = |(a, b): &(String, String)| shell::is_given(line, &format!("{a}{text}{b}"));
            if !s.signed && shell::is_given(line, text) || rewrites.around.iter().any(known) {
                exact.insert(s.agent.clone());
            } else if shell::runs(line, text) {
                alike.insert(s.agent.clone());
            } else {
                open.insert(s.agent.clone());
            }
        }
        let lost = !rewrites.programs.is_empty();
        let mut all = exact.iter().chain(&alike).chain(&open).collect::<BTreeSet<_>>().into_iter();
        let (first, one) = (all.next(), all.next().is_none());
        match (exact.first(), alike.first()) {
            // Another one can only be it if a hook makes the very same command of something else.
            (Some(key), _) if exact.len() == 1 && alike.is_subset(&exact) => {
                let strict = || lost || self.others_may_rewrite();
                if one || !strict() { Ok(key.clone()) } else { Err(SEVERAL) }
            }
            (None, Some(key)) if one && (lost || key == session) => Ok(key.clone()),
            // No hook has told of it. So it is what a person types after `!`, unless the session
            // is older than our hooks: a subagent's may have begun before them.
            (None, None) if one && first.is_none_or(|f| f == session) => {
                let mut all = self.agents.values().filter(|a| a.session == session);
                let sure = all.all(|a| a.sub.is_none() || self.agents[session].passed_on);
                if sure { Ok(session.into()) } else { Err(UNTOLD) }
            }
            _ => Err(SEVERAL),
        }
    }

    /// The commands of a session whose shell may still run, or come. What only goes on in the
    /// background was there before, and its shell is gone.
    fn under_way<'a>(&'a self, session: &'a str) -> impl Iterator<Item = &'a Shell> {
        self.shells.iter().filter(move |s| self.is_of(s, &[session]) && !s.is_left())
    }

    /// Whether another shell runs this command, and can't run anybody else's.
    fn is_elsewhere(&self, s: &Shell, shell: Option<Process>, others: &[Given]) -> bool {
        let agent = &self.agents[&s.agent];
        let text = |s: &Shell| s.given.clone().unwrap_or_else(|| s.command.clone());
        let mine = text(s);
        let around = self.rewrites(&agent.session).around;
        let mut forms: Vec<String> = around.iter().map(|(a, b)| format!("{a}{mine}{b}")).collect();
        forms.extend((!s.signed).then(|| mine.clone()));
        let of_others = |line: &str| {
            let mut all = self.under_way(&agent.session).filter(|o| o.agent != s.agent);
            all.any(|o| shell::runs(line, &text(o)))
        };
        // It may be the shell of a command like this one that was given before.
        let now = util::now_ms();
        let later = |g: &&Given| g.process.since(now).is_none_or(|began| began + CLOCKS >= s.since);
        let is_it = |g: &Given| match shell::signer(&g.line) {
            Some(id) => s.signed && Some(id) == agent.sub.as_deref() && shell::runs(&g.line, &mine),
            // The same text may be one of an earlier session, which can't be seen everywhere.
            None => {
                g.session.as_ref() == Some(&agent.session)
                    && forms.iter().any(|f| shell::is_given(&g.line, f))
                    && !of_others(&g.line)
            }
        };
        let seen = self.seen.of(&agent.session);
        // One that has ended may have done so a moment ago, and the command is still open. Once it
        // is known whose it was the command is not.
        let signed = |s: &Seen| shell::signer(&s.shell.line).is_some();
        let open = seen.iter();
        let open = open.filter(|s| s.agent.is_none() || signed(s) || s.shell.process.is_there());
        let seen = open.map(|s| &s.shell).filter(|g| Some(g.process) != shell);
        others.iter().chain(seen).filter(later).any(is_it)
    }

    /// Called when a command of this agent is done, which still is among those that run: what it
    /// has left behind may ask later. A shell that is still there runs another one.
    pub fn settle_shells(&mut self, key: &str) {
        let Some(session) = self.agents.get(key).map(|a| a.session.clone()) else { return };
        let open = |s: &Seen| s.agent.is_none() && !s.shell.process.is_there();
        for seen in self.seen.of(&session).into_iter().filter(open) {
            let shell = seen.shell.process;
            let agent = self.by_text(&session, &seen.shell.line, Some(shell), &[]);
            self.seen.belongs(&shell, agent.ok());
        }
    }

    /// A command that is not in anybody's session. An agent can have started it without its
    /// variables, as `env -i`, `tox` and others do.
    fn without_variables(&self, around: &Around) -> Who {
        let claude = || self.agents.values().filter(|a| a.harness == Harness::Claude);
        let signer = around.lines.iter().find_map(|l| shell::signer(l));
        if let Some(agent) = signer.and_then(|id| claude().find(|a| a.sub.as_deref() == Some(id))) {
            return Ok(Some(agent.key.clone()));
        }
        let seen = self.seen.around(&around.inside);
        if let Some(seen) = seen.filter(|s| self.agents.contains_key(&s.session)) {
            return self.of_seen(&seen, &[]).map(Some);
        }
        // The shell itself still has them.
        let shells = around.lines.iter().zip(around.inside.iter().skip(1));
        for (line, process) in shells.filter(|(l, _)| l.contains("eval ")) {
            let session = session_of(process.pid).filter(|s| self.agents.contains_key(s));
            if let Some(session) = session {
                return self.by_text(&session, line, Some(*process), &[]).map(Some);
            }
        }
        Ok(None)
    }

    /// Whether Claude Code has a hook of somebody else's before commands.
    fn others_may_rewrite(&self) -> bool {
        let read = |path: &Path| match std::fs::read(path) {
            // What can't be read may have one.
            Ok(text) => serde_json::from_slice(&text).unwrap_or(Value::Bool(true)),
            Err(_) => Value::Null,
        };
        let project = self.repo.root.join(".claude");
        let mut files = vec![
            project.join("settings.json"),
            project.join("settings.local.json"),
            PathBuf::from("/etc/claude-code/managed-settings.json"),
            PathBuf::from("/Library/Application Support/ClaudeCode/managed-settings.json"),
        ];
        if let Some(own) = claude_dir(None) {
            files.push(own.join("settings.json"));
            let plugins = read(&own.join("plugins/installed_plugins.json"));
            let of = plugins["plugins"].as_object().into_iter().flat_map(|all| all.values());
            for plugin in of.flat_map(|p| p.as_array().into_iter().flatten()) {
                if let Some(at) = plugin["installPath"].as_str().map(Path::new) {
                    files.extend([
                        at.join("hooks/hooks.json"),
                        at.join(".claude-plugin/plugin.json"),
                    ]);
                }
            }
        }
        files.iter().any(|f| has_other_hook(&read(f)))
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
}
