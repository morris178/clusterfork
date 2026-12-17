//! A temporary project and a stand-in for Claude Code 2.1.347: which hooks run when, what they
//! are given, and when Edit and Write refuse, as found out with the real one.

#![allow(dead_code, reason = "each test file uses its part")]

use rustix::fs::{CWD, RenameFlags};
use serde_json::{Value, json};
use std::collections::BTreeMap;
use std::io::{BufRead, BufReader, Write};
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};
use std::sync::Mutex;
use std::sync::atomic::{AtomicU32, Ordering};
use std::sync::mpsc::{Receiver, channel};
use std::time::{Duration, Instant};

pub const CFORK: &str = env!("CARGO_BIN_EXE_cfork");
static COUNT: AtomicU32 = AtomicU32::new(0);

pub struct Project {
    _dir: tempfile::TempDir,
    pub root: PathBuf,
    home: PathBuf,
    /// What agents' tools replaced, and what they thought it was.
    replaced: Mutex<Vec<(PathBuf, Option<String>)>>,
}

/// Never with the program `kill` and a group: Ubuntu 24.04 has one that takes `-123` for `-1`, and
/// that is every process of whoever runs these tests.
pub fn kill(pid: impl AsRef<str>) {
    use rustix::process::{Pid, Signal, kill_process};
    if let Some(pid) = pid.as_ref().trim().parse().ok().and_then(Pid::from_raw) {
        let _ = kill_process(pid, Signal::KILL);
    }
}

/// Whether there is such a process, also where there is no `/proc`.
pub fn runs(pid: impl AsRef<str>) -> bool {
    let pid = pid.as_ref().trim().parse().ok().and_then(rustix::process::Pid::from_raw);
    pid.is_some_and(|p| rustix::process::test_kill_process(p).is_ok())
}

/// Whether cfork does without `/proc` here: on macOS, and when `like-macos.sh` runs the tests. For
/// tests of what cannot be found out then.
pub fn without_proc() -> bool {
    cfg!(target_os = "macos") || std::env::var_os("CFORK_LIKE_MACOS").is_some()
}

/// Programs that differ on macOS, as a name and a script to put in their place.
fn stand_ins() -> Vec<(&'static str, &'static str)> {
    if cfg!(target_os = "macos") {
        // Commands in the tests are as agents on Linux wrote them. Its own `sed` wants a word
        // after `-i`.
        let sed = "if [ \"$1\" = -i ]; then shift; exec /usr/bin/sed -i '' \"$@\"; fi\n\
                   exec /usr/bin/sed \"$@\"";
        return vec![("sed", sed)];
    }
    if std::env::var_os("CFORK_LIKE_MACOS").is_some() {
        // Its `make` goes by whole seconds: what was built in one is as new as all of it. Only
        // what was built gets another time, because cfork would notice it with the sources.
        let make = "find . -type f '(' -name '*.o' -o -perm -100 ')' -printf '%Ts %p\\n' |\n\
                    while read -r time file; do touch -c -d \"@$time.999999999\" \"$file\"; done\n\
                    exec /usr/bin/make \"$@\"";
        // Its `ps` shows the end of a line as `\012`, and what is not ASCII in the same way. The
        // one of Linux makes it a space.
        let ps = r#"case " $* " in *" ppid= "*) ;; *) exec /usr/bin/ps "$@" ;; esac
exec python3 -ISc '
import os, sys
for pid in filter(str.isdigit, os.listdir("/proc")):
    try:
        line = open(f"/proc/{pid}/cmdline", "rb").read().rstrip(b"\0").replace(b"\0", b" ")
        parent = open(f"/proc/{pid}/stat").read().rpartition(") ")[2].split()[1]
    except OSError:
        continue
    text = "".join(chr(b) if 32 <= b < 127 else f"\\{b:03o}" for b in line)
    print(f"{pid:>5} {parent:>5} {text}")
'"#;
        return vec![("make", make), ("ps", ps)];
    }
    vec![]
}

