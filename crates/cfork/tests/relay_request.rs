//! The relay build: agents ask for their changes, and each has exactly its author.
#![cfg(feature = "relay")]
mod harness;

use harness::*;
use serde_json::{Value, json};
use std::os::unix::fs::PermissionsExt;
use std::path::PathBuf;
use std::time::Duration;

const LINES: &str = "one\ntwo\nthree\nfour\nfive\n";

fn project() -> Project {
    Project::new(&[
        ("a.txt", LINES),
        ("gone.txt", "gone\n"),
        ("old.txt", "old\nname\n"),
        ("tool.sh", "echo tool\n"),
        ("lib/one.txt", "1\n"),
        ("lib/deep/two.txt", "2\n"),
        (".gitignore", "target\n*.log\n"),
    ])
}

/// The numbers of everything in the log.
fn recorded(p: &Project) -> Vec<String> {
    let log = p.cfork(&["log", "-n", "1000"]);
    log.lines().filter_map(|l| l.split_whitespace().next()).map(String::from).collect()
}

/// Nothing is left to be found in the folder, now or by another daemon, and all have authors.
fn settled(p: &Project) {
    let before = recorded(p);
    p.sound();
    // Longer than the watcher waits before it looks.
    std::thread::sleep(Duration::from_millis(400));
    p.restart();
    p.sound();
    assert_eq!(recorded(p), before);
    let log = p.cfork(&["log", "-n", "1000"]);
    assert!(!log.contains("unattributed") && !log.contains("(disk"), "{log}");
}

/// Who wrote a line.
fn is_by(p: &Project, place: &str, author: &str) {
    let why = p.cfork(&["why", place]);
    assert!(why.contains(&format!(" by {author}, ")), "{place}: {why}");
}

fn mode(p: &Project, path: &str) -> u32 {
    p.root.join(path).metadata().unwrap().permissions().mode() & 0o777
}

fn beside(p: &Project, name: &str) -> PathBuf {
    p.root.with_file_name(name)
}

/// A command that waits in the middle until it may go on, and what starts and ends the wait.
fn waiting(p: &Project, then: &str) -> (String, PathBuf, PathBuf) {
    let (started, go) = (beside(p, "started"), beside(p, "go"));
    let wait = format!(
        "touch {}; until [ -e {} ]; do sleep 0.02; done; {then}",
        started.display(),
        go.display()
    );
    (wait, started, go)
}

#[test]
fn an_edit_by_flags() {
    let p = project();
    let a = p.agent("First");
    let said = a.bash("cfork edit a.txt --old two --new 2");
    assert!(said.contains("a.txt edited"), "{said}");
    assert_eq!(p.file("a.txt"), "one\n2\nthree\nfour\nfive\n");
    is_by(&p, "a.txt:2", "first");
    // Anything can be in it, and it need not be a whole line.
    a.bash("cfork edit a.txt --old hre --new '--x'");
    assert_eq!(p.file("a.txt"), "one\n2\nt--xe\nfour\nfive\n");

    let said = a.fails(&["edit", "a.txt", "--old", "zzz", "--new", "x"]);
    assert!(said.contains("\"zzz\") was not found in a.txt"), "{said}");
    let said = a.fails(&["edit", "a.txt", "--old", "f", "--new", "F"]);
    assert!(said.contains("is in a.txt 2 times"), "{said}");
    let said = a.fails(&["edit", "none.txt", "--old", "f", "--new", "F"]);
    assert!(said.contains("none.txt does not exist"), "{said}");
    let said = a.fails(&["edit", "a.txt", "--old", "one", "--new", "one"]);
    assert!(said.contains("are the same"), "{said}");
    assert_eq!(p.file("a.txt"), "one\n2\nt--xe\nfour\nfive\n");
    a.bash("cfork edit a.txt --old f --new F --all");
    assert_eq!(p.file("a.txt"), "one\n2\nt--xe\nFour\nFive\n");
    assert_eq!(recorded(&p).len(), 3);
    settled(&p);
}

