//! Codex's hooks, as codex-cli 0.177.4 calls them. `codex/*.jsonl` is what it really sent; the
//! stand-in below does the same for cases that have to be timed.

mod harness;

use harness::{CFORK, Project, wait_for};
use serde_json::{Value, json};
use std::io::Write;
use std::path::Path;
use std::process::{Command, Stdio};
use std::sync::atomic::{AtomicU32, Ordering};
use std::time::Duration;

static COUNT: AtomicU32 = AtomicU32::new(1);

struct Codex<'a> {
    p: &'a Project,
    session: String,
    sub: Option<String>,
}

fn call(p: &Project, input: &Value) -> Value {
    let mut child = p
        .command(CFORK)
        .args(["hook", "codex"])
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .spawn()
        .unwrap();
    child.stdin.take().unwrap().write_all(input.to_string().as_bytes()).unwrap();
    let out = child.wait_with_output().unwrap();
    assert!(out.status.success());
    serde_json::from_slice(&out.stdout).unwrap_or_default()
}

/// What the model gets to read.
fn note(out: &Value) -> String {
    let said = &out["hookSpecificOutput"]["additionalContext"];
    said.as_str().or(out["reason"].as_str()).unwrap_or_default().into()
}

/// Codex's `apply_patch` for simple patches: every hunk's lines occur as they are. Nothing is
/// written if one of them does not.
fn apply(root: &Path, patch: &str) -> Result<(), String> {
    let mut done: Vec<(String, Option<String>)> = Vec::new();
    for part in patch.split("\n*** ").skip(1) {
        let (head, body) = part.split_once('\n').unwrap_or((part, ""));
        let path = head.split_once(": ").map_or("", |h| h.1).to_string();
        let text = || std::fs::read_to_string(root.join(&path)).map_err(|e| format!("{path}: {e}"));
        match head.split(' ').next() {
            Some("Add") => {
                let lines = body.lines().map(|l| format!("{}\n", l.strip_prefix('+').unwrap()));
                done.push((path, Some(lines.collect())));
            }
            Some("Delete") => {
                text()?;
                done.push((path, None));
            }
            Some("Update") => {
                let mut now = text()?;
                for hunk in format!("\n{body}\n").split("\n@@").skip(1) {
                    let lines = hunk.split_once('\n').map_or("", |h| h.1).lines();
                    let side = |skip: char| -> String {
                        let mine = lines.clone().filter(|l| !l.is_empty() && !l.starts_with(skip));
                        mine.map(|l| format!("{}\n", &l[1..])).collect()
                    };
                    let (old, new) = (side('+'), side('-'));
                    if !now.contains(&old) {
                        return Err(format!("Failed to find expected lines in {path}:\n{old}"));
                    }
                    now = now.replacen(&old, &new, 1);
                }
                done.push((path, Some(now)));
            }
            // A move belongs to the update above it.
            Some("Move") => {
                let (from, _) = done.last_mut().unwrap();
                let from = std::mem::replace(from, path);
                let mut now = std::fs::read_to_string(root.join(&from)).unwrap();
                for hunk in format!("\n{body}\n").split("\n@@\n").skip(1) {
                    let pick = |sign| hunk.lines().find_map(|l| l.strip_prefix(sign)).unwrap();
                    now = now.replacen(pick('-'), pick('+'), 1);
                }
                done.last_mut().unwrap().1 = Some(now);
                done.push((from, None));
            }
            _ => {}
        }
    }
    for (path, text) in done {
        let at = root.join(path);
        match text {
            Some(text) => {
                std::fs::create_dir_all(at.parent().unwrap()).unwrap();
                std::fs::write(at, text).unwrap();
            }
            None => std::fs::remove_file(at).unwrap(),
        }
    }
    Ok(())
}