pub fn wait_for(mut done: impl FnMut() -> bool, time: Duration) {
    let until = Instant::now() + time;
    while !done() {
        assert!(Instant::now() < until, "gave up waiting");
        std::thread::sleep(Duration::from_millis(20));
    }
}

impl Project {
    /// As Claude Code writes: a temporary file put in place in one step. A save between its
    /// reading and its writing is gone before Clusterfork could know of it, so what was replaced
    /// is kept, see `overwritten`.
    fn replace(&self, at: &str, before: Option<&str>, text: &str) {
        let n = COUNT.fetch_add(1, Ordering::Relaxed);
        let tmp = format!("{at}.tmp.{}.{n}", std::process::id());
        std::fs::write(&tmp, text).unwrap();
        if rustix::fs::renameat_with(CWD, &tmp, CWD, at, RenameFlags::EXCHANGE).is_err() {
            return std::fs::rename(&tmp, at).unwrap();
        }
        let old = self.home.join(format!("replaced{n}"));
        std::fs::rename(&tmp, &old).unwrap();
        self.replaced.lock().unwrap().push((old, before.map(String::from)));
    }

    /// Saves an agent's tool destroyed without having read them: nobody's fault but theirs.
    pub fn overwritten(&self) -> Vec<String> {
        let all = self.replaced.lock().unwrap();
        let found = all.iter().filter_map(|(old, before)| {
            let old = std::fs::read_to_string(old).unwrap();
            (Some(&old) != before.as_ref()).then_some(old)
        });
        found.collect()
    }

    /// With Clusterfork set up, but without its instructions, to keep logs short.
    pub fn new(files: &[(&str, &str)]) -> Project {
        let p = Project::bare(files);
        p.cfork(&["init", "--no-instructions", "--no-codex"]);
        p
    }

    pub fn bare(files: &[(&str, &str)]) -> Project {
        let p = Project::empty();
        for (path, text) in files {
            p.put(path, text);
        }
        p.git(&["add", "-A"]);
        p.git(&["commit", "-qm", "base"]);
        p
    }

    /// A repository without a commit.
    pub fn empty() -> Project {
        let dir = tempfile::tempdir().unwrap();
        let base = dir.path().canonicalize().unwrap();
        let (root, home) = (base.join("project"), base.join("home"));
        std::fs::create_dir_all(&root).unwrap();
        std::fs::create_dir_all(home.join("run")).unwrap();
        std::fs::create_dir_all(home.join("bin")).unwrap();
        std::fs::create_dir_all(home.join("shell-snapshots")).unwrap();
        std::fs::write(home.join("shell-snapshots/snapshot-bash-1.sh"), ":\n").unwrap();
        for (name, script) in [("pnpm", ""), ("npx", "")].into_iter().chain(stand_ins()) {
            use std::os::unix::fs::PermissionsExt;
            let at = home.join("bin").join(name);
            std::fs::write(&at, format!("#!/bin/sh\n{script}\n")).unwrap();
            std::fs::set_permissions(&at, std::fs::Permissions::from_mode(0o755)).unwrap();
        }
        if cfg!(feature = "relay") {
            // As `install-relay.sh` makes it.
            std::os::unix::fs::symlink(CFORK, home.join("bin/cfork-relay")).unwrap();
        }
        let p = Project { _dir: dir, root, home, replaced: Mutex::default() };
        p.git(&["init", "-q", "-b", "main"]);
        p.git(&["config", "user.name", "Test"]);
        p.git(&["config", "user.email", "test@example.com"]);
        p
    }

    pub fn command(&self, program: &str) -> Command {
        let path = std::env::var("PATH").unwrap();
        let bin = Path::new(CFORK).parent().unwrap().display();
        let mut c = Command::new(program);
        c.current_dir(&self.root)
            .env_clear()
            .env("PATH", format!("{bin}:{}:{path}", self.home.join("bin").display()))
            .env("HOME", &self.home)
            .env("USER", "hana")
            .env("XDG_CACHE_HOME", self.home.join("cache"))
            .env("XDG_RUNTIME_DIR", self.home.join("run"))
            .envs(std::env::var_os("CFORK_LIKE_MACOS").map(|v| ("CFORK_LIKE_MACOS", v)));
        c
    }