#[test]
fn an_edit_by_blocks() {
    let p = project();
    let a = p.agent("First");
    let said = a.bash(
        "cfork edit a.txt <<'E'\n<<<<<<< SEARCH\ntwo\n=======\n2\n2b\n>>>>>>> REPLACE\n\n\
         <<<<<<< SEARCH\nfour\n=======\n>>>>>>> REPLACE\nE",
    );
    assert!(said.contains("a.txt edited"), "{said}");
    assert_eq!(p.file("a.txt"), "one\n2\n2b\nthree\nfive\n");
    assert_eq!(recorded(&p).len(), 1);
    // All of it or nothing.
    let said = a.bash(
        "cfork edit a.txt <<'E' || echo FAILED\n<<<<<<< SEARCH\none\n=======\n1\n\
         >>>>>>> REPLACE\n<<<<<<< SEARCH\nfour\n=======\n4\n>>>>>>> REPLACE\nE",
    );
    assert!(said.contains("the old text 2 of 2 (\"four\") was not found"), "{said}");
    assert!(said.contains("FAILED"), "{said}");
    // Part of a line is not that line.
    let said = a.bash(
        "printf '<<<<<<< SEARCH\\nfiv\\n=======\\n5\\n>>>>>>> REPLACE\\n' | cfork edit a.txt",
    );
    assert!(said.contains("was not found") && said.contains("has to give whole lines"), "{said}");
    let said = a.fails(&["edit", "a.txt", "--old", "one\n2\nthree\n", "--new", "x"]);
    let why = "Its first 2 lines are there from line 1, but then comes \"2b\" and not \"three\"";
    assert!(said.contains(why), "{said}");
    let said = a.fails(&["edit", "a.txt"]);
    assert!(said.contains("nothing to replace") && said.contains(">>>>>>> REPLACE"), "{said}");
    assert_eq!(p.file("a.txt"), "one\n2\n2b\nthree\nfive\n");
    settled(&p);
}

#[test]
fn whole_files() {
    let p = project();
    let a = p.agent("First");
    let said = a.bash("printf 'x\\ny\\n' | cfork write new/dir/x.txt");
    assert!(said.contains("new/dir/x.txt created"), "{said}");
    assert_eq!(p.file("new/dir/x.txt"), "x\ny\n");
    let said = a.bash("cd lib && printf '1\\n1b\\n' | cfork write one.txt");
    assert!(said.contains("lib/one.txt written"), "{said}");
    assert_eq!(p.file("lib/one.txt"), "1\n1b\n");
    a.bash("cfork write empty.txt < /dev/null");
    assert_eq!(p.file("empty.txt"), "");
    for bytes in ["\\377\\000\\001\\r\\n\\200", "\\377 no zero\\n"] {
        a.bash(&format!("printf '{bytes}' > ../want; cfork write some.bin < ../want"));
        let read = |path: PathBuf| std::fs::read(path).unwrap();
        assert_eq!(read(p.root.join("some.bin")), read(beside(&p, "want")));
    }
    is_by(&p, "new/dir/x.txt:2", "first");

    a.bash("printf 'echo hi\\n' | cfork write --exec run.sh");
    assert_eq!(mode(&p, "run.sh") & 0o111, 0o111);
    a.bash("cfork edit run.sh --old hi --new ho");
    assert_eq!((p.file("run.sh"), mode(&p, "run.sh") & 0o111), ("echo ho\n".into(), 0o111));
    // The same content, with another mode.
    assert_eq!(mode(&p, "tool.sh") & 0o111, 0);
    a.bash("printf 'echo tool\\n' | cfork write --exec tool.sh");
    assert_eq!(mode(&p, "tool.sh") & 0o111, 0o111);
    settled(&p);
    assert_eq!(mode(&p, "tool.sh") & 0o111, 0o111);
}