impl<'a> Codex<'a> {
    /// Nobody has heard of it yet.
    fn bare(p: &'a Project) -> Codex<'a> {
        let n = COUNT.fetch_add(1, Ordering::Relaxed);
        let session = format!("{n:08x}-0000-7000-8000-{:012x}", std::process::id());
        Codex { p, session, sub: None }
    }

    fn new(p: &'a Project, prompt: &str) -> Codex<'a> {
        let me = Codex::bare(p);
        me.hook("SessionStart", json!({ "source": "startup" }));
        me.prompt(prompt);
        me
    }

    fn subagent(&self) -> Codex<'a> {
        let n = COUNT.fetch_add(1, Ordering::Relaxed);
        let sub = Some(format!("{n:08x}-0000-7000-8000-000000000000"));
        Codex { p: self.p, session: self.session.clone(), sub }
    }

    fn hook(&self, event: &str, more: Value) -> Value {
        let mut input = json!({
            "session_id": self.session, "cwd": self.p.root, "hook_event_name": event,
            "permission_mode": "default", "transcript_path": "/home/hana/.codex/sessions/rollout.jsonl",
        });
        input.as_object_mut().unwrap().extend(more.as_object().unwrap().clone());
        if let Some(sub) = &self.sub {
            input["agent_id"] = sub.clone().into();
            input["agent_type"] = "default".into();
        }
        call(self.p, &input)
    }

    fn prompt(&self, text: &str) -> String {
        note(&self.hook("UserPromptSubmit", json!({ "prompt": text })))
    }

    fn stop(&self) -> String {
        note(&self.hook("Stop", json!({ "stop_hook_active": false })))
    }

    fn pre(&self, tool: &str, command: &str) -> (String, String) {
        let id = format!("exec-{}", COUNT.fetch_add(1, Ordering::Relaxed));
        let more =
            json!({ "tool_name": tool, "tool_input": { "command": command }, "tool_use_id": id });
        let out = &self.hook("PreToolUse", more)["hookSpecificOutput"];
        if out["permissionDecision"] == "deny" {
            return (String::new(), out["permissionDecisionReason"].as_str().unwrap().into());
        }
        let new = out["updatedInput"]["command"].as_str();
        // Codex takes a new input with this only.
        assert!(new.is_none() || out["permissionDecision"] == "allow", "{out}");
        (id, new.unwrap_or(command).into())
    }

    fn post(&self, tool: &str, id: &str, command: &str, said: &str) -> String {
        note(&self.hook(
            "PostToolUse",
            json!({ "tool_name": tool, "tool_input": { "command": command }, "tool_use_id": id,
                "tool_response": said }),
        ))
    }

    /// What the model reads: the tool's error, or the notes.
    fn patch(&self, body: &str) -> String {
        let (id, patch) = self.pre("apply_patch", &format!("*** Begin Patch\n{body}*** End Patch"));
        if let Err(e) = apply(&self.p.root, &patch) {
            return format!("apply_patch verification failed: {e}"); // No hook hears of this.
        }
        self.post(
            "apply_patch",
            &id,
            &patch,
            "Exit code: 0\nWall time: 0 seconds\nOutput:\nSuccess.",
        )
    }

    fn change(&self, path: &str, old: &str, new: &str) -> String {
        let lines = |sign: char, text: &str| -> String {
            text.lines().map(|l| format!("{sign}{l}\n")).collect()
        };
        self.patch(&format!("*** Update File: {path}\n@@\n{}{}", lines('-', old), lines('+', new)))
    }

    fn command(&self) -> Command {
        let mut c = self.p.command("sh");
        let thread = self.sub.as_ref().unwrap_or(&self.session);
        c.env("CODEX_SESSION_ID", &self.session).env("CODEX_THREAD_ID", thread);
        c
    }

    /// Output and notes.
    fn sh(&self, command: &str) -> String {
        let (id, command) = self.pre("Bash", command);
        if id.is_empty() {
            return command;
        }
        let out = self.command().args(["-c", &command]).output().unwrap();
        let text = String::from_utf8_lossy(&[out.stdout, out.stderr].concat()).to_string();
        format!("{text}{}", self.post("Bash", &id, &command, &text))
    }
}

/// Sends a recording and does what the tools in it did.
fn replay(p: &Project, recording: &str) -> Vec<String> {
    let root = p.root.display().to_string();
    let mut notes = Vec::new();
    for line in recording.replace("{root}", &root).lines() {
        let input: Value = serde_json::from_str(line).unwrap();
        let command = input["tool_input"]["command"].as_str().unwrap_or_default();
        if input["hook_event_name"] == "PostToolUse" {
            if input["tool_name"] == "apply_patch" {
                apply(&p.root, command).unwrap();
            } else if !command.contains("apply_patch") {
                p.command("sh").args(["-c", command]).output().unwrap();
            }
        }
        notes.push(note(&call(p, &input)));
    }
    notes
}

const SRC: &[(&str, &str)] = &[
    ("src/a.py", "def one():\n    return 1\n\n\ndef two():\n    return 2\n"),
    ("src/b.py", "B = 1\n"),
    ("src/old.txt", "old\n"),
];

#[test]
fn a_recorded_session() {
    let p = Project::new(SRC);
    let notes = replay(&p, include_str!("codex/patch.jsonl"));
    // It was `codex exec --ephemeral`, which is introduced with its first step.
    let said: Vec<&String> = notes.iter().filter(|n| !n.is_empty()).collect();
    assert_eq!(said.len(), 1, "nothing about its own work: {notes:?}");
    assert!(
        said[0].contains("Your edits are recorded as branch `change-numbers-src`"),
        "{notes:?}"
    );
    assert_eq!(p.file("src/a.py"), "def one():\n    return 10\n\n\ndef two():\n    return 20\n");
    assert_eq!(p.file("src/bb.py"), "B = 2\n");
    assert!(!p.exists("src/b.py") && !p.exists("src/old.txt") && p.exists("src/c.py"));
    let log = p.cfork(&["log"]);
    let edits: Vec<&str> = log.lines().filter(|l| l.contains("src/")).collect();
    assert!(edits.iter().all(|l| l.contains("change-numbers-src")), "{log}");
    for what in ["a.py", "bb.py", "c.py", "old.txt"] {
        assert!(log.contains(what), "{what}: {log}");
    }
    let said = p.cfork(&["land", "change-numbers-src", "-m", "Change the numbers"]);
    assert!(said.contains("change-numbers-src"), "{said}");
    assert_eq!(p.git(&["show", "HEAD:src/bb.py"]), "B = 2\n");
    assert_eq!(p.git(&["status", "--short"]), "");
}

#[test]
fn recorded_subagents_have_a_name_of_their_own() {
    let p = Project::new(SRC);
    replay(&p, include_str!("codex/subagent.jsonl"));
    let log = p.cfork(&["log"]);
    let line = log.lines().find(|l| l.contains("src/sub.py")).unwrap();
    assert!(line.contains("change-numbers-src/helper"), "{log}");
}

#[test]
fn a_recorded_patch_in_the_shell() {
    let p = Project::new(SRC);
    replay(&p, include_str!("codex/shell.jsonl"));
    assert_eq!(p.file("src/h.txt"), "heredoc\n");
    let log = p.cfork(&["log"]);
    assert!(log.contains("change-numbers-src  src/h.txt created"), "{log}");
}

#[test]
fn a_patch_to_an_old_version_goes_through() {
    let p = Project::new(SRC);
    let (codex, mut claude) = (Codex::new(&p, "Document one"), p.agent("Round the numbers"));
    codex.sh("cat src/a.py");
    claude.read("src/a.py");
    claude.edit("src/a.py", "return 1\n", "return round(1)\n");
    claude.edit("src/a.py", "return 2\n", "return round(2)\n");
    // It quotes a line that is not there any more.
    let said = codex.patch(
        "*** Update File: src/a.py\n@@\n def one():\n+    \"\"\"One.\"\"\"\n     return 1\n*** Add File: src/n.py\n+N = 1\n",
    );
    assert!(!said.contains("failed"), "{said}");
    assert!(said.contains("return round(1)") && said.contains("return round(2)"), "{said}");
    assert_eq!(
        p.file("src/a.py"),
        "def one():\n    \"\"\"One.\"\"\"\n    return round(1)\n\n\ndef two():\n    return round(2)\n"
    );
    assert_eq!(p.file("src/n.py"), "N = 1\n");
    assert!(!p.cfork(&["status"]).contains("clash"));
    // It knows now, so the next patch needs no help.
    let said = codex.change("src/a.py", "    return round(2)\n", "    return round(22)\n");
    assert!(!said.contains("changed"), "{said}");
    assert!(p.file("src/a.py").contains("round(22)"));
}

#[test]
fn a_clash_is_told_and_nobodys_lines_are_lost() {
    let p = Project::new(SRC);
    let (codex, mut claude) = (Codex::new(&p, "Set one to ten"), p.agent("Set one to five"));
    codex.sh("sed -n '1,3p' src/a.py");
    claude.read("src/a.py");
    claude.edit("src/a.py", "return 1\n", "return 5\n");
    let said = codex.change("src/a.py", "    return 1\n", "    return 10\n");
    assert!(
        said.contains("To do:") && said.contains("return 5") && said.contains("return 10"),
        "{said}"
    );
    let text = p.file("src/a.py");
    assert!(text.contains("return 5") != text.contains("return 10"), "{text}");
    assert!(p.cfork(&["status"]).contains("clash"));
    let id = p.cfork(&["status"]);
    let id = id.split_whitespace().find(|w| w.starts_with('c') && w[1..].parse::<u32>().is_ok());
    let said = codex.sh(&format!("cfork yield {}", id.unwrap()));
    assert!(!p.cfork(&["status"]).contains(" clash"), "{said}");
    assert!(p.file("src/a.py").contains("return 5"));
}

#[test]
fn what_it_has_seen_comes_from_what_a_command_printed() {
    let p = Project::new(SRC);
    let (codex, mut claude) = (Codex::new(&p, "Rewrite a"), p.agent("Add three"));
    claude.read("src/a.py");
    // The file changes while the command runs, after it has printed the old one.
    let (id, command) = codex.pre("Bash", "cat src/a.py; sleep 1");
    let old = p.file("src/a.py");
    claude.edit("src/a.py", "    return 2\n", "    return 2\n\n\ndef three():\n    return 3\n");
    codex.post("Bash", &id, &command, &old);
    // It has not seen the new function, so leaving it out means nothing.
    let said = codex
        .sh("cat > src/a.py <<'E'\ndef one():\n    return 10\n\n\ndef two(x):\n    return 2\nE");
    assert!(p.file("src/a.py").contains("return 10") && p.file("src/a.py").contains("three"));
    assert!(said.contains("def three"), "{said}");

    let (id, command) = codex.pre("Bash", "cat src/b.py; sleep 1");
    claude.read("src/b.py");
    claude.edit("src/b.py", "B = 1", "B = 1\nX = 5");
    codex.post("Bash", &id, &command, "something else");
    // It writes the whole file from what it knows. The new line stays.
    codex.sh("cat > src/b.py <<'E'\nB = 7\nE");
    assert!(p.file("src/b.py").contains("X = 5"), "{}", p.file("src/b.py"));
}

#[test]
fn a_file_changed_by_others_is_not_deleted_unseen() {
    let p = Project::new(SRC);
    let (codex, mut claude) = (Codex::new(&p, "Remove old"), p.agent("Extend old"));
    codex.sh("cat src/old.txt");
    let (id, patch) =
        codex.pre("apply_patch", "*** Begin Patch\n*** Delete File: src/old.txt\n*** End Patch");
    claude.read("src/old.txt");
    claude.edit("src/old.txt", "old", "old but needed");
    apply(&p.root, &patch).unwrap();
    let said = codex.post("apply_patch", &id, &patch, "Exit code: 0\nOutput:\nSuccess.");
    let status = p.cfork(&["status"]);
    assert!(p.exists("src/old.txt") && status.contains("clash"), "{said}\n{status}");
}

#[test]
fn notes_come_with_the_next_step_and_before_the_end() {
    let p = Project::new(SRC);
    let (codex, mut claude) = (Codex::new(&p, "Look around"), p.agent("Change b"));
    codex.sh("cat src/b.py");
    codex.change("src/b.py", "B = 1\n", "B = 1\nC = 1\n");
    claude.read("src/b.py");
    claude.edit("src/b.py", "B = 1", "B = 3");
    let said = codex.sh("true");
    assert!(said.contains("B = 3"), "{said}");
    assert_eq!(codex.sh("true"), "", "once is enough");
    claude.bash("cfork tell look-around 'b is three now'");
    let said = codex.stop();
    assert!(said.contains("message from") && said.contains("b is three now"), "{said}");
    assert_eq!(codex.stop(), "");
    let said = codex.sh("cfork tell change-b 'thank you'");
    assert!(said.contains("change-b will see it"), "{said}");
    assert!(claude.bash("true").contains("message from look-around: thank you"));
}

#[test]
fn commands_know_who_calls_them() {
    let p = Project::new(SRC);
    let codex = Codex::new(&p, "Look around");
    assert!(codex.sh("cfork status").contains("look-around"));
    let you = |text: String| text.lines().find(|l| l.contains("(you")).unwrap().to_string();
    assert!(you(codex.sh("cfork status")).contains("look-around"));
    let sub = codex.subagent();
    sub.change("src/b.py", "B = 1\n", "B = 4\n");
    assert!(sub.sh("cfork tell look-around hello").contains("look-around will see it"));
    assert!(codex.sh("true").contains("message from look-around/helper: hello"));
    // Claude Code in Codex's shell has the names of both, and the other way round.
    let claude = p.agent("Help out");
    let codex_is = format!("export CODEX_SESSION_ID={0} CODEX_THREAD_ID={0}", codex.session);
    assert!(you(claude.bash(&format!("{codex_is}; cfork status"))).contains("help-out"));
    // Also if it is a subagent of the inner one.
    let program = p.root.join("../codex");
    std::fs::write(&program, "#!/bin/sh\ncfork status\n:\n").unwrap();
    let mut inner = sub.command();
    inner.env("CLAUDE_CODE_SESSION_ID", claude.key()).arg(program);
    let out = inner.output().unwrap();
    assert!(you(String::from_utf8(out.stdout).unwrap()).contains("look-around/helper"));
    assert!(codex.sh("git add -A && git commit -m x").contains("cfork land look-around"));
}

/// Each on its branch, also when they run the same command at the same moment.
#[test]
fn subagents_land_their_own_work() {
    let p = Project::new(SRC);
    let codex = Codex::new(&p, "Look around");
    let (one, two) = (codex.subagent(), codex.subagent());
    let said = one.change("src/b.py", "B = 1\n", "B = 4\n");
    assert!(said.contains("branch `look-around/helper`") && said.contains("cfork land"), "{said}");
    two.change("src/a.py", "    return 2\n", "    return 3\n");
    let go = p.root.join("../go");
    std::thread::scope(|s| {
        let land = "until [ -e ../go ]; do sleep 0.02; done; cfork land -m Mine";
        let runs = [&one, &two].map(|agent| s.spawn(move || agent.sh(land)));
        std::thread::sleep(std::time::Duration::from_millis(300));
        std::fs::write(go, "").unwrap();
        for (run, name) in
            runs.into_iter().zip(["look-around/helper as", "look-around/helper-2 as"])
        {
            let said = run.join().unwrap();
            assert!(said.contains(name) && said.contains("1 file"), "{said}");
        }
    });
    assert!(p.git(&["status", "--short"]).is_empty());
    // It hears a message before it ends, and whoever started it what comes later.
    one.change("src/b.py", "B = 4\n", "B = 5\n");
    codex.sh("cfork tell look-around/helper 'five is fine'");
    let said = note(&one.hook("SubagentStop", json!({ "stop_hook_active": false })));
    assert!(said.contains("five is fine"), "{said}");
    assert!(one.hook("SubagentStop", json!({ "stop_hook_active": true })).is_null());
    let said = codex.sh("true");
    assert!(
        said.contains("look-around/helper finished with uncommitted edits in src/b.py"),
        "{said}"
    );
    p.sound();
}

#[test]
fn an_idle_one_is_woken() {
    let p = Project::new(SRC);
    let home = p.root.parent().unwrap().join("home");
    for name in ["codex", "t3"] {
        let at = home.join("bin").join(name);
        let text = format!(
            "#!/bin/sh\necho \"$@\" > {}/{name}.new && mv {0}/{name}.new {0}/{name}.said\n",
            home.display()
        );
        p.put(&format!("../home/bin/{name}"), &text);
        std::fs::set_permissions(&at, std::os::unix::fs::PermissionsExt::from_mode(0o755)).unwrap();
    }
    let said = |name: &str| {
        let at = home.join(format!("{name}.said"));
        wait_for(|| at.exists(), Duration::from_secs(20));
        std::fs::read_to_string(at).unwrap()
    };
    let claude = p.agent("Look on");
    let codex = Codex::new(&p, "Count goats");
    assert!(claude.bash("cfork tell count-goats one").contains("with its next step"));
    assert!(codex.stop().contains("one"));
    assert_eq!(codex.stop(), "");
    let reply = claude.bash("cfork tell count-goats two");
    assert!(reply.contains("as a new turn"), "{reply}");
    let expected = format!("queue --thread {} --message [clusterfork] message from", codex.session);
    assert!(said("codex").starts_with(&expected), "{}", said("codex"));

    // In T3 Code only its commands say which thread it is in.
    let other = Codex::new(&p, "Count sheep");
    let (id, command) = other.pre("Bash", "cfork status");
    let mut run = other.command();
    run.env("T3CODE_THREAD_ID", "thread-7").env("T3CODE_CLI_PATH", home.join("bin/t3"));
    run.args(["-c", &command]).output().unwrap();
    other.post("Bash", &id, &command, "");
    other.stop();
    claude.bash("cfork tell count-sheep three");
    assert!(said("t3").starts_with("thread send thread-7 [clusterfork] message"), "{}", said("t3"));
}

/// T3 Code runs all Codex threads in one process. Which one it is shows in what was typed there.
#[test]
fn its_thread_is_found_by_the_prompt() {
    let p = Project::new(SRC);
    let home = p.root.parent().unwrap().join("home");
    let t3 = home.join("bin/t3");
    let list = r#"[{"threadId":"old","status":"completed"},{"threadId":"other","status":"running"},
        {"threadId":"mine","status":"running"},{"threadId":"twin","status":"running"}]"#;
    let show = |text: &str| {
        json!({ "thread": { "title": "Animal census" }, "messages": [
            { "role": "user", "text": text }, { "role": "assistant", "text": "Count sheep" }] })
    };
    p.put("../home/list", list);
    for (name, text) in [
        ("old", "Count  goats"),
        ("other", "Count hens"),
        ("mine", "Count  goats"),
        ("twin", "Count hens"),
    ] {
        p.put(&format!("../home/{name}"), &show(text).to_string());
    }
    let script = format!(
        "#!/bin/sh\ncd {}\ncase \"$2\" in\nlist) cat list;;\nshow) cat \"$3\";;\n\
         send) echo \"$3 $4\" >> sent;;\nesac\n",
        home.display()
    );
    p.put("../home/bin/t3", &script);
    std::fs::set_permissions(&t3, std::os::unix::fs::PermissionsExt::from_mode(0o755)).unwrap();
    let start = |text: &str| {
        let codex = Codex::bare(&p);
        let input = json!({ "session_id": codex.session, "cwd": p.root, "prompt": text,
            "hook_event_name": "UserPromptSubmit" });
        let mut child = p
            .command(CFORK)
            .args(["hook", "codex"])
            .env("T3CODE_CLI_PATH", &t3)
            .stdin(Stdio::piped())
            .stdout(Stdio::null())
            .spawn()
            .unwrap();
        child.stdin.take().unwrap().write_all(input.to_string().as_bytes()).unwrap();
        assert!(child.wait().unwrap().success());
        codex
    };
    let goats = start("[T3 Code]\n\nCount goats");
    // Named after its thread, without a command of its own.
    let named = || p.cfork(&["status"]).contains("animal-census");
    wait_for(named, Duration::from_secs(20));
    goats.stop();
    let reply = p.cfork(&["tell", "animal-census", "well done"]);
    assert!(reply.contains("as a new turn"), "{reply}");
    let sent = || std::fs::read_to_string(home.join("sent")).unwrap_or_default();
    wait_for(|| !sent().is_empty(), Duration::from_secs(20));
    assert!(sent().starts_with("mine [clusterfork] message from"), "{}", sent());
    // Two threads with the same prompt: better none than the wrong one.
    let hens = start("Count hens");
    std::thread::sleep(Duration::from_secs(1));
    hens.stop();
    assert!(p.cfork(&["tell", "count-hens", "hello"]).contains("is idle and will see it"));
}

