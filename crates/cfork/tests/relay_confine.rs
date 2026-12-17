//! The relay build: an agent can't write to the project, whatever it tries.

#![cfg(all(feature = "relay", target_os = "linux"))]

mod harness;

use harness::{Agent, Project, runs, wait_for};
use serde_json::{Value, json};
use std::time::Duration;

const TEXT: &str = "one\ntwo\nthree\n";

fn shop() -> Project {
    Project::new(&[
        ("a.txt", TEXT),
        ("src/b.txt", TEXT),
        (".gitignore", "out/\n*.tmp\nkept/*\n!kept/a.txt\ntarget\n"),
    ])
}

fn wait_then(command: &str) -> String {
    format!("until [ -e ../go ]; do sleep 0.02; done; {command}")
}

fn go(p: &Project) {
    std::fs::write(p.root.join("../go"), "").unwrap();
}

fn full(p: &Project, path: &str) -> String {
    p.root.join(path).display().to_string()
}

/// Every command in what an agent is told is one of `cfork-relay`.
fn names_this_build(said: &str) {
    assert!(said.contains("cfork-relay "), "{said}");
    assert!(!said.replace("cfork-relay ", "").contains("cfork "), "{said}");
}

/// Fails if the command said nothing of the kind.
fn read_only(agent: &Agent, command: &str) {
    let said = agent.bash(command);
    assert!(said.to_lowercase().contains("read-only"), "{command}: {said}");
}

#[test]
fn file_tools_are_refused() {
    let p = shop();
    let a = p.agent("change the first line");
    let edit = |path: &str| {
        let input = json!({ "file_path": path, "old_string": "one", "new_string": "1" });
        a.refusal("Edit", input)
    };
    let write = |path: &str| a.refusal("Write", json!({ "file_path": path, "content": "x" }));
    for said in [
        edit(&full(&p, "a.txt")),
        write(&full(&p, "a.txt")),
        write(&full(&p, "new/file.txt")),
        a.refusal("NotebookEdit", json!({ "notebook_path": full(&p, "n.ipynb") })),
    ] {
        let said = said.expect("refused");
        assert!(said.contains("Nothing was changed"), "{said}");
        names_this_build(&said);
    }
    let link = p.root.join("../link.txt");
    std::os::unix::fs::symlink(p.root.join("a.txt"), &link).unwrap();
    assert!(edit(link.to_str().unwrap()).is_some(), "by way of a link");
    assert_eq!(p.file("a.txt"), TEXT);
    p.put("out/log.txt", "");
    assert_eq!(write(&full(&p, "out/log.txt")), None);
    assert_eq!(write(&full(&p, "x.tmp")), None);
    assert_eq!(write(p.root.join("../elsewhere.txt").to_str().unwrap()), None);
    p.sound();
}

/// Claude Code refuses it before any hook runs. In the ordinary build it goes through after all.
#[test]
fn a_refused_edit_is_not_made_up_for() {
    let p = shop();
    let mut a = p.agent("change the first line");
    a.read("a.txt");
    let now = TEXT.replace("two", "2");
    p.put("a.txt", &now);
    let said = a.write("a.txt", "mine\n");
    assert!(said.contains("Nothing was changed in a.txt"), "{said}");
    assert!(said.contains("cfork-relay write"), "{said}");
    assert_eq!(p.file("a.txt"), now);
}