#[test]
fn what_an_author_has_not_seen_is_kept() {
    let p = project();
    let (mut a, b) = (p.agent("First"), p.agent("Second"));
    a.read("a.txt");
    b.bash("cfork edit a.txt --old five --new 5");
    a.bash("printf 'ONE\\ntwo\\nthree\\nfour\\nfive\\n' | cfork write a.txt");
    assert_eq!(p.file("a.txt"), "ONE\ntwo\nthree\nfour\n5\n");
    is_by(&p, "a.txt:1", "first");
    is_by(&p, "a.txt:5", "second");
    // A text that is there no more, as the other one has changed a part of it.
    b.bash("cfork edit a.txt --old three --new 3");
    let said = a.bash("cfork edit a.txt --old $'two\\nthree' --new $'2\\nthree'");
    assert!(said.contains("a.txt edited") && !said.contains("clash"), "{said}");
    assert_eq!(p.file("a.txt"), "ONE\n2\n3\nfour\n5\n");
    settled(&p);
}

#[test]
fn writing_an_older_version_again() {
    let p = project();
    let mut a = p.agent("First");
    let full = format!("{LINES}six\nseven\n");
    p.put("../full", &full);
    a.bash("cfork edit a.txt --old five --new $'five\\nsix\\nseven'");
    assert_eq!(p.file("a.txt"), full);
    // Back to what is committed, and then not after all, as often as it likes.
    for _ in 0..2 {
        a.bash("git show HEAD:a.txt | cfork write a.txt");
        assert_eq!(p.file("a.txt"), LINES);
        let said = a.bash("cfork write a.txt < ../full");
        assert!(said.contains("a.txt written"), "{said}");
        assert_eq!(p.file("a.txt"), full);
    }
    assert_eq!(recorded(&p).len(), 5);
    // An own line that it leaves out is gone, also if the rest is most like what was there before.
    a.bash("printf 'ONE\\ntwo\\nthree\\nfour\\nfive\\n' | cfork write a.txt");
    assert_eq!(p.file("a.txt"), "ONE\ntwo\nthree\nfour\nfive\n");
    a.bash("cfork write a.txt < ../full");

    // The person takes it back. Nobody is told that it was written as long as it was not.
    p.put("a.txt", LINES);
    let said = a.bash("cfork write a.txt < ../full || echo FAILED");
    assert!(said.contains("a.txt was not written") && said.contains("FAILED"), "{said}");
    assert_eq!(p.file("a.txt"), LINES);
    a.read("a.txt");
    let said = a.bash("cfork write a.txt < ../full");
    assert!(said.contains("a.txt written"), "{said}");
    assert_eq!(p.file("a.txt"), full);
    is_by(&p, "a.txt:7", "first");
    // What is there already is no failure.
    let said = a.bash("cfork write a.txt < ../full");
    assert!(said.contains("a.txt written"), "{said}");
    p.sound();
}

/// HEAD has other lines in the same place, put there without the folder.
#[test]
fn a_file_that_only_git_can_commit() {
    let p = project();
    let a = p.agent("First");
    a.bash("cfork edit a.txt --old two --new 2; cfork edit old.txt --old name --new NAME");
    p.put("../head", "one\nTWO\nthree\nfour\nfive\n");
    let blob = p.git(&["hash-object", "-w", "../head"]);
    p.git(&["update-index", "--cacheinfo", &format!("100644,{},a.txt", blob.trim())]);
    let tree = p.git(&["write-tree"]);
    let commit = p.git(&["commit-tree", tree.trim(), "-p", "HEAD", "-m", "elsewhere"]);
    p.git(&["update-ref", "HEAD", commit.trim()]);

    let said = a.fails(&["land", "first", "-m", "x"]);
    let told = "git commit -m \"message\" -- a.txt";
    assert!(said.contains(told), "{said}");
    let refused = |command: &str| a.refusal("Bash", json!({ "command": command }));
    assert_eq!(refused(told), None);
    let instead = "cfork-relay land first";
    assert!(refused("git commit -m x -- a.txt old.txt").unwrap().contains(instead));
    assert!(refused("git commit -am x").unwrap().contains(instead));
    a.bash(told);
    assert_eq!(p.git(&["show", "--format=", "--name-only", "HEAD"]), "a.txt\n");
    // Then everything goes on as ever.
    assert!(refused(told).unwrap().contains(instead));
    a.bash("cfork run -- true");
    p.cfork(&["land", "first", "-m", "x"]);
    assert_eq!(p.git(&["show", "--format=", "--name-only", "HEAD"]), "old.txt\n");
    assert_eq!(p.git(&["status", "--porcelain"]), "");
    assert_eq!(p.file("a.txt"), "one\n2\nthree\nfour\nfive\n");
    settled(&p);
}

