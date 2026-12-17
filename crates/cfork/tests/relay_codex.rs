//! codex-cli 0.177.4, including a server shared by several threads.
#![cfg(all(feature = "relay", target_os = "linux"))]

mod harness;

use harness::{CFORK, Mcp, Project};
use serde_json::{Value, json};
use std::io::Write;
use std::os::unix::fs::PermissionsExt;
use std::process::Stdio;
use toml_edit::DocumentMut;

const CONFIG: &str = ".codex/config.toml";
const START: &str = "one\ntwo\nthree\n";
const LOCK: &str = ".git/cfork/codex.bash";

fn bare() -> Project {
    let p = Project::bare(&[
        ("a", START),
        ("b", "four\n"),
        ("dir/old", "bye\n"),
        (".gitignore", "out/\n"),
    ]);
    let server = include_str!("codex/app-server.py");
    let script = p.root.join("../home/server.py");
    p.put("../home/bin/codex", &format!(
        "#!/bin/sh\ncase \"$*\" in *app-server*) exec python3 '{}' \"$@\";; esac\nprintf '%s\\n' \"$@\"\n",
        script.display()
    ));
    p.put("../home/server.py", server);
    p.put("../home/.codex/config.toml", "");
    std::fs::set_permissions(
        p.root.join("../home/bin/codex"),
        std::fs::Permissions::from_mode(0o755),
    )
    .unwrap();
    p
}

fn project() -> Project {
    let p = bare();
    p.cfork(&["init", "--codex", "--no-instructions"]);
    p
}

fn hook(p: &Project, session: &str, sub: Option<&str>, event: &str, more: Value) -> Value {
    let mut input = json!({
        "session_id": session, "cwd": p.root, "hook_event_name": event,
        "transcript_path": null, "permission_mode": "default",
    });
    if let Some(thread) = sub {
        input["agent_id"] = thread.into();
        input["agent_type"] = "default".into();
    }
    input.as_object_mut().unwrap().extend(more.as_object().unwrap().clone());
    let mut c = p
        .command(CFORK)
        .args(["hook", "codex"])
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .spawn()
        .unwrap();
    writeln!(c.stdin.take().unwrap(), "{input}").unwrap();
    let out = c.wait_with_output().unwrap();
    assert!(out.status.success());
    serde_json::from_slice(&out.stdout).unwrap_or_default()
}

fn prompt(p: &Project, session: &str) {
    hook(p, session, None, "SessionStart", json!({"source": "startup"}));
    hook(p, session, None, "UserPromptSubmit", json!({"prompt": session}));
}

fn pre(p: &Project, session: &str, sub: Option<&str>, tool: &str, id: &str, cmd: &str) -> Value {
    hook(
        p,
        session,
        sub,
        "PreToolUse",
        json!({
            "tool_name":tool, "tool_use_id":id, "tool_input": {"command":cmd}
        }),
    )["hookSpecificOutput"]
        .clone()
}

fn patch(p: &Project, session: &str, id: &str, body: &str) -> String {
    let command = format!("*** Begin Patch\n{body}*** End Patch");
    let out = pre(p, session, None, "apply_patch", id, &command);
    assert_eq!(out["permissionDecision"], "deny", "{out}");
    assert!(out["updatedInput"].is_null());
    out["permissionDecisionReason"].as_str().unwrap().into()
}

fn mcp(
    m: &mut Mcp,
    session: &str,
    sub: Option<&str>,
    call: &str,
    name: &str,
    args: Value,
) -> String {
    m.ask(json!({
        "name": name, "arguments": args,
        "_meta": {"callId": call, "threadId": sub.unwrap_or(session), "sessionId":session}
    }))
}

fn author(p: &Project, n: usize, who: &str) {
    let why = p.cfork(&["why", &format!("a:{n}")]);
    assert!(why.contains(&format!(" by {who}, ")), "{why}");
}