#[test]
fn commands_cannot_write() {
    let p = shop();
    let a = p.agent("try everything");
    let before = p.tree();
    for command in [
        "echo x > a.txt",
        "echo x > new.txt",
        "mkdir new",
        "sed -i s/one/1/ a.txt",
        "rm a.txt",
        "rm -rf src",
        "mv a.txt c.txt",
        "mv a.txt ../c.txt",
        "touch a.txt",
        "chmod +x a.txt",
        "python3 -c \"open('a.txt', 'w').write('x')\"",
        "python3 -c \"import os; os.replace('a.txt', 'src/b.txt')\"",
        "(sleep 0.05; echo x > src/b.txt) & wait",
        "setsid --wait sh -c 'echo x > a.txt'",
        "env -i /bin/sh -c 'echo x > a.txt'",
        "cd src && echo x > b.txt",
    ] {
        read_only(&a, command);
    }
    read_only(&a, &format!("cd / && echo x > {}", full(&p, "a.txt")));
    assert!(!a.bash("mount -o remount,rw . && echo x > a.txt || echo KEPT").is_empty());
    assert!(!a.bash(&format!("umount {} && echo x > a.txt", p.root.display())).is_empty());
    assert_eq!(p.tree(), before);
    let one = a.subagent("general-purpose");
    read_only(&one, "echo x > a.txt");
    let mut back = a.background("sleep 0.05; echo x > a.txt; echo x > new.txt");
    back.wait();
    assert_eq!(p.tree(), before);
    p.sound();
}

#[test]
fn what_stays_writable() {
    let p = shop();
    p.put("out/old.txt", "old\n");
    p.put("src/note.tmp", "");
    p.put("kept/a.txt", TEXT);
    p.put("kept/b.txt", "");
    p.put("out/tracked.txt", TEXT);
    p.put("kept/c/d.txt", "");
    p.git(&["add", "-f", "out/tracked.txt"]);
    let a = p.agent("build something");
    let works = |command: &str| {
        let said = a.bash(&format!("{{ {command}; }} && echo WORKED"));
        assert!(said.contains("WORKED"), "{command}: {said}");
    };
    works("echo x > src/note.tmp");
    works("echo x > ../elsewhere.txt");
    works("echo x > .git/mine && rm .git/mine");
    works("echo x > kept/b.txt");
    works("echo x > kept/c/new.txt");
    // Git has one of the files in there. The others can be written, but none made beside them.
    works("echo x > out/old.txt");
    read_only(&a, "echo x > out/tracked.txt");
    read_only(&a, "echo x > kept/a.txt");
    assert_eq!(p.file("out/old.txt"), "x\n");
    assert_eq!(p.file("kept/c/new.txt"), "x\n");
    assert_eq!(p.file("src/note.tmp"), "x\n");
    p.git(&["rm", "-q", "--cached", "out/tracked.txt"]);
    works("mkdir out/deep && echo x > out/deep/new.txt");
    assert!(!p.exists("target"));
    p.put("Cargo.toml", "[workspace]\n");
    works("echo x > target/built");
    p.sound();
}

#[test]
fn git_works() {
    let p = shop();
    p.put("a.txt", "changed\n");
    let a = p.agent("look at it");
    assert!(a.bash("git status --short").contains("a.txt"));
    let said = a.bash("git add a.txt && git diff --cached --name-only && git log --oneline");
    assert!(said.contains("a.txt") && said.contains("base"), "{said}");
    // What its configuration includes belongs to root, who is nobody there.
    if std::path::Path::new("/etc/ssh/ssh_config").is_file() {
        let said = a.bash("command -v ssh >/dev/null || exit 0; ssh -G example.com >/dev/null");
        assert!(!said.contains("Bad owner"), "{said}");
    }
}

#[test]
fn it_runs_where_it_was_started() {
    let p = Project::new(&[("a b/c'd/e.txt", TEXT), ("a.txt", TEXT)]);
    let a = p.agent("look around");
    assert!(a.bash("pwd -P").starts_with(&format!("{}\n", p.root.display())));
    let dir = p.root.join("a b/c'd");
    let cfork = harness::CFORK;
    let confined = |args: &[&str]| {
        let mut command = p.command(cfork);
        command.arg("confine").arg(&p.root).arg("--").args(args).current_dir(&dir);
        let out = command.output().unwrap();
        let text = String::from_utf8_lossy(&[out.stdout, out.stderr].concat()).into_owned();
        (out.status.code(), text)
    };
    assert_eq!(confined(&["pwd", "-P"]), (Some(0), format!("{}\n", dir.display())));
    assert_eq!(confined(&["sh", "-c", "exit 7"]).0, Some(7));
    let (code, said) = confined(&["sh", "-c", "echo x > e.txt"]);
    assert!(code != Some(0) && said.contains("Read-only"), "{said}");
    // Once more inside, as with a Claude Code that an agent starts.
    let root = p.root.display();
    let again = format!("{cfork} confine '{root}' -- sh -c 'echo x > e.txt'");
    let (_, said) = confined(&["sh", "-c", &again]);
    assert!(said.contains("Read-only"), "{said}");
    assert!(confined(&["no-such-program"]).1.contains("cannot start no-such-program"));
    // Not a project: then it doesn't run at all.
    let out = p.command(cfork).args(["confine", "/", "--", "echo", "RAN"]).output().unwrap();
    assert!(!out.status.success() && out.stdout.is_empty());
}