#[test]
fn two_at_the_same_line() {
    let p = project();
    let (mut a, b) = (p.agent("First"), p.agent("Second"));
    a.read("a.txt");
    b.bash("cfork edit a.txt --old three --new 3");
    let said = a.bash("cfork edit a.txt --old three --new THREE");
    assert!(said.contains("at a.txt:3 it clashes with"), "{said}");
    assert!(p.cfork(&["status"]).contains("clash "));
    settled(&p);
}

#[test]
fn each_has_its_own_lines() {
    let p = project();
    let (a, b) = (p.agent("First"), p.agent("Second"));
    let sub = a.subagent("general-purpose");
    a.bash("cfork edit a.txt --old one --new 1");
    b.bash("cfork edit a.txt --old three --new 3");
    sub.bash("cfork edit a.txt --old five --new 5");
    p.cfork(&["edit", "a.txt", "--old", "two", "--new", "2"]);
    assert_eq!(p.file("a.txt"), "1\n2\n3\nfour\n5\n");
    is_by(&p, "a.txt:1", "first");
    is_by(&p, "a.txt:2", "hana (human)");
    is_by(&p, "a.txt:3", "second");
    is_by(&p, "a.txt:5", "first/helper");
    let added = |branch: &str| {
        let diff = p.cfork(&["diff", branch]);
        let lines = diff.lines().filter(|l| l.starts_with('+') && !l.starts_with("+++"));
        lines.map(String::from).collect::<Vec<_>>()
    };
    assert_eq!(added("first"), ["+1"]);
    assert_eq!(added("second"), ["+3"]);
    assert_eq!(added("first/helper"), ["+5"]);
    settled(&p);
}

#[test]
fn deleting() {
    let p = project();
    let a = p.agent("First");
    let said = a.fails(&["rm", "gone.txt", "none.txt"]);
    assert!(said.contains("none.txt does not exist") && p.exists("gone.txt"), "{said}");
    let said = a.fails(&["rm", "lib"]);
    assert!(said.contains("rm -r") && p.exists("lib/one.txt"), "{said}");
    let said = a.bash("cfork rm gone.txt old.txt");
    assert!(said.contains("gone.txt, old.txt deleted"), "{said}");
    assert!(!p.exists("gone.txt") && !p.exists("old.txt"));
    a.bash("cfork rm -r lib");
    assert!(!p.exists("lib"));
    assert_eq!(recorded(&p).len(), 4);
    settled(&p);
    // What Git ignores is nobody's work, and stays.
    p.put("new/a.txt", "a\n");
    p.put("new/b.log", "b\n");
    let said = a.bash("cfork rm -r new");
    assert!(said.contains("is still in new") && p.exists("new/b.log"), "{said}");
    assert!(!p.exists("new/a.txt"));
}