/// `sample.jsonl` is what came from `thread/sample`, with which T3 Code has the user's next message
/// drafted after a turn.
#[test]
fn who_only_writes_a_text_is_no_agent() {
    let p = Project::new(SRC);
    let codex = Codex::new(&p, "Count goats");
    codex.sh("true");
    let recorded = include_str!("codex/sample.jsonl");
    let recorded = recorded.replace("{root}", p.root.to_str().unwrap());
    let mut calls: Vec<Value> =
        recorded.lines().map(|l| serde_json::from_str(l).unwrap()).collect();
    let end = calls.pop().unwrap();
    let mut stop = calls[1].clone();
    stop["hook_event_name"] = "Stop".into();
    stop["stop_hook_active"] = false.into();
    for c in &calls {
        assert_eq!(call(&p, c), Value::Null, "{c}");
        assert!(!p.cfork(&["status"]).contains("predict"), "{}", p.cfork(&["status"]));
    }
    let said = p.cfork(&["tell", "all", "Lunch"]);
    assert!(said.contains("count-goats") && said.lines().count() == 1, "{said}");
    assert_eq!(call(&p, &stop), Value::Null);
    assert_eq!(call(&p, &end), Value::Null);
    assert!(!p.cfork(&["status"]).contains("predict"));

    // `codex exec --ephemeral` begins in the same way. With its first step it is somebody.
    let other = Codex::bare(&p);
    let start = |event: &str| {
        json!({ "session_id": other.session, "cwd": p.root, "hook_event_name": event,
            "transcript_path": null, "source": "startup" })
    };
    assert_eq!(call(&p, &start("SessionStart")), Value::Null);
    let mut prompt = start("UserPromptSubmit");
    prompt["prompt"] = "Count sheep".into();
    assert_eq!(call(&p, &prompt), Value::Null);
    let said = other.sh("true");
    assert!(said.contains("recorded as branch `count-sheep`"), "{said}");
    assert!(!other.sh("true").contains("recorded as branch"));
    assert!(p.cfork(&["status"]).contains("count-sheep"));
}