#[test]
fn init_merges_and_removes_only_our_settings() {
    let p = bare();
    let old = "# keep\nmodel = 'my-model' # here\n[shell_environment_policy.set]\nX = 'yes'\n[mcp_servers.mine]\ncommand = 'other'\n";
    p.put(CONFIG, old);
    p.put(".codex/rules/clusterfork.rules", "# mine\n");
    let before = p.tree();
    let set = p.cfork(&["init"]);
    assert!(set.contains("cfork-relay trust"), "{set}");
    assert!(p.file("AGENTS.md").contains("apply_patch"));
    let rules = p.file(".codex/rules/clusterfork.rules");
    for name in ["cfork", "cfork-relay"] {
        assert!(rules.contains(&format!("prefix_rule(pattern = [\"{name}\"")), "{rules}");
    }
    let installed = p.file(CONFIG);
    assert!(installed.contains("# keep") && installed.contains("# here"));
    let doc: DocumentMut = installed.parse().unwrap();
    let env = &doc["shell_environment_policy"]["set"];
    assert_eq!(env["X"].as_str(), Some("yes"));
    assert_eq!(env["BASH_ENV"].as_str(), p.root.join(LOCK).to_str());
    let server = &doc["mcp_servers"]["cfork"];
    assert_eq!(server["command"].as_str(), Some(CFORK));
    assert!(
        server["env_vars"]
            .as_array()
            .unwrap()
            .iter()
            .any(|v| v.as_str() == Some("XDG_RUNTIME_DIR"))
    );
    assert_eq!(doc["mcp_servers"]["mine"]["command"].as_str(), Some("other"));
    assert!(p.file(".git/info/exclude").contains(CONFIG));
    p.cfork(&["init", "--codex"]);
    assert_eq!(p.file(CONFIG), installed);
    p.cfork(&["init", "--remove"]);
    assert_eq!(p.tree(), before);
    assert!(!p.exists(LOCK));
    p.cfork(&["init", "--codex"]);
    p.put(
        CONFIG,
        &format!(
            "{}\n# new\n[extra]\ny = 1\n",
            p.file(CONFIG)
                .replace("'yes'", "'no'")
                .replace("BASH_ENV = ", "BASH_ENV  =   ")
                .replace("[\"mcp\"]", "[ 'mcp' ]")
        ),
    );
    p.cfork(&["init", "--no-codex"]);
    let after = p.file(CONFIG);
    assert!(
        after.contains("# new") && after.contains("'no'") && after.contains("other"),
        "{after}"
    );
    assert!(!after.contains("cfork") && !after.contains("BASH_ENV"), "{after}");
    assert!(!p.exists(LOCK) && !p.exists(".codex/hooks.json"));
    assert!(!p.file(".git/info/exclude").contains(CONFIG));
}

#[test]
fn existing_bash_env_and_mcp_are_not_displaced() {
    for (old, reason) in [
        ("[shell_environment_policy]\nset = { BASH_ENV = 'old' }\n", "BASH_ENV"),
        ("[mcp_servers.cfork]\ncommand = 'mine'\n", "mcp_servers.cfork"),
        ("bad = [\n", "TOML"),
    ] {
        let p = bare();
        p.put(CONFIG, old);
        let before = p.tree();
        let err = p.fails(&["init", "--codex"]);
        assert!(err.contains(reason), "{err}");
        assert_eq!(p.tree(), before);
        assert!(!p.exists(LOCK));
        p.cfork(&["init", "--no-codex"]);
        assert_eq!(p.file(CONFIG), old);
    }
}

#[test]
fn env_from_the_person_is_not_displaced() {
    let p = bare();
    let before = p.tree();
    let out = p.command(CFORK).env("BASH_ENV", "mine").args(["init", "--codex"]).output().unwrap();
    assert!(!out.status.success() && String::from_utf8_lossy(&out.stderr).contains("BASH_ENV"));
    p.put("../home/.codex/config.toml", "shell_environment_policy.set.BASH_ENV = 'old'\n");
    assert!(p.fails(&["init"]).contains("BASH_ENV"));
    assert_eq!(p.tree(), before);
}