    fn output(&self, program: &str, args: &[&str]) -> (bool, String, String) {
        let out = self.command(program).args(args).output().unwrap();
        let text = |b: Vec<u8>| String::from_utf8_lossy(&b).to_string();
        (out.status.success(), text(out.stdout), text(out.stderr))
    }

    pub fn git(&self, args: &[&str]) -> String {
        let (ok, out, err) = self.output("git", args);
        assert!(ok, "git {args:?}: {err}");
        out
    }

    pub fn cfork(&self, args: &[&str]) -> String {
        let (ok, out, err) = self.output(CFORK, args);
        assert!(ok, "cfork {args:?}: {out}{err}");
        out
    }

    pub fn fails(&self, args: &[&str]) -> String {
        let (ok, out, err) = self.output(CFORK, args);
        assert!(!ok, "cfork {args:?} should have failed: {out}");
        err
    }

    pub fn file(&self, path: &str) -> String {
        std::fs::read_to_string(self.root.join(path)).unwrap_or_else(|e| panic!("{path}: {e}"))
    }

    pub fn exists(&self, path: &str) -> bool {
        self.root.join(path).exists()
    }

    pub fn put(&self, path: &str, text: &str) {
        let at = self.root.join(path);
        std::fs::create_dir_all(at.parent().unwrap()).unwrap();
        std::fs::write(at, text).unwrap();
    }

    /// Everything in the folder but `.git`.
    pub fn tree(&self) -> String {
        fn walk(dir: &Path, out: &mut BTreeMap<PathBuf, String>) {
            for e in std::fs::read_dir(dir).unwrap().flatten() {
                let p = e.path();
                if p.is_dir() {
                    if p.file_name().unwrap() != ".git" {
                        walk(&p, out);
                    }
                } else {
                    out.insert(
                        p.clone(),
                        String::from_utf8_lossy(&std::fs::read(&p).unwrap()).into(),
                    );
                }
            }
        }
        let mut all = BTreeMap::new();
        walk(&self.root, &mut all);
        format!("{all:#?}").replace("\\n", "\n")
    }

    /// What the log file holds, without asking the daemon and so without making it look.
    pub fn log_text(&self) -> String {
        let read =
            |n: &str| std::fs::read(self.root.join(".git/cfork").join(n)).unwrap_or_default();
        String::from_utf8_lossy(&[read("log.db"), read("log.db-wal")].concat()).into()
    }

    pub fn pid(&self) -> String {
        std::fs::read_to_string(self.root.join(".git/cfork/pid")).unwrap()
    }

    pub fn restart(&self) {
        self.cfork(&["stop"]);
        self.cfork(&["status"]);
    }

    pub fn sound(&self) {
        let (ok, out, err) = self.output(CFORK, &["doctor"]);
        assert!(ok, "{out}{err}");
    }

