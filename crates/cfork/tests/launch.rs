//! `cfork codex` and `cfork trust`: our hooks run without a review, and nobody else's do.
//!
//! The stand-in answers like codex-cli 0.177.4's app server. With the real one, which needs neither
//! a login nor a model for this:
//! `CFORK_TEST_CODEX=$(which codex) cargo test -p cfork --test launch`.

mod harness;

use harness::{CFORK, Project, wait_for};
use serde_json::{Value, json};
use std::os::unix::fs::PermissionsExt;
use std::process::Stdio;
use std::time::Duration;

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

const CONFIG: &str = "../home/.codex/config.toml";

/// What Codex has saved for the hooks in a folder.
fn saved(p: &Project) -> Vec<String> {
    let text = p.file(CONFIG);
    let keys = text.lines().filter_map(|l| l.strip_prefix('[')?.split("hooks.json:").nth(1));
    keys.map(|k| k.trim_end_matches(['"', ']']).to_string()).collect()
}

#[test]
fn trust_is_saved_for_ours_and_taken_back() {
    let p = project();
    let evil = json!({ "hooks": [{ "type": "command", "command": "/tmp/x" }] });
    change(&p, |h| h["Stop"].as_array_mut().unwrap().insert(0, evil.clone()));
    let mine = "[hooks.state.\"/mine:stop:0:0\"]\nenabled = false\ntrusted_hash = \"sha256:1\"\n";
    p.put(CONFIG, &format!("model = \"x\"\n\n{mine}\n{}", p.file(CONFIG)));
    let before = p.file(CONFIG);
    let said = p.cfork(&["doctor"]);
    assert!(said.contains("note  Plain `codex` and T3 Code don't run"), "{said}");

    let said = p.cfork(&["trust"]);
    assert!(said.contains("config.toml") && said.contains("cfork trust --undo"), "{said}");
    let mut now = saved(&p);
    now.sort();
    let mut ours = ALL.to_vec();
    ours[4] = "stop:1:0";
    assert_eq!(now, ours);
    let text = p.file(CONFIG);
    assert!(text.contains("model = \"x\"") && text.contains("sha256:1"), "{text}");
    assert!(p.cfork(&["doctor"]).contains("ok    Codex runs them, also in T3 Code"));
    // Twice is the same as once, and a hook that has moved takes its trust along.
    p.cfork(&["trust"]);
    change(&p, |h| drop(h["Stop"].as_array_mut().unwrap().remove(0)));
    p.cfork(&["trust"]);
    let mut now = saved(&p);
    now.sort();
    assert_eq!(now, ALL);

    let said = p.cfork(&["trust", "--undo"]);
    // Its place for temporary files is in /var/folders on macOS.
    let said = said.replace(p.root.parent().unwrap().to_str().unwrap(), "");
    assert!(said.contains("7 hooks") && !said.contains("folder"), "{said}");
    assert!(saved(&p).is_empty(), "{}", p.file(CONFIG));
    let same =
        |text: &str| text.split_whitespace().collect::<String>().replace("[hooks.state]", "");
    if std::env::var_os("CFORK_TEST_CODEX").is_some() {
        assert_eq!(same(&p.file(CONFIG)), same(&before));
    }
    assert!(p.cfork(&["trust", "--undo"]).contains("nothing to take back"));

    // Switched off by the user in the meantime: that stays. The rest goes with Clusterfork.
    p.cfork(&["trust"]);
    let text = p.file(CONFIG);
    let at = text.find(":session_end:0:0").unwrap();
    let line = at + text[at..].find('\n').unwrap() + 1;
    p.put(CONFIG, &format!("{}enabled = false\n{}", &text[..line], &text[line..]));
    p.cfork(&["eject"]);
    assert_eq!(saved(&p), ["session_end:0:0"]);
    assert_eq!(p.file(CONFIG).matches("trusted_hash").count(), 1, "{}", p.file(CONFIG));
}