#[test]
fn dotted_and_inline_settings_survive() {
    for old in [
        "shell_environment_policy.set.KEY = 'value' # mine\nmcp_servers.mine.command = 'other'\n",
        "shell_environment_policy = { set = { KEY = 'value' } } # mine\nmcp_servers = { mine = { command = 'other' } }\n",
    ] {
        let p = bare();
        p.put(CONFIG, old);
        p.cfork(&["init"]);
        let s = p.file(CONFIG);
        assert!(s.contains("# mine"));
        let doc = s.parse::<DocumentMut>().unwrap();
        assert_eq!(doc["mcp_servers"]["cfork"]["command"].as_str(), Some(CFORK));
        assert_eq!(doc["shell_environment_policy"]["set"]["KEY"].as_str(), Some("value"));
        p.put(CONFIG, &format!("{s}\n[extra]\ny = 1\n"));
        p.cfork(&["init", "--remove"]);
        let after = p.file(CONFIG);
        assert!(!after.contains("BASH_ENV") && !after.contains("cfork"), "{after}");
        assert!(
            after.contains("# mine") && after.contains("other") && after.contains("extra"),
            "{after}"
        );
    }
}

#[test]
fn launch_trust_and_doctor_check_the_lock() {
    let p = project();
    assert!(p.fails(&["codex", "exec", "hi"]).contains("trust --folder"));
    let saved = p.cfork(&["trust", "--folder", "--always"]);
    assert!(p.exists("../home/.config/cfork-relay/codex-hooks-trusted"));
    assert!(!p.exists("../home/.config/cfork/codex-hooks-trusted"));
    assert!(saved.contains("cfork-relay trust --undo"), "{saved}");
    let out = p.cfork(&["codex", "exec", "hi"]);
    assert!(
        out.contains("hooks.state=") && out.contains("pre_tool_use:0:0") && !out.contains("bypass")
    );
    p.sound();
    let err =
        p.fails(&["codex", "-c", "shell_environment_policy.set.BASH_ENV='other'", "exec", "hi"]);
    assert!(err.contains("BASH_ENV"), "{err}");
    p.put(LOCK, ":\n");
    assert!(p.fails(&["codex", "exec", "hi"]).contains("BASH_ENV"));
    let doctor = p.command(CFORK).arg("doctor").output().unwrap();
    assert!(
        !doctor.status.success() && String::from_utf8_lossy(&doctor.stdout).contains("BASH_ENV")
    );
    let out = pre(&p, "one", None, "Bash", "test", "echo x > a");
    assert_eq!(out["permissionDecision"], "deny");
    p.cfork(&["trust", "--undo", "--always"]);
    assert!(!p.exists("../home/.config/cfork-relay/codex-hooks-trusted"));
    assert!(!p.file("../home/.codex/config.toml").contains("trusted_hash"));
}

#[test]
fn bash_does_not_depend_on_hooks() {
    let p = project();
    // The first workspace-write command cannot create the SSH copies in .git.
    for entry in std::fs::read_dir("/etc/ssh/ssh_config.d").into_iter().flatten().flatten() {
        let path = entry.path();
        if path.extension().is_some_and(|e| e == "conf")
            && let Ok(src) = std::fs::read(&path)
        {
            let copy = p.root.join(".git/cfork/ssh").join(entry.file_name());
            assert!(std::fs::read(copy).is_ok_and(|bytes| bytes == src));
        }
    }
    p.put("out/exists", "");
    for mode in ["-c", "-lc"] {
        for command in ["echo bad > a", "sh -c 'echo bad > a'", "(echo bad > a) & wait"] {
            // No hook response, as when a hook crashed, was skipped or timed out.
            let output = p
                .command("/bin/bash")
                .env("BASH_ENV", p.root.join(LOCK))
                .args([mode, command])
                .output()
                .unwrap();
            assert!(String::from_utf8_lossy(&output.stderr).contains("Read-only"), "{output:?}");
        }
    }
    let result = p
        .command("/bin/bash")
        .env("BASH_ENV", p.root.join(LOCK))
        .args(["-c", "echo writable > out/test && cfork --version && cfork-relay --version"])
        .output()
        .unwrap();
    assert!(result.status.success(), "{result:?}");
    assert_eq!(String::from_utf8_lossy(&result.stdout).matches("-relay").count(), 2);
    assert_eq!(p.file("out/test"), "writable\n");
    let script = p.file(LOCK).replace(CFORK, "/no/such/program");
    p.put(LOCK, &script);
    let status = p
        .command("bash")
        .env("BASH_ENV", p.root.join(LOCK))
        .args(["-c", "echo bad > a"])
        .output()
        .unwrap();
    assert!(!status.status.success());
    assert_eq!(p.file("a"), START);
}