    pub fn agent(&self, prompt: &str) -> Agent<'_> {
        self.agent_with(prompt, None)
    }

    /// A session of Claude Code in which none of our hooks runs.
    pub fn without_hooks(&self) -> Agent<'_> {
        let session = format!("session-{}", COUNT.fetch_add(1, Ordering::Relaxed));
        Agent { p: self, session, sub: None, t3: None, read: BTreeMap::new() }
    }

    /// In a thread of T3 Code, with its command line tool at this path.
    pub fn agent_in_t3(&self, prompt: &str, thread: &str, cli: &str) -> Agent<'_> {
        self.agent_with(prompt, Some((thread.into(), cli.into())))
    }

    fn agent_with(&self, prompt: &str, t3: Option<(String, String)>) -> Agent<'_> {
        let session = format!("session-{}", COUNT.fetch_add(1, Ordering::Relaxed));
        let a = Agent { p: self, session, sub: None, t3, read: BTreeMap::new() };
        let hello = a.introduced(prompt);
        assert!(hello.contains("Your edits are recorded as branch"), "{hello}");
        a
    }

    pub fn mcp(&self, session: &str) -> Mcp {
        let mut command = self.command(CFORK);
        command.env("CLAUDE_CODE_SESSION_ID", session);
        self.mcp_of(command)
    }

    pub fn mcp_of(&self, mut command: Command) -> Mcp {
        command.arg("mcp").stdin(Stdio::piped()).stdout(Stdio::piped());
        let mut child = command.spawn().unwrap();
        let out = BufReader::new(child.stdout.take().unwrap());
        Mcp { child, out }
    }

    pub fn watch(&self, view: &str) -> Watch {
        let mut child =
            self.command(CFORK).args(["watch", view]).stdout(Stdio::piped()).spawn().unwrap();
        let out = BufReader::new(child.stdout.take().unwrap());
        let (tx, rx) = channel();
        std::thread::spawn(move || {
            for line in out.lines().map_while(Result::ok) {
                let _ = tx.send(serde_json::from_str::<Value>(&line).unwrap());
            }
        });
        let w = Watch { child, rx };
        assert_eq!(w.next()["number"], 0, "first the files there are");
        w
    }
}

impl Drop for Project {
    fn drop(&mut self) {
        if let Ok(pid) = std::fs::read_to_string(self.root.join(".git/cfork/pid")) {
            if std::thread::panicking() {
                let log = self.root.join(".git/cfork/daemon.log");
                eprintln!("daemon: {}", std::fs::read_to_string(log).unwrap_or_default());
            }
            kill(pid);
        }
    }
}

pub struct Watch {
    child: Child,
    rx: Receiver<Value>,
}

impl Watch {
    pub fn next(&self) -> Value {
        self.rx.recv_timeout(Duration::from_secs(60)).expect("a batch")
    }
}

impl Drop for Watch {
    fn drop(&mut self) {
        let _ = self.child.kill();
        let _ = self.child.wait();
    }
}

pub struct Mcp {
    child: Child,
    out: BufReader<std::process::ChildStdout>,
}

impl Mcp {
    pub fn call(&mut self, name: &str, args: Value) -> String {
        self.ask(json!({ "name": name, "arguments": args }))
    }

    /// With the call of the tool, as Claude Code does it.
    pub fn call_for(&mut self, name: &str, args: Value, call: &str) -> String {
        let of = json!({ "claudecode/toolUseId": call });
        self.ask(json!({ "name": name, "arguments": args, "_meta": of }))
    }

    pub fn ask(&mut self, params: Value) -> String {
        let message =
            json!({ "jsonrpc": "2.0", "id": 1, "method": "tools/call", "params": params });
        writeln!(self.child.stdin.as_mut().unwrap(), "{message}").unwrap();
        let mut line = String::new();
        self.out.read_line(&mut line).unwrap();
        let answer: Value = serde_json::from_str(&line).unwrap();
        answer["result"]["content"][0]["text"].as_str().unwrap().into()
    }
}

impl Drop for Mcp {
    fn drop(&mut self) {
        let _ = self.child.kill();
        let _ = self.child.wait();
    }
}

pub struct Agent<'a> {
    p: &'a Project,
    session: String,
    sub: Option<(String, String)>,
    /// Thread and command line tool.
    t3: Option<(String, String)>,
    /// What each file was when the harness last saw it.
    read: BTreeMap<String, String>,
}

pub struct Run {
    id: String,
    input: Value,
    child: Option<Child>,
    said: String,
}

pub struct Background {
    child: Child,
}