#[test]
fn commands_know_their_agent() {
    let p = shop();
    let main = p.agent("build the shop page");
    let (one, two) = (main.subagent("general-purpose"), main.subagent("general-purpose"));
    let say = |who: &str| wait_then(&format!("cfork tell human 'from {who}'"));
    let runs = [
        (&one, one.start(&say("one"))),
        (&main, main.start(&say("main"))),
        (&two, two.start(&say("two"))),
    ];
    go(&p);
    for (agent, run) in runs {
        agent.finish(run);
    }
    let said = p.cfork(&["status"]);
    let from = |who: &str, text: &str| {
        said.lines().any(|l| l.starts_with(&format!("message from {who},")) && l.ends_with(text))
    };
    assert!(from("build-shop-page", "from main"), "{said}");
    assert!(from("build-shop-page/helper", "from one"), "{said}");
    assert!(from("build-shop-page/helper-2", "from two"), "{said}");
    // Found by either name, and it is this one.
    for name in ["cfork", "cfork-relay"] {
        let said = two.bash(&format!("{name} status"));
        let you = said.lines().find(|l| l.contains("(you;")).expect("itself");
        assert!(you.contains("build-shop-page/helper-2"), "{name}: {said}");
        assert!(main.bash(&format!("{name} --version")).contains("-relay"), "{name}");
    }
}

#[test]
fn a_change_meanwhile_is_the_persons() {
    let p = shop();
    let a = p.agent("change the first line");
    let run = a.start(&wait_then("echo mine > a.txt; sed -i s/two/2/ src/b.txt"));
    p.put("a.txt", "mine\n");
    p.put("src/b.txt", &TEXT.replace("two", "2"));
    for place in ["a.txt:1", "src/b.txt:2"] {
        let said = p.cfork(&["why", place]);
        assert!(said.contains("by hana"), "{said}");
    }
    go(&p);
    a.finish(run);
    assert!(p.cfork(&["why", "a.txt:1"]).contains("by hana"));
}

#[test]
fn a_session_from_before_runs_nothing() {
    let p = shop();
    let a = p.agent("change the first line");
    assert!(a.bash("echo fine").contains("fine"));
    // The daemon forgets, but that is no reason to refuse anything.
    p.restart();
    a.hook("SessionStart", json!({ "source": "compact" }));
    assert!(a.bash("echo fine").contains("fine"));
    a.began_before();
    for command in ["echo x > a.txt", "ls"] {
        let said = a.bash(command);
        assert!(said.contains("Nothing was run") && said.contains("start it again"), "{said}");
    }
    let one = a.subagent("general-purpose");
    assert!(one.bash("ls").contains("Nothing was run"));
    assert_eq!(p.file("a.txt"), TEXT);
}

#[test]
fn a_command_starts_no_daemon() {
    let p = shop();
    let a = p.agent("look around");
    let pid = p.pid();
    let said = a.run_untold("cfork stop; cfork status; echo DONE");
    assert!(said.contains("a command of an agent can't start it"), "{said}");
    assert!(said.contains("DONE"), "{said}");
    wait_for(|| !runs(&pid), Duration::from_secs(10));
    assert_eq!(p.pid(), pid, "nobody else came");
    // The next step starts one, and that one can write.
    assert!(a.bash("cfork status").contains("(you;"));
    let sees = |pid: &str| std::fs::read_link(format!("/proc/{pid}/ns/mnt")).unwrap();
    assert_eq!(sees(p.pid().trim()), sees("self"));
}

