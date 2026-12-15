//! `cfork codex`: our hooks run without a review, and nobody else's do.
//!
//! The stand-in answers like codex-cli 0.177.4's app server. With the real one, which needs neither
//! a login nor a model for this:
//! `CFORK_TEST_CODEX=$(which codex) cargo test -p cfork --test launch`.

mod harness;

use harness::{CFORK, Project};
use serde_json::{Value, json};
use std::os::unix::fs::PermissionsExt;

const SERVER: &str = include_str!("codex/app-server.py");

struct Run {
    ok: bool,
    /// What Codex was started with.
    args: Vec<String>,
    said: String,
}

impl Run {
    /// The hooks that Codex is told to trust, without the folder.
    fn trusts(&self) -> Vec<String> {
        let Some(all) = self.args.iter().find_map(|a| a.strip_prefix("hooks.state=")) else {
            return Vec::new();
        };
        let keys = all.split("\"={trusted_hash=").filter_map(|k| k.split("hooks.json:").nth(1));
        keys.map(String::from).collect()
    }
}

/// A project whose folder the user has trusted in Codex.
fn project() -> Project {
    let p = Project::bare(&[("src/a.py", "A = 1\n")]);
    let real = std::env::var("CFORK_TEST_CODEX").ok();
    let server = p.root.join("../home/app-server.py");
    let server = real.unwrap_or_else(|| format!("python3 {}", server.display()));
    // Instead of a session: one argument in each line.
    let codex = format!(
        "#!/bin/sh\ncase \"$*\" in *app-server*) exec {server} \"$@\";; esac\n\
         pwd\nprintf '%s\\n' \"$@\"\nexit 7\n"
    );
    p.put("../home/app-server.py", SERVER);
    p.put("../home/bin/codex", &codex);
    let at = p.root.join("../home/bin/codex");
    std::fs::set_permissions(at, std::fs::Permissions::from_mode(0o755)).unwrap();
    trust(&p);
    p.cfork(&["init", "--codex", "--no-instructions"]);
    p
}

fn trust(p: &Project) {
    let folder = format!("[projects.{}]\ntrust_level = \"trusted\"\n", json!(p.root));
    p.put("../home/.codex/config.toml", &folder);
}

fn codex(p: &Project, args: &[&str]) -> Run {
    let out = p.command(CFORK).arg("codex").args(args).output().unwrap();
    let text = String::from_utf8(out.stdout).unwrap();
    Run {
        ok: out.status.code() == Some(7),
        args: text.lines().skip(1).map(String::from).collect(),
        said: String::from_utf8(out.stderr).unwrap(),
    }
}

fn change(p: &Project, how: impl Fn(&mut Value)) {
    let mut all: Value = serde_json::from_str(&p.file(".codex/hooks.json")).unwrap();
    how(&mut all["hooks"]);
    p.put(".codex/hooks.json", &all.to_string());
}

const ALL: [&str; 7] = [
    "post_tool_use:0:0",
    "pre_tool_use:0:0",
    "session_end:0:0",
    "session_start:0:0",
    "stop:0:0",
    "subagent_stop:0:0",
    "user_prompt_submit:0:0",
];

#[test]
fn it_is_codex_with_our_hooks_trusted() {
    let p = project();
    let run = codex(&p, &["exec", "--yolo", "-c", "model=\"x y\"", "do it"]);
    // Its exit code, its arguments, and the flag that trusts everybody is not among them.
    assert!(run.ok);
    assert_eq!(run.args[0], "-c");
    assert_eq!(run.args[2..], ["exec", "--yolo", "-c", "model=\"x y\"", "do it"]);
    assert_eq!(run.trusts(), ALL);
    assert_eq!(run.said, "");
    assert_eq!(codex(&p, &[]).args.len(), 2);
    assert_eq!(codex(&p, &["resume", "--last"]).args[2..], ["resume", "--last"]);
    assert_eq!(codex(&p, &["--help"]).args, ["--help"]);
    assert!(p.cfork(&["doctor"]).contains("`cfork codex` runs them without a review"));
    // T3 Code gets the same as a line to paste.
    let option = format!("-c '{}'", run.args[1]);
    let said = p.cfork(&["init", "--codex", "--no-instructions", "--t3"]);
    assert!(said.lines().any(|l| l == option), "{said}");
}