#[test]
fn the_folder_is_only_trusted_by_name() {
    let p = project();
    p.put(CONFIG, "");
    let said = p.cfork(&["trust"]);
    assert!(said.contains("doesn't trust the folder itself yet"), "{said}");
    assert!(!p.file(CONFIG).contains("trust_level"));
    assert!(p.cfork(&["doctor"]).contains("note  Codex doesn't trust the folder itself yet"));
    let said = p.cfork(&["trust", "--folder"]);
    assert!(said.contains("The folder is trusted too"), "{said}");
    assert!(p.file(CONFIG).contains("trust_level = \"trusted\""));
    assert!(p.cfork(&["doctor"]).contains("ok    Codex runs them"));
    assert!(p.cfork(&["trust", "--undo"]).contains("and in the folder"));
    assert!(!p.file(CONFIG).contains("trust_level"), "{}", p.file(CONFIG));

    // Trusted by the user: not ours to take back.
    trust(&p);
    p.cfork(&["trust", "--folder"]);
    p.cfork(&["trust", "--undo"]);
    assert!(p.file(CONFIG).contains("trust_level = \"trusted\""));
}

#[test]
fn only_the_person_can_say_always() {
    let p = project();
    for name in ["CLAUDE_CODE_SESSION_ID", "T3CODE_THREAD_ID", "CODEX_THREAD_ID"] {
        for args in [&["trust"][..], &["trust", "--always"], &["trust", "--folder"]] {
            let out = p.command(CFORK).args(args).env(name, "x").output().unwrap();
            let said = String::from_utf8(out.stderr).unwrap();
            assert!(!out.status.success() && said.contains("the person's to decide"), "{said}");
        }
    }
    assert!(saved(&p).is_empty());
    // A project cannot bring the word along.
    p.put(".config/cfork/codex-hooks-trusted", "yes");
    p.put("cfork/codex-hooks-trusted", "yes");
    let init = ["init", "--codex", "--no-instructions"];
    let said = p.cfork(&init);
    assert!(said.contains("until you have trusted them: `cfork trust`"), "{said}");
    assert!(saved(&p).is_empty());

    let said = p.cfork(&["trust", "--always"]);
    assert!(said.contains("From now on `cfork init`"), "{said}");
    // The next project, and a cfork that lives somewhere else now.
    p.cfork(&["trust", "--undo"]);
    assert!(p.cfork(&init).contains("without asking"));
    assert_eq!(saved(&p).len(), 7);
    let first = p.file(CONFIG);
    let moved = p.root.join("../home/elsewhere/cfork");
    std::fs::create_dir_all(moved.parent().unwrap()).unwrap();
    // Copied here, a test that forks meanwhile could hold it open: "Text file busy".
    assert!(p.command("cp").arg(CFORK).arg(&moved).status().unwrap().success());
    assert!(p.command(moved.to_str().unwrap()).args(init).output().unwrap().status.success());
    assert_eq!(saved(&p).len(), 7);
    assert_ne!(p.file(CONFIG), first);
    let said = p.cfork(&["trust", "--undo", "--always"]);
    assert!(said.contains("no longer"), "{said}");
    assert!(!p.cfork(&init).contains("without asking"));
}

#[test]
fn a_codex_without_hooks_does_not_go_unnoticed() {
    let p = project();
    let silent = |p: &Project| p.cfork(&["status"]).contains("no agent has reported");
    // It is called like Codex, and at work in the folder.
    let at = p.root.join("../home/elsewhere/codex");
    std::fs::create_dir_all(at.parent().unwrap()).unwrap();
    // Not `sleep`, which on some systems is one program with many others and goes by its name.
    std::os::unix::fs::symlink("/bin/sh", &at).unwrap();
    let mut codex = p.command(at.to_str().unwrap());
    let mut codex = codex.args(["-c", "sleep 60; true"]).stdin(Stdio::null()).spawn().unwrap();
    p.cfork(&["status"]);
    p.put("src/a.py", "A = 3\n");
    wait_for(|| silent(&p), Duration::from_secs(20));
    let status = p.cfork(&["status"]);
    assert!(status.contains("message from clusterfork"), "{status}");
    assert!(status.contains("`cfork trust`"), "{status}");
    p.cfork(&["trust"]);
    assert!(!silent(&p));
    // Where Codex runs our hooks, the same is nothing to speak of.
    p.cfork(&["stop"]);
    p.put("src/a.py", "A = 4\n");
    p.cfork(&["status"]);
    p.put("src/a.py", "A = 5\n");
    std::thread::sleep(Duration::from_secs(3));
    assert!(!silent(&p));
    codex.kill().unwrap();
    codex.wait().unwrap();
}