#[test]
fn all_files_one_request_and_never_twice() {
    let p = project();
    prompt(&p, "First");
    let body = "*** Update File: a\n@@\n+more\n*** Add File: dir/new\n+new\n*** Delete File: dir/old\n*** Update File: b\n*** Move to: dir/c\n@@\n-four\n+FOUR\n";
    let apply = || patch(&p, "First", "exec-1", body);
    let said = apply();
    assert!(said.contains("Done"), "{said}");
    assert_eq!(p.file("a"), "one\ntwo\nthree\nmore\n");
    assert_eq!(p.file("dir/new"), "new\n");
    assert!(!p.exists("dir/old") && !p.exists("b"));
    assert_eq!(p.file("dir/c"), "FOUR\n");
    let log = p.cfork(&["log"]);
    for line in log.lines().filter(|l| !l.is_empty()) {
        assert!(line.contains("first"), "{log}");
    }
    assert!(apply().contains("Done"));
    p.restart();
    assert!(apply().contains("Done"));
    assert_eq!(p.cfork(&["log"]), log);
    let append = || patch(&p, "First", "exec-2", "*** Update File: a\n@@\n+end\n");
    assert!(append().contains("Done"));
    hook(
        &p,
        "First",
        None,
        "PostToolUse",
        json!({
            "tool_name": "apply_patch", "tool_use_id": "exec-2",
            "tool_input": {"command":"*** Begin Patch\n*** Update File: a\n@@\n+end\n*** End Patch"},
            "tool_response": "Exit code: 0"
        }),
    );
    p.restart();
    assert!(append().contains("Done"));
    assert_eq!(p.file("a").matches("end").count(), 1);
    p.sound();
}

#[test]
fn a_bad_last_part_leaves_no_first_part() {
    let p = project();
    p.put("out/data", "ignored\n");
    p.put("../outside", "outside\n");
    std::os::unix::fs::symlink(p.root.join(".."), p.root.join("link")).unwrap();
    for (part, why) in [
        ("*** Update File: b\n@@\n-no_match\n+x\n", "lines"),
        ("*** Delete File: missing\n", "does not exist"),
        ("*** Delete File: ../outside\n", "outside"),
        ("*** Update File: b\n*** Move to: link/outside\n", "outside"),
        ("*** Add File: out/more\n+ignored\n", "ignored"),
        ("*** Delete File: out/data\n", "ignored"),
        ("*** Update File: b\n*** Move to: out/c\n", "ignored"),
        ("*** Add File: b\n+exists\n", "exists"),
        ("*** Update File: b\n*** Move to: dir/old\n", "exists"),
        ("*** Add File: .git/config\n+bad\n", "Git"),
    ] {
        let log = p.cfork(&["log"]);
        let body = format!("*** Update File: a\n@@\n-one\n+ONE\n{part}");
        let said = patch(&p, "First", part, &body);
        assert!(said.contains("Nothing") && said.contains(why), "{said}");
        assert_eq!(p.file("a"), START);
        assert_eq!(p.file("../outside"), "outside\n");
        assert_eq!(p.file("out/data"), "ignored\n");
        assert_eq!(p.cfork(&["log"]), log);
    }
    let out = pre(&p, "First", None, "apply_patch", "bad", "nonsense");
    assert_eq!(out["permissionDecision"], "deny");
    p.sound();
}