#[test]
fn moving() {
    let p = project();
    let (a, b) = (p.agent("First"), p.agent("Second"));
    b.bash("cfork edit old.txt --old name --new NAME");
    let said = a.bash("cfork mv old.txt lib/new.txt");
    assert!(said.contains("old.txt moved to lib/new.txt"), "{said}");
    assert!(!p.exists("old.txt"));
    assert_eq!(p.file("lib/new.txt"), "old\nNAME\n");
    // It still is the same file.
    is_by(&p, "lib/new.txt:2", "second");
    let said = a.fails(&["mv", "a.txt", "lib/new.txt"]);
    assert!(said.contains("exists already"), "{said}");
    a.bash("cfork mv a.txt lib");
    assert_eq!(p.file("lib/a.txt"), LINES);
    let said = a.bash("cfork mv lib src");
    assert!(said.contains("4 files of lib moved to src"), "{said}");
    assert!(!p.exists("lib"));
    assert_eq!(p.file("src/deep/two.txt"), "2\n");
    is_by(&p, "src/new.txt:2", "second");
    let said = a.fails(&["mv", "src", "src/deep"]);
    assert!(said.contains("into itself"), "{said}");
    assert!(p.cfork(&["log"]).contains("moved to src/new.txt"));
    settled(&p);
}

#[test]
fn what_is_not_the_projects() {
    let p = project();
    let a = p.agent("First");
    let outside = beside(&p, "outside");
    std::fs::create_dir(&outside).unwrap();
    std::os::unix::fs::symlink(&outside, p.root.join("out")).unwrap();
    std::os::unix::fs::symlink(p.root.join("lib"), beside(&p, "in")).unwrap();
    for path in ["../x.txt", "out/x.txt", "lib/../out/x.txt", "lib/../../x.txt"] {
        let said = a.bash(&format!("echo x | cfork write {path} || echo FAILED"));
        assert!(said.contains("outside the project") && said.contains("FAILED"), "{said}");
    }
    assert_eq!(std::fs::read_dir(&outside).unwrap().count(), 0);
    assert!(!beside(&p, "x.txt").exists());
    for (path, why) in [
        (".claude/x.log", "ignored by Git"),
        ("out", "is a link"),
        ("lib", "is a folder"),
        ("a.txt/x", "a.txt is a file"),
        (".git/x", "belongs to Git"),
        (".", "whole project"),
    ] {
        let said = a.bash(&format!("echo x | cfork write {path} || echo FAILED"));
        assert!(said.contains(why) && said.contains("FAILED"), "{path}: {said}");
    }
    let said = a.fails(&["mv", "a.txt", "out"]);
    assert!(said.contains("outside the project") && p.exists("a.txt"), "{said}");
    // A link that leads into the project is another name for what is there.
    a.bash("echo 3 | cfork write ../in/three.txt");
    assert_eq!(p.file("lib/three.txt"), "3\n");
    settled(&p);
}

/// Such as `.env`, or a database. There is no other way to make them in a read-only folder.
#[test]
fn new_files_that_git_ignores() {
    let p = project();
    let a = p.agent("First");
    let said = a.bash("echo x=1 > lib/x.log || echo REFUSED; echo x=1 | cfork write lib/x.log");
    assert!(said.contains("REFUSED") && said.contains("lib/x.log created. Git ignores"), "{said}");
    assert_eq!(p.file("lib/x.log"), "x=1\n");
    // Once it is there, commands can change it.
    a.bash("echo y=2 >> lib/x.log");
    assert_eq!(p.file("lib/x.log"), "x=1\ny=2\n");
    let bytes = "printf '\\377\\000\\001' | cfork write";
    a.bash(&format!("{bytes} target/deep/new.bin"));
    assert_eq!(std::fs::read(p.root.join("target/deep/new.bin")).unwrap(), b"\xff\0\x01");
    // One that others may not read stays so.
    std::fs::set_permissions(p.root.join("lib/x.log"), PermissionsExt::from_mode(0o600)).unwrap();
    let said = a.bash(&format!("{bytes} lib/x.log"));
    assert!(said.contains("lib/x.log written"), "{said}");
    assert_eq!(
        (std::fs::read(p.root.join("lib/x.log")).unwrap(), mode(&p, "lib/x.log")),
        (b"\xff\0\x01".to_vec(), 0o600)
    );
    assert_eq!(std::fs::read_dir(p.root.join("lib")).unwrap().count(), 3);
    let log = p.cfork(&["log"]);
    assert!(!log.contains("x.log") && !log.contains("new.bin"), "{log}");
    settled(&p);
}