#[test]
fn a_hidden_branch_has_its_own_folder() {
    let p = Project::new(SRC);
    let codex = Codex::new(&p, "Try something");
    codex.change("src/b.py", "B = 1\n", "B = 2\n");
    p.cfork(&["hide", "try-something"]);
    assert_eq!(p.file("src/b.py"), "B = 1\n");
    codex.change("src/b.py", "B = 2\n", "B = 3\n");
    assert_eq!(p.file("src/b.py"), "B = 1\n");
    assert!(codex.sh("cat src/b.py").contains("B = 3"));
    p.cfork(&["unhide", "try-something"]);
    assert_eq!(p.file("src/b.py"), "B = 3\n");
}

#[test]
fn init_adds_its_part_and_takes_out_no_more() {
    const HOOKS: &str = r#"{
  "description": "Ours",
  "hooks": {
    "Stop": [
      { "hooks": [{ "type": "command", "command": "./check.sh" }] }
    ]
  }
}
"#;
    let p = Project::bare(&[("AGENTS.md", "# Rules\n"), ("src/a.py", "A = 1\n")]);
    p.put(".codex/hooks.json", HOOKS);
    p.put(".codex/config.toml", "model = \"x\"\n");
    let before = p.tree();
    let said = p.cfork(&["init", "--codex"]);
    // The second where no Codex is installed.
    assert!(said.contains("/hooks") || said.contains("cannot start codex"), "{said}");
    let hooks: Value = serde_json::from_str(&p.file(".codex/hooks.json")).unwrap();
    assert_eq!(hooks["description"], "Ours");
    // The person has allowed theirs by its place in the list.
    assert_eq!(hooks["hooks"]["Stop"][0]["hooks"][0]["command"], "./check.sh");
    let ours = hooks["hooks"]["Stop"][1]["hooks"][0]["command"].as_str().unwrap();
    assert!(ours.ends_with("cfork hook codex"), "{ours}");
    assert!(p.file(".codex/rules/clusterfork.rules").contains("\"status\""));
    for file in ["AGENTS.md", "CLAUDE.md"] {
        assert_eq!(p.file(file).matches("clusterfork:start").count(), 1, "{file}");
    }
    assert!(!p.cfork(&["status"]).contains(".codex/hooks.json"), "{}", p.cfork(&["status"]));
    let doctor = p.cfork(&["doctor"]);
    assert!(doctor.contains("ok    Codex's hooks call "), "{doctor}");
    // The same again: what has been allowed stays allowed.
    p.cfork(&["init", "--codex"]);
    assert_eq!(serde_json::from_str::<Value>(&p.file(".codex/hooks.json")).unwrap(), hooks);
    p.cfork(&["init", "--remove"]);
    assert_eq!(p.tree(), before);

    p.cfork(&["init", "--codex"]);
    p.put("AGENTS.md", &format!("{}\nMore.\n", p.file("AGENTS.md")));
    let more = p.file(".codex/hooks.json").replace("./check.sh", "./other.sh");
    p.put(".codex/hooks.json", &more);
    p.cfork(&["eject"]);
    assert_eq!(p.file("AGENTS.md"), "# Rules\n\nMore.\n");
    let left = p.file(".codex/hooks.json");
    assert!(left.contains("./other.sh") && !left.contains("cfork"), "{left}");
    assert!(!p.exists(".codex/rules"));
    p.cfork(&["init", "--no-codex"]);
    assert!(!p.file(".codex/hooks.json").contains("cfork"));
}