#[test]
fn only_the_person_sets_it_up() {
    let p = shop();
    let a = p.agent("take it out");
    for args in [&["init"][..], &["init", "--remove"], &["eject"]] {
        assert!(a.fails(args).contains("the person's to do"));
    }
    assert!(p.exists(".git/cfork/log.db"));
    p.cfork(&["init", "--remove"]);
}

#[test]
fn a_hint_once_in_a_while() {
    let p = shop();
    let a = p.agent("change the first line");
    let hint = "cfork-relay check merged -- <command>";
    // That was in a copy.
    for command in ["cfork run", "cfork-relay check"] {
        assert!(!a.bash(&format!("echo '{command}: Read-only file system'")).contains(hint));
    }
    assert!(a.bash("echo x > a.txt").contains(hint));
    assert!(!a.bash("echo x > a.txt").contains(hint));
}

#[test]
fn what_init_writes_has_this_name() {
    let p = Project::bare(&[("a.txt", TEXT)]);
    // Started by way of the link, and the file behind it is what gets called.
    let out = p.command("cfork-relay").args(["init", "--no-codex"]).output().unwrap();
    assert!(out.status.success(), "{}", String::from_utf8_lossy(&out.stderr));
    names_this_build(&p.file("CLAUDE.md"));
    let settings = p.file(".claude/settings.local.json");
    assert!(settings.contains(&format!("{} hook", harness::CFORK)), "{settings}");
    assert!(p.file(".mcp.json").contains(harness::CFORK));
    let mut all: Value = serde_json::from_str(&settings).unwrap();
    let rules = all["permissions"]["allow"].as_array_mut().unwrap();
    for rule in ["Bash(cfork status:*)", "Bash(cfork-relay status:*)", "Bash(cfork-relay edit:*)"] {
        assert!(rules.iter().any(|r| r == rule), "{rule}: {settings}");
    }
    // Only what is ours goes, also from a file that somebody has changed.
    rules.push("Bash(ls:*)".into());
    p.put(".claude/settings.local.json", &all.to_string());
    assert!(p.cfork(&["doctor"]).contains("agents find "));
    p.cfork(&["init", "--remove"]);
    let left: Value = serde_json::from_str(&p.file(".claude/settings.local.json")).unwrap();
    assert_eq!(left["permissions"]["allow"], json!(["Bash(ls:*)"]));
    assert!(!left.to_string().contains("cfork"), "{left}");
}

#[test]
fn what_agents_are_told_has_this_name() {
    let p = shop();
    let mut a = p.without_hooks();
    names_this_build(&a.introduced("First"));
    let (b, c) = (p.agent("Second"), p.agent("Third"));
    names_this_build(&a.refusal("Bash", json!({ "command": "git stash" })).unwrap());
    names_this_build(&a.refusal("Edit", json!({ "file_path": full(&p, "a.txt") })).unwrap());
    names_this_build(&a.fails(&["why", "a.txt"]));
    a.read("a.txt");
    b.bash("cfork-relay edit a.txt --old three --new 3");
    let said = a.bash("cfork-relay edit a.txt --old three --new THREE");
    assert!(said.contains("at a.txt:3 it clashes with"), "{said}");
    names_this_build(&said);
    c.bash("cfork edit src/b.txt --old one --new 1");
    let said = c.bash("cfork land --after second -m x");
    assert!(said.contains("`cfork-relay land third --cancel`"), "{said}");
    names_this_build(&said);
}

#[test]
fn trying_it_leaves_nothing_behind() {
    let p = Project::bare(&[("Cargo.toml", "[workspace]\n"), (".gitignore", "target\n")]);
    let before = p.tree();
    p.cfork(&["init", "--no-instructions", "--no-codex"]);
    p.cfork(&["init", "--remove"]);
    assert_eq!(p.tree(), before);
    assert!(!p.exists("target"));
}