#[test]
fn a_command_that_changes_files() {
    let p = project();
    let a = p.agent("First");
    let said = a.bash(
        "cfork run -- 'sed -i s/one/ONE/ a.txt; echo n > new.txt; rm gone.txt; \
         mv old.txt moved.txt; echo x > out.log; chmod +x tool.sh; ln -s a.txt link'",
    );
    for part in [
        "took over 5 changed files",
        "old.txt (moved to moved.txt)",
        "gone.txt (deleted)",
        "new.txt (new)",
        "tool.sh (executable)",
        "not taken over: link (a link to a.txt)",
    ] {
        assert!(said.contains(part), "{part}: {said}");
    }
    assert!(!said.contains("out.log"), "{said}");
    assert_eq!(p.file("a.txt"), "ONE\ntwo\nthree\nfour\nfive\n");
    assert_eq!(p.file("new.txt"), "n\n");
    assert_eq!(p.file("moved.txt"), "old\nname\n");
    assert_eq!(mode(&p, "tool.sh") & 0o111, 0o111);
    for path in ["gone.txt", "old.txt", "out.log", "link"] {
        assert!(p.root.join(path).symlink_metadata().is_err(), "{path}");
    }
    is_by(&p, "a.txt:1", "first");
    is_by(&p, "new.txt:1", "first");
    assert!(p.cfork(&["log", "a.txt"]).contains("(run; sed -i s/one/ONE/ a.txt"));
    a.bash("cfork edit a.txt --old two --new 2");
    let report = p.cfork(&["report"]);
    let edits = report.lines().find(|l| l.starts_with("edits")).unwrap();
    assert!(edits.contains(" by `cfork-relay run`, 1 by edit tools"), "{report}");
    assert!(!edits.contains("by shell"), "{report}");
    assert!(p.cfork(&["doctor"]).contains("by shell 0, by `cfork-relay run` "));
    settled(&p);
    // What one run leaves behind is not there for the next one, but what Git ignores is.
    let said = a.bash("cfork run -- 'ls; cat out.log'");
    assert!(said.contains("it changed nothing") && !said.contains("link"), "{said}");
    assert!(said.contains("x\n"), "{said}");
}

#[test]
fn others_go_on_while_it_runs() {
    let p = project();
    let (a, b) = (p.agent("First"), p.agent("Second"));
    let (command, started, go) = waiting(&p, "sed -i \"s/one/ONE/; s/three/THREE/\" a.txt");
    let run = a.start(&format!("cfork run -- '{command}'"));
    wait_for(|| started.exists(), Duration::from_secs(60));
    b.bash("cfork edit a.txt --old five --new 5");
    std::fs::write(&go, "").unwrap();
    let said = a.finish(run);
    assert!(said.contains("took over 1 changed file: a.txt") && !said.contains("clash"), "{said}");
    assert_eq!(p.file("a.txt"), "ONE\ntwo\nTHREE\nfour\n5\n");
    is_by(&p, "a.txt:1", "first");
    is_by(&p, "a.txt:5", "second");
    settled(&p);
}

#[test]
fn somebody_else_changes_the_same_line_while_it_runs() {
    let p = project();
    let (a, b) = (p.agent("First"), p.agent("Second"));
    let (command, started, go) = waiting(&p, "sed -i s/three/THREE/ a.txt");
    let run = a.start(&format!("cfork run -- '{command}'"));
    wait_for(|| started.exists(), Duration::from_secs(60));
    b.bash("cfork edit a.txt --old three --new 3");
    // Another daemon knows as well who has asked.
    p.restart();
    std::fs::write(&go, "").unwrap();
    let said = a.finish(run);
    assert!(said.contains("at a.txt:3 it clashes with"), "{said}");
    assert!(p.cfork(&["log", "a.txt"]).lines().next().unwrap().contains("first"));
    settled(&p);
}