#[test]
fn stale_context_merges_but_a_late_clash_rolls_back() {
    let p = project();
    prompt(&p, "First");
    let mut m = p.mcp_of(p.command(CFORK));
    pre(&p, "First", None, "mcp__cfork__read", "r", "");
    assert!(mcp(&mut m, "First", None, "r", "read", json!({"path":"a"})).contains("two"));
    p.put("a", "one\nTWO\nthree\n");
    let said = patch(&p, "First", "one", "*** Update File: a\n@@\n-one\n+ONE\n two\n");
    assert!(said.contains("Done"), "{said}");
    assert_eq!(p.file("a"), "ONE\nTWO\nthree\n");
    author(&p, 1, "first");
    let before = p.cfork(&["log"]);
    let said =
        patch(&p, "First", "two", "*** Add File: new\n+x\n*** Update File: a\n@@\n-two\n+other\n");
    assert!(said.contains("clash"), "{said}");
    assert!(!p.exists("new"));
    assert_eq!(p.file("a"), "ONE\nTWO\nthree\n");
    assert_eq!(p.cfork(&["log"]), before);
    p.restart();
    assert_eq!(p.cfork(&["log"]), before);
    assert!(patch(&p, "First", "fresh", "*** Update File: a\n@@\n-TWO\n+2\n").contains("Done"));
    p.sound();
}

#[test]
fn two_threads_and_a_helper_share_one_server() {
    let p = project();
    let mut m = p.mcp_of(p.command(CFORK));
    prompt(&p, "First");
    prompt(&p, "Second");
    // T3's ephemeral helpers don't get branches just for a prompt. Here a
    // subagent's tool is the very first tool of the session.
    let calls = [
        ("First", Some("helper-id"), "s", "three", "3"),
        ("Second", None, "a", "two", "2"),
        ("First", None, "a", "one", "1"),
    ];
    for (session, sub, id, ..) in calls {
        assert!(pre(&p, session, sub, "mcp__cfork__edit", id, "").is_null());
    }
    for (session, sub, id, old, new) in calls.into_iter().rev() {
        let args = json!({"path":"a","old_string":old,"new_string":new});
        let said = mcp(&mut m, session, sub, id, "edit", args);
        assert!(said.contains("edited"), "{said}");
    }
    assert_eq!(p.file("a"), "1\n2\n3\n");
    author(&p, 1, "first");
    author(&p, 2, "second");
    author(&p, 3, "first/helper");
    // Even if no PreToolUse arrived for this particular call, _meta
    // distinguishes it from the parent and the other thread.
    let said = mcp(
        &mut m,
        "Second",
        Some("new-id"),
        "e",
        "edit",
        json!({"path":"a","old_string":"2","new_string":"second"}),
    );
    assert!(said.contains("edited"), "{said}");
    author(&p, 2, "second/helper");
    let cmd = "cfork-relay edit a --old 3 --new three";
    assert!(pre(&p, "First", Some("helper-id"), "Bash", "shell", cmd).is_null());
    let out = p
        .command("bash")
        .env("BASH_ENV", p.root.join(LOCK))
        .env("CODEX_SESSION_ID", "First")
        .env("CODEX_THREAD_ID", "helper-id")
        .args(["-c", cmd])
        .output()
        .unwrap();
    assert!(out.status.success(), "{out:?}");
    let out = pre(
        &p,
        "First",
        Some("helper-id"),
        "apply_patch",
        "p",
        "*** Begin Patch\n*** Update File: a\n@@\n-three\n+THREE\n*** End Patch",
    );
    assert_eq!(out["permissionDecision"], "deny");
    assert_eq!(p.file("a"), "1\nsecond\nTHREE\n");
    author(&p, 3, "first/helper");
    assert!(!p.cfork(&["status"]).contains("no hook events"));
    p.sound();
}

#[test]
fn no_hooks_is_a_refusal_on_the_first_request_and_visible_to_the_person() {
    let p = project();
    let mut m = p.mcp_of(p.command(CFORK));
    let args = json!({"path":"a", "content":"bad"});
    let said = mcp(&mut m, "Lost", None, "w", "write", args);
    assert!(said.contains("no hook events") && said.contains("cfork-relay trust"), "{said}");
    for command in [
        &["edit", "a", "--old", "one", "--new", "bad"][..],
        &["rm", "a"],
        &["mv", "a", "x"],
        &["run", "--", "touch", "new"],
    ] {
        let out = p
            .command(CFORK)
            .env("CODEX_SESSION_ID", "Other")
            .env("CODEX_THREAD_ID", "Other")
            .args(command)
            .output()
            .unwrap();
        assert!(
            !out.status.success()
                && String::from_utf8_lossy(&out.stderr).contains("no hook events"),
            "{out:?}"
        );
    }
    assert_eq!(p.file("a"), START);
    assert!(!p.exists("new"));
    for command in ["status", "doctor"] {
        let said = p.cfork(&[command]);
        assert_eq!(said.matches("no hook events").count(), 2, "{said}");
    }
    // No earlier SessionStart or prompt is required. A hook for the very
    // first call clears a warning, including for a helper.
    pre(&p, "Lost", Some("sub"), "mcp__cfork__write", "w2", "");
    let said =
        mcp(&mut m, "Lost", Some("sub"), "w2", "write", json!({"path":"new", "content":"ok"}));
    assert!(said.contains("created"), "{said}");
    let said = patch(&p, "Other", "p", "*** Delete File: b\n");
    assert!(said.contains("Done"), "{said}");
    assert!(!p.cfork(&["status"]).contains("no hook events"));
    p.sound();
}