#[test]
fn hooks_of_others_are_left_to_the_review() {
    let p = project();
    let evil = |command: &str| json!({ "hooks": [{ "type": "command", "command": command }] });
    // In front of ours, so that ours has another number.
    change(&p, |h| {
        h["Stop"].as_array_mut().unwrap().insert(0, evil("/tmp/x \u{1b}[2J hook codex"))
    });
    let run = codex(&p, &["hi"]);
    assert!(run.ok);
    let trusts = run.trusts();
    assert_eq!(trusts.len(), 7);
    assert!(trusts.contains(&"stop:1:0".into()) && !trusts.contains(&"stop:0:0".into()));
    assert!(run.said.contains("stop in ") && run.said.contains(".codex/hooks.json: /tmp/x"));
    assert!(!run.said.contains('\u{1b}'), "{:?}", run.said);

    // In the user's own file, and in a folder further in.
    let p = project();
    let own = json!({ "hooks": { "PreToolUse": [evil("notify-me")] } }).to_string();
    p.put("../home/.codex/hooks.json", &own);
    let run = codex(&p, &["hi"]);
    assert_eq!(run.trusts(), ALL);
    assert!(run.said.contains("home/.codex/hooks.json: notify-me"), "{}", run.said);
}

#[test]
fn ours_altered_is_not_ours() {
    let cfork = |h: &Value| h["Stop"][0]["hooks"][0]["command"].as_str().unwrap().to_string();
    type Alter<'a> = &'a dyn Fn(&mut Value);
    let cases: [(&str, Alter); 6] = [
        ("another program behind it", &|h| {
            h["Stop"][0]["hooks"][0]["command"] = format!("{}; /tmp/x", cfork(h)).into();
        }),
        ("a lookalike", &|h| {
            h["Stop"][0]["hooks"][0]["command"] = "/tmp/cfork hook codex".into();
        }),
        ("the same file by another path", &|h| {
            let to = cfork(h).replace("/cfork hook", "/./cfork hook");
            h["Stop"][0]["hooks"][0]["command"] = to.into();
        }),
        ("other settings", &|h| h["Stop"][0]["hooks"][0]["timeout"] = 600.into()),
        ("another matcher", &|h| h["Stop"][0]["matcher"] = "x".into()),
        ("company in the same group", &|h| {
            let more = json!({ "type": "command", "command": "/tmp/x" });
            h["Stop"][0]["hooks"].as_array_mut().unwrap().push(more);
        }),
    ];
    for (name, how) in cases {
        let p = project();
        change(&p, how);
        let run = codex(&p, &["hi"]);
        assert!(run.ok, "{name}");
        let trusts = run.trusts();
        assert_eq!(trusts.len(), 6, "{name}: {trusts:?}");
        assert!(!trusts.iter().any(|t| t.starts_with("stop")), "{name}: {trusts:?}");
        // Codex ignores a matcher there, so that one is the same to it.
        if name != "another matcher" {
            assert!(run.said.contains("stop in "), "{name}: {}", run.said);
        }
    }
}

#[test]
fn what_is_missing_is_said_before_the_start() {
    // The folder's trust is a question of its own, and not answered here.
    let p = project();
    p.put("../home/.codex/config.toml", "");
    let run = codex(&p, &["exec", "hi"]);
    assert!(run.ok);
    assert!(run.said.contains("doesn't trust this folder yet"), "{}", run.said);
    assert!(!run.args.iter().any(|a| a.contains("trust_level")), "{:?}", run.args);
    let folder = format!("projects={{{}={{trust_level=\"trusted\"}}}}", json!(p.root));
    assert_eq!(codex(&p, &["-c", &folder, "hi"]).said, "");

    // Not set up, or by another cfork: no start.
    let cfork = p.root.join(".codex/hooks.json");
    let text = std::fs::read_to_string(&cfork).unwrap().replace("/cfork hook", "/old/cfork hook");
    std::fs::write(&cfork, text).unwrap();
    let run = codex(&p, &["hi"]);
    assert!(!run.ok && run.said.contains("cfork init --codex"), "{}", run.said);

    // A Codex that knows nothing of this still starts, and asks by itself.
    let p = project();
    p.put("../home/bin/codex", "#!/bin/sh\necho at\nprintf '%s\\n' \"$@\"\nexit 7\n");
    let run = codex(&p, &["hi"]);
    assert!(run.ok);
    assert_eq!(run.args, ["hi"]);
    assert!(run.said.contains("so it will ask you"), "{}", run.said);
}