#[test]
fn how_a_command_ends() {
    let p = project();
    let a = p.agent("First");
    let said = a.bash("cfork run -- 'echo n > n.txt; exit 3'; echo code $?");
    assert!(said.contains("failed with exit code 3; took over 1 changed file"), "{said}");
    assert!(said.contains("code 3\n"), "{said}");
    assert_eq!(p.file("n.txt"), "n\n");
    let said = a.bash("cfork run -- 'echo k > k.txt; kill -9 $$'; echo code $?");
    assert!(said.contains("signal 9") && said.contains("code 137"), "{said}");
    assert!(!p.exists("k.txt"));
    let said = a.bash("cfork run -- 'ls; echo more >> a.txt'");
    assert!(!said.contains("k.txt"), "{said}");
    assert!(p.file("a.txt").ends_with("more\n"));
    let said = a.bash("cfork run --dry-run -- 'echo d > d.txt; rm gone.txt'");
    assert!(said.contains("it changed 2 files") && said.contains("Nothing was taken"), "{said}");
    assert!(!p.exists("d.txt") && p.exists("gone.txt"));
    assert_eq!(recorded(&p).len(), 2);
    settled(&p);
}

#[test]
fn where_a_command_runs() {
    let p = project();
    let a = p.agent("First");
    let sub = a.subagent("general-purpose");
    sub.bash("cd lib/deep && cfork run -- sh -c 'cat two.txt ../../a.txt > all.txt'");
    assert_eq!(p.file("lib/deep/all.txt"), format!("2\n{LINES}"));
    is_by(&p, "lib/deep/all.txt:1", "first/helper");
    p.cfork(&["run", "--", "echo p > p.txt"]);
    is_by(&p, "p.txt:1", "hana (human)");
    let said = a.bash("cfork run -- 'cfork run -- true'");
    assert!(said.contains("in a copy already"), "{said}");
    settled(&p);
}

/// A call of one of our tools, which Claude Code announces with the name of the subagent.
fn call(agent: &Agent, mcp: &mut Mcp, tool: &str, args: Value, id: &str) -> String {
    let name = format!("mcp__cfork__{tool}");
    let input = json!({ "tool_name": name, "tool_input": args, "tool_use_id": id });
    agent.hook("PreToolUse", input);
    // News may follow.
    let said = mcp.call_for(tool, args, id);
    said.split("\n\n").next().unwrap().into()
}

#[test]
fn the_tools() {
    let p = project();
    let mut a = p.agent("First");
    let b = p.agent("Second");
    let sub = a.subagent("general-purpose");
    let mut mcp = p.mcp_of(a.claude(CFORK, "harness"));
    let m = &mut mcp;
    let edit =
        |old: &str, new: &str| json!({ "path": "a.txt", "old_string": old, "new_string": new });
    assert_eq!(call(&a, m, "edit", edit("one", "1"), "toolu_1"), "a.txt edited");
    assert_eq!(call(&sub, m, "edit", edit("five", "5"), "toolu_2"), "a.txt edited");
    // Once is enough.
    call(&sub, m, "edit", edit("5", "55"), "toolu_2");
    assert_eq!(p.file("a.txt"), "1\ntwo\nthree\nfour\n5\n");
    is_by(&p, "a.txt:1", "first");
    is_by(&p, "a.txt:5", "first/helper");
    let two = json!({ "path": "a.txt", "edits": [
        { "old_string": "two", "new_string": "2" }, { "old_string": "four", "new_string": "4" },
    ]});
    call(&a, m, "edit", two, "toolu_3");
    assert_eq!(p.file("a.txt"), "1\n2\nthree\n4\n5\n");

    let said = call(&a, m, "edit", edit("zzz", "x"), "toolu_4");
    assert!(said.contains("was not found in a.txt"), "{said}");
    let said = call(&a, m, "edit", edit("\n", "x"), "toolu_5");
    assert!(said.contains("5 times") && said.contains("replace_all"), "{said}");
    a.read("a.txt");
    b.bash("cfork edit a.txt --old three --new 3");
    let said = call(&a, m, "edit", edit("three", "THREE"), "toolu_6");
    assert!(said.contains("at a.txt:3 it clashes with second"), "{said}");

    let new = json!({ "path": "bin/new", "content": "echo new\n", "executable": true });
    assert_eq!(call(&sub, m, "write", new, "toolu_7"), "bin/new created");
    assert_eq!((p.file("bin/new"), mode(&p, "bin/new") & 0o111), ("echo new\n".into(), 0o111));
    is_by(&p, "bin/new:1", "first/helper");
    let said = call(&a, m, "move", json!({ "from": "old.txt", "to": "lib" }), "toolu_8");
    assert_eq!(said, "old.txt moved to lib/old.txt");
    let said = call(&sub, m, "delete", json!({ "path": "gone.txt" }), "toolu_9");
    assert_eq!(said, "gone.txt deleted");
    assert!(p.exists("lib/old.txt") && !p.exists("old.txt") && !p.exists("gone.txt"));
    let log = p.cfork(&["log"]);
    assert!(log.contains("first/helper  gone.txt deleted  (mcp)"), "{log}");
    settled(&p);
}