#[test]
fn a_patch_is_denied_even_when_the_daemon_cannot_answer() {
    let p = project();
    p.cfork(&["stop"]);
    // No daemon can be started from a confined process.
    let input = json!({
        "session_id":"First", "cwd":p.root, "hook_event_name":"PreToolUse",
        "tool_name":"apply_patch", "tool_use_id":"id",
        "tool_input":{"command":"*** Begin Patch\n*** Delete File: a\n*** End Patch"}
    });
    let mut child = p
        .command(CFORK)
        .arg("confine")
        .arg(&p.root)
        .args(["--", CFORK, "hook", "codex"])
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .spawn()
        .unwrap();
    writeln!(child.stdin.take().unwrap(), "{input}").unwrap();
    let output = child.wait_with_output().unwrap();
    let result: Value = serde_json::from_slice(&output.stdout).unwrap();
    assert_eq!(result["hookSpecificOutput"]["permissionDecision"], "deny");
    assert_eq!(p.file("a"), START);
    p.restart();
    assert_eq!(p.file("a"), START);
}

#[test]
fn an_unwritable_destination_stops_the_whole_patch() {
    let p = project();
    let dir = p.root.join("dir");
    std::fs::set_permissions(&dir, std::fs::Permissions::from_mode(0o555)).unwrap();
    // root may have CAP_DAC_OVERRIDE. A Unix socket is never a regular file.
    let _socket = std::os::unix::net::UnixListener::bind(p.root.join("socket")).unwrap();
    let before = p.cfork(&["log"]);
    let first = "*** Update File: a\n@@\n-one\n+ONE\n";
    if rustix::fs::access(&dir, rustix::fs::Access::WRITE_OK).is_err() {
        let body = format!("{first}*** Add File: dir/new\n+new\n");
        let reason = patch(&p, "First", "id", &body);
        assert!(reason.contains("Cannot write"), "{reason}");
    }
    std::fs::set_permissions(&dir, std::fs::Permissions::from_mode(0o755)).unwrap();
    let body = format!("{first}*** Add File: socket\n+hello\n");
    let reason = patch(&p, "First", "socket", &body);
    assert!(reason.contains("regular file"), "{reason}");
    assert_eq!(p.cfork(&["log"]), before);
    assert_eq!(p.file("a"), START);
    assert!(!p.exists("dir/new"));
    p.sound();
}

#[test]
fn a_stale_delete_is_refused_and_a_noop_is_remembered() {
    let p = project();
    let mut m = p.mcp_of(p.command(CFORK));
    prompt(&p, "First");
    pre(&p, "First", None, "mcp__cfork__read", "r", "");
    assert!(mcp(&mut m, "First", None, "r", "read", json!({"path":"a"})).contains("one"));
    let noop = "*** Update File: b\n@@\n-four\n+four\n";
    assert!(patch(&p, "First", "noop", noop).contains("Done"));
    p.put("a", "new work\n");
    let reason = patch(&p, "First", "delete", "*** Delete File: a\n");
    assert!(reason.contains("changed since"), "{reason}");
    assert_eq!(p.file("a"), "new work\n");
    p.put("b", "changed\n");
    p.restart();
    assert!(patch(&p, "First", "noop", noop).contains("Done"));
    assert_eq!(p.file("b"), "changed\n");
    p.sound();
}