impl Background {
    /// As Claude Code does it at the time limit: the shell and its process group.
    pub fn kill(&mut self) {
        let group = rustix::process::Pid::from_child(&self.child);
        let _ = rustix::process::kill_process_group(group, rustix::process::Signal::KILL);
        self.child.wait().unwrap();
    }

    pub fn wait(&mut self) {
        self.child.wait().unwrap();
    }
}

impl Drop for Background {
    fn drop(&mut self) {
        self.kill();
    }
}

pub struct Call {
    id: String,
    path: String,
    input: Value,
    said: String,
}

fn note(out: &Value) -> String {
    let h = &out["hookSpecificOutput"];
    let text = h["additionalContext"].as_str().or(h["permissionDecisionReason"].as_str());
    text.or(out["reason"].as_str()).unwrap_or_default().to_string()
}

impl<'a> Agent<'a> {
    pub fn subagent(&self, kind: &str) -> Agent<'a> {
        let id = format!("sub{}", COUNT.fetch_add(1, Ordering::Relaxed));
        Agent {
            p: self.p,
            session: self.session.clone(),
            sub: Some((id, kind.into())),
            t3: self.t3.clone(),
            read: BTreeMap::new(),
        }
    }

    pub fn hook(&self, event: &str, more: Value) -> Value {
        let mut input =
            json!({ "session_id": self.session, "cwd": self.p.root, "hook_event_name": event });
        input.as_object_mut().unwrap().extend(more.as_object().unwrap().clone());
        if let Some((id, kind)) = &self.sub {
            input["agent_id"] = id.clone().into();
            input["agent_type"] = kind.clone().into();
        }
        let start = Instant::now();
        let mut command = self.claude(CFORK, "harness");
        if let Some((thread, cli)) = &self.t3 {
            command.env("T3CODE_THREAD_ID", thread).env("T3CODE_CLI_PATH", cli);
        }
        if event == "SessionStart" && more["source"] == "startup" {
            command.env("CLAUDE_ENV_FILE", self.env_file());
        }
        let mut child =
            command.arg("hook").stdin(Stdio::piped()).stdout(Stdio::piped()).spawn().unwrap();
        child.stdin.take().unwrap().write_all(input.to_string().as_bytes()).unwrap();
        let out = child.wait_with_output().unwrap();
        assert!(out.status.success(), "a hook never fails");
        // For `load.sh`: what an agent waits, the start of the process included.
        if let Some(file) = std::env::var_os("CFORK_TIMES") {
            let mut file = std::fs::File::options().create(true).append(true).open(file).unwrap();
            file.write_all(format!("{event} {}\n", start.elapsed().as_micros()).as_bytes())
                .unwrap();
        }
        if out.stdout.is_empty() {
            Value::Null
        } else {
            serde_json::from_slice(&out.stdout).unwrap()
        }
    }

    fn env_file(&self) -> PathBuf {
        self.p.home.join(format!("{}.sh", self.session))
    }

    /// From now on it is a session that had begun before there was anything in front of its
    /// commands.
    pub fn began_before(&self) {
        std::fs::remove_file(self.env_file()).unwrap();
        self.hook("SessionStart", json!({ "source": "resume" }));
    }

    /// As `CFORK_SESSION` and `CFORK_AGENT` name it.
    pub fn key(&self) -> String {
        let id = self.sub.as_ref().map(|s| format!("/{}", s.0));
        format!("{}{}", self.session, id.unwrap_or_default())
    }

    fn id(&self) -> String {
        format!("toolu_{}", COUNT.fetch_add(1, Ordering::Relaxed))
    }

    fn batch(&self, id: &str, tool: &str, input: &Value, text: &str) -> String {
        note(&self.hook(
            "PostToolBatch",
            json!({ "tool_calls": [
                { "tool_name": tool, "tool_input": input, "tool_use_id": id, "tool_response": text }
            ]}),
        ))
    }

    fn pre(&self, id: &str, tool: &str, input: Value) -> Result<Value, String> {
        let out = self.hook(
            "PreToolUse",
            json!({ "tool_name": tool, "tool_input": input, "tool_use_id": id }),
        );
        if out["hookSpecificOutput"]["permissionDecision"] == "deny" {
            return Err(note(&out));
        }
        let new = &out["hookSpecificOutput"]["updatedInput"];
        Ok(if new.is_null() { input } else { new.clone() })
    }

    /// What it is told if a hook keeps this tool from running.
    pub fn refusal(&self, tool: &str, input: Value) -> Option<String> {
        self.pre(&self.id(), tool, input).err()
    }

    fn full(&self, path: &str) -> String {
        self.p.root.join(path).display().to_string()
    }

    /// Returns what the model is told besides the content.
    pub fn read(&mut self, path: &str) -> String {
        let id = self.id();
        let input = self.pre(&id, "Read", json!({ "file_path": self.full(path) })).unwrap();
        let text = std::fs::read_to_string(input["file_path"].as_str().unwrap()).unwrap();
        self.read.insert(path.into(), text.clone());
        let lines = text.split('\n').count();
        self.hook("PostToolUse", json!({
            "tool_name": "Read", "tool_input": input, "tool_use_id": id,
            "tool_response": { "type": "text", "file": { "filePath": self.full(path), "content": text,
                "numLines": lines, "startLine": 1, "totalLines": lines } },
        }));
        self.batch(&id, "Read", &input, "...")
    }

    pub fn edit(&mut self, path: &str, old: &str, new: &str) -> String {
        let call = self.before_edit(path, old, new);
        self.after_edit(call)
    }

    /// Validation and PreToolUse, as far as the write itself.
    pub fn before_edit(&mut self, path: &str, old: &str, new: &str) -> Call {
        let id = self.id();
        let input = json!({ "file_path": self.full(path), "old_string": old, "new_string": new, "replace_all": false });
        let now = std::fs::read_to_string(self.p.root.join(path)).unwrap_or_default();
        if now.matches(old).count() != 1 {
            let stale = self.read.get(path).is_some_and(|r| *r != now);
            let text = if stale {
                "<tool_use_error>File has been modified since read, either by the user or by a linter. Read it again before attempting to write it.</tool_use_error>"
            } else {
                "<tool_use_error>String to replace not found in file.</tool_use_error>"
            };
            let said = format!("{text}\n{}", self.batch(&id, "Edit", &input, text));
            return Call { id, path: String::new(), input, said };
        }
        let input = self.pre(&id, "Edit", input).unwrap();
        Call { id, path: path.into(), input, said: String::new() }
    }

    pub fn after_edit(&mut self, call: Call) -> String {
        if call.path.is_empty() {
            return call.said;
        }
        let at = call.input["file_path"].as_str().unwrap();
        let before = std::fs::read_to_string(at).unwrap();
        let (old, new) = (
            call.input["old_string"].as_str().unwrap(),
            call.input["new_string"].as_str().unwrap(),
        );
        let after = before.replacen(old, new, 1);
        self.p.replace(at, Some(&before), &after);
        let stale = self.read.get(&call.path).is_some_and(|r| *r != before);
        self.read.insert(call.path.clone(), after);
        let response = json!({ "filePath": at, "oldString": old, "newString": new, "originalFile": before,
            "userModified": false, "replaceAll": false, "staleRecovered": stale, "contentNotInModelContext": stale });
        let out = self.hook("PostToolUse", json!({
            "tool_name": "Edit", "tool_input": call.input, "tool_use_id": call.id, "tool_response": response,
        }));
        let stale = match &out["hookSpecificOutput"]["updatedToolOutput"] {
            Value::Null => stale,
            new => new["staleRecovered"] == true,
        };
        let text = if stale {
            "updated. Read it before edits that depend on surrounding content."
        } else {
            "updated."
        };
        let said = self.batch(&call.id, "Edit", &call.input, text);
        format!("{text}\n{said}")
    }

    pub fn write(&mut self, path: &str, content: &str) -> String {
        let id = self.id();
        let input = json!({ "file_path": self.full(path), "content": content });
        let now = std::fs::read_to_string(self.p.root.join(path)).ok();
        if let (Some(read), Some(now)) = (self.read.get(path), &now)
            && read != now
        {
            let text = "<tool_use_error>File has been modified since read, either by the user or by a linter. Read it again before attempting to write it.</tool_use_error>";
            return format!("{text}\n{}", self.batch(&id, "Write", &input, text));
        }
        let input = self.pre(&id, "Write", input).unwrap();
        let at = input["file_path"].as_str().unwrap();
        std::fs::create_dir_all(Path::new(at).parent().unwrap()).unwrap();
        self.p.replace(at, now.as_deref(), content);
        self.read.insert(path.into(), content.into());
        self.hook("PostToolUse", json!({
            "tool_name": "Write", "tool_input": input, "tool_use_id": id,
            "tool_response": { "type": if now.is_some() { "update" } else { "create" }, "filePath": at,
                "content": content, "originalFile": now },
        }));
        self.batch(&id, "Write", &input, "written")
    }

    pub fn start(&self, command: &str) -> Run {
        let id = self.id();
        match self.pre(&id, "Bash", json!({ "command": command })) {
            Ok(input) => self.spawn(id, input),
            Err(said) => Run { id, input: Value::Null, child: None, said },
        }
    }

    /// The person takes a while to allow it, and meanwhile something else happens.
    pub fn start_after(&self, command: &str, meanwhile: impl FnOnce()) -> Run {
        let id = self.id();
        let input = self.pre(&id, "Bash", json!({ "command": command })).unwrap();
        meanwhile();
        self.spawn(id, input)
    }

    /// A command that no hook tells of: the person has typed it after `!`, or there are no hooks.
    pub fn run_untold(&self, command: &str) -> String {
        let out = self.shell(&json!({ "command": command })).output().unwrap();
        String::from_utf8_lossy(&[out.stdout, out.stderr].concat()).into()
    }

    /// Where Claude Code keeps what the subagents of a session do.
    pub fn has_had_subagents(&self) {
        let dir = self.p.home.join(".claude/projects/-project").join(&self.session);
        std::fs::create_dir_all(dir.join("subagents")).unwrap();
        std::fs::write(dir.join("subagents/agent-a1.jsonl"), "").unwrap();
    }

    /// With a hook of the person's that changes commands and is the last to answer. So it gets its
    /// way, and what Clusterfork's made of the command is lost.
    pub fn start_rewritten(&self, command: &str, rewritten: &str) -> Run {
        let id = self.id();
        self.pre(&id, "Bash", json!({ "command": command })).unwrap();
        self.spawn(id, json!({ "command": rewritten }))
    }

    fn spawn(&self, id: String, input: Value) -> Run {
        let child =
            self.shell(&input).stdout(Stdio::piped()).stderr(Stdio::piped()).spawn().unwrap();
        Run { id, input, child: Some(child), said: String::new() }
    }

    /// What Claude Code gives to its shell. It wants to know in which directory a command ends, so
    /// the shell outlives it.
    fn line(&self, input: &Value) -> String {
        let command = input["command"].as_str().unwrap();
        let plain = |c: char| c.is_ascii_alphanumeric() || "./_-".contains(c);
        let command = if command.chars().all(plain) {
            command.into()
        } else {
            format!("'{}'", command.replace('\'', "'\"'\"'"))
        };
        let before = std::fs::read_to_string(self.env_file()).unwrap_or_default();
        let first = self.p.home.join("shell-snapshots/snapshot-bash-1.sh");
        let first = first.display();
        format!(
            "source {first} 2>/dev/null || true && {before}: && eval {command} < /dev/null && \
             pwd -P > /dev/null"
        )
    }

    pub fn finish(&self, run: Run) -> String {
        let Some(child) = run.child else { return run.said };
        let out = child.wait_with_output().unwrap();
        let text = format!(
            "{}{}",
            String::from_utf8_lossy(&out.stdout),
            String::from_utf8_lossy(&out.stderr)
        );
        let event = if out.status.success() { "PostToolUse" } else { "PostToolUseFailure" };
        self.hook(
            event,
            json!({
                "tool_name": "Bash", "tool_input": run.input, "tool_use_id": run.id,
                "tool_response": { "stdout": text, "stderr": "", "interrupted": false },
            }),
        );
        format!("{text}{}", self.batch(&run.id, "Bash", &run.input, &text))
    }

    /// With `run_in_background`: in a session of its own, with the output in a file. What ends it
    /// does not matter, no hook tells.
    pub fn background(&self, command: &str) -> Background {
        let (id, task) = (self.id(), format!("b{}", COUNT.fetch_add(1, Ordering::Relaxed)));
        let input = json!({ "command": command, "run_in_background": true });
        let input = self.pre(&id, "Bash", input).unwrap();
        let path = self.p.home.join(format!("{task}.output"));
        let file = std::fs::File::create(&path).unwrap();
        let mut shell = self.shell(&input);
        shell.stdin(Stdio::null()).stdout(file.try_clone().unwrap()).stderr(file);
        let child = shell.spawn().unwrap();
        self.hook(
            "PostToolUse",
            json!({
                "tool_name": "Bash", "tool_input": input, "tool_use_id": id,
                "tool_response": { "stdout": "", "stderr": "", "interrupted": false,
                    "backgroundTaskId": task, "backgroundOutputPath": path },
            }),
        );
        self.batch(&id, "Bash", &input, &format!("Command running in background with ID: {task}."));
        Background { child }
    }

    /// As Claude Code starts a program, for an `agent` or for the `harness` itself.
    pub fn claude(&self, program: &str, who: &str) -> Command {
        let mut c = self.command(program);
        c.env("CLAUDE_PROJECT_DIR", &self.p.root);
        c.env("CLAUDE_PID", std::process::id().to_string());
        c.env("AI_AGENT", format!("claude-code_2-1-347_{who}"));
        c
    }

    /// Each in a session of its own.
    fn shell(&self, input: &Value) -> Command {
        let mut shell = self.claude("bash", "agent");
        shell.args(["-c", &self.line(input)]);
        // SAFETY: one system call. macOS has no program for it.
        unsafe {
            std::os::unix::process::CommandExt::pre_exec(&mut shell, || {
                Ok(rustix::process::setsid().map(drop)?)
            });
        }
        shell
    }

    /// Output and notes.
    pub fn bash(&self, command: &str) -> String {
        self.finish(self.start(command))
    }

    /// For what the agent leaves running, such as a dev server.
    pub fn command(&self, program: &str) -> Command {
        let mut c = self.p.command(program);
        c.env("CLAUDE_CODE_SESSION_ID", &self.session);
        c
    }

    pub fn bash_as_agent(&self, args: &[&str]) -> String {
        let quoted: Vec<String> = args.iter().map(|a| format!("'{a}'")).collect();
        self.bash(&format!("cfork {}", quoted.join(" ")))
    }

    /// A command of cfork that does not go well, and what it says.
    pub fn fails(&self, args: &[&str]) -> String {
        let quoted: Vec<String> = args.iter().map(|a| format!("'{a}'")).collect();
        let said = self.bash(&format!("cfork {} || echo FAILED", quoted.join(" ")));
        assert!(said.contains("FAILED"), "cfork {args:?} should have failed: {said}");
        said
    }

    /// What it is told with its first prompt. For a session without hooks so far.
    pub fn introduced(&self, prompt: &str) -> String {
        self.hook("SessionStart", json!({ "source": "startup" }));
        note(&self.hook("UserPromptSubmit", json!({ "prompt": prompt })))
    }

    pub fn stop(&self) -> String {
        note(&self.hook("Stop", json!({ "stop_hook_active": false })))
    }
}