/// From edits by both ways of asking to the commit of another agent, all of it out of commands
/// that see the project read-only.
#[test]
fn edits_that_go_to_another_agent() {
    let p = project();
    let (a, b) = (p.agent("First"), p.agent("Second"));
    let mut mcp = p.mcp_of(a.claude(CFORK, "harness"));
    let fix = json!({ "path": "a.txt", "old_string": "two", "new_string": "2" });
    assert_eq!(call(&a, &mut mcp, "edit", fix, "toolu_1"), "a.txt edited");
    a.bash("cfork-relay edit lib/one.txt --old 1 --new 11");
    a.bash("cfork-relay edit old.txt --old name --new NAME");
    // Newest first.
    let all = recorded(&p);
    let (fix, test) = (&all[2], &all[1]);

    let mut theirs = p.mcp_of(b.claude(CFORK, "harness"));
    let why = call(&b, &mut theirs, "why", json!({ "place": "a.txt:2" }), "toolu_2");
    assert!(why.contains(&format!("`cfork-relay land second --with {fix} --ask")), "{why}");
    let said = b.bash(&format!("cfork-relay land --with {fix} -m Fix || echo FAILED"));
    assert!(said.contains("FAILED") && said.contains("not yours to commit yet"), "{said}");
    let ask = format!("cfork-relay land --with {fix} --with {test} --ask -m Fix");
    let said = b.bash(&ask);
    assert!(said.contains("`cfork-relay land second --cancel`"), "{said}");
    let give = format!("cfork-relay give {fix} {test} --to second");
    let said = a.bash("echo x > a.txt");
    assert!(said.contains("ead-only") && said.contains(&format!("`{give}`")), "{said}");
    for said in [&why, &said] {
        assert!(!said.replace("cfork-relay", "").contains("cfork "), "{said}");
    }
    let head = || p.git(&["log", "-1", "--format=%s"]);
    assert_eq!(head(), "base\n");
    let said = a.bash(&give);
    assert!(said.contains("second lands it by itself now"), "{said}");
    wait_for(|| head() == "Fix\n", Duration::from_secs(20));
    let files = || p.git(&["show", "--format=", "--name-only", "HEAD"]);
    assert_eq!(files(), "a.txt\nlib/one.txt\n");

    // Without being asked, and the receiver lands it itself.
    a.bash("cfork-relay edit a.txt --old four --new 4");
    let more = &recorded(&p)[0];
    a.bash(&format!("cfork-relay give {more} --to second"));
    b.bash("cfork-relay edit tool.sh --old tool --new TOOL");
    let said = b.bash("cfork-relay land -m More");
    assert!(said.contains(&format!("with {more}, written by first")), "{said}");
    assert_eq!(files(), "a.txt\ntool.sh\n");
    is_by(&p, "a.txt:4", "first");
    a.bash("cfork-relay land -m Rest");
    assert_eq!(files(), "old.txt\n");
    settled(&p);
}
