//! Commits of one agent's work among others', and the copies they are tested in.

mod harness;

use harness::{Project, wait_for};
use std::time::Duration;

const LONG: Duration = Duration::from_secs(60);

fn shop() -> Project {
    Project::new(&[("src/price.py", "def total(items):\n    s = 0\n    return s\n")])
}

fn head(p: &Project) -> String {
    p.git(&["log", "-1", "--format=%s"]).trim().into()
}

#[test]
fn a_dry_run_says_whose_lines_come_along() {
    let p = shop();
    let (mut a, mut b) = (p.agent("First"), p.agent("Second"));
    a.write("src/new.py", "one = 1\ntwo = 2\n");
    b.read("src/new.py");
    b.edit("src/new.py", "two = 2\n", "two = 2\nthree = 3\n");
    b.write("src/own.py", "own = 1\n");
    a.write("src/else.py", "x = 1\n");
    p.put("docs/note.md", "by hand\n");
    let before = p.git(&["rev-parse", "HEAD"]);
    let said = b.bash_as_agent(&["land", "--dry-run"]);
    assert!(said.contains("would commit 2 files"), "{said}");
    assert!(said.contains("src/own.py  +1 -0") && said.contains("src/new.py  +3 -0"), "{said}");
    assert!(said.contains("first  src/new.py  +2 -0, because your e"), "{said}");
    assert!(said.contains("(line 3) builds on them"), "{said}");
    assert!(said.contains("docs/note.md (e") && !said.contains("else.py"), "{said}");
    assert!(said.contains("cfork land second --after first"), "{said}");
    assert_eq!(p.git(&["rev-parse", "HEAD"]), before, "nothing happened");
    // The landing itself says it too, to both.
    let said = p.cfork(&["land", "second"]);
    assert!(said.contains("by first (src/new.py +2 -0)"), "{said}");
    assert!(a.bash("true").contains("edits of yours that it builds on, in src/new.py"));
    p.cfork(&["land", "first"]);
    assert!(p.fails(&["land", "first", "--dry-run"]).contains("nothing that is not committed"));
    p.sound();
}

#[test]
fn a_dry_run_names_what_stands_in_the_way() {
    let p = shop();
    let (mut a, mut b) = (p.agent("First"), p.agent("Second"));
    a.read("src/price.py");
    b.read("src/price.py");
    a.edit("src/price.py", "    s = 0\n", "    s = 1\n");
    b.edit("src/price.py", "    s = 0\n", "    s = 2\n");
    let said = p.cfork(&["land", "second", "--dry-run"]);
    assert!(said.contains("it would not land") && said.contains("unsettled clashes"), "{said}");
    let said = p.cfork(&["land", "--all", "--dry-run"]);
    assert!(said.contains("Landing everybody would commit 1 file"), "{said}");
}

/// One agent's commit of everything had files in it that two others were still writing.
#[test]
fn everybodys_work_is_not_committed_while_somebody_is_at_it() {
    let p = shop();
    let (mut a, mut b, mut c) = (p.agent("First"), p.agent("Second"), p.agent("Third"));
    a.write("src/one.py", "one = 1\n");
    b.write("src/two.py", "two = (\n");
    b.write("src/more.py", "more = 1\n");
    c.write("src/three.py", "three = 3\n");
    c.stop();
    let refused = |said: &str| {
        assert!(said.contains("in the middle of a turn"), "{said}");
        assert!(said.contains("second: src/more.py, src/two.py"), "{said}");
        assert!(!said.contains("one.py") && !said.contains("three.py"), "{said}");
        assert!(said.contains("cfork land first") && said.contains("--unfinished"), "{said}");
    };
    refused(&a.bash_as_agent(&["land", "--all", "-m", "All"]));
    assert_eq!(head(&p), "base");
    let said = a.bash_as_agent(&["land", "--all", "--dry-run"]);
    assert!(said.contains("would commit 4 files") && said.contains("not land"), "{said}");
    // The person is told as well, about everybody who is at work.
    let said = p.fails(&["land", "--all"]);
    assert!(said.contains("first: src/one.py") && said.contains("second: "), "{said}");
    // With the others done there is nothing to ask.
    b.write("src/two.py", "two = 2\n");
    b.stop();
    a.bash_as_agent(&["land", "--all", "-m", "All"]);
    assert_eq!(head(&p), "All");
    assert_eq!(p.git(&["show", "HEAD:src/two.py"]), "two = 2\n");
    // Or somebody knows better.
    b.write("src/two.py", "two = 22\n");
    a.bash_as_agent(&["land", "--all", "--unfinished", "-m", "Agreed"]);
    assert_eq!(head(&p), "Agreed");
    p.sound();
}

#[test]
fn everybodys_work_is_tested_too() {
    let p = shop();
    let mut a = p.agent("First");
    a.write("src/one.py", "one = 1\n");
    p.git(&["config", "cfork.test", "grep -q 'one = 11' src/one.py"]);
    let said = a.bash_as_agent(&["land", "--all", "-m", "All"]);
    assert!(said.contains("failed on the tree to be committed"), "{said}");
    assert_eq!(head(&p), "base");
    a.write("src/one.py", "one = 11\n");
    a.bash_as_agent(&["land", "--all", "-m", "All"]);
    assert_eq!(head(&p), "All");
}

/// It went into the commit, although the folder did not show it.
#[test]
fn a_hidden_edit_is_not_committed() {
    let p = shop();
    let mut a = p.agent("First");
    a.read("src/price.py");
    a.edit("src/price.py", "    s = 0\n", "    s = 42\n");
    a.write("src/new.py", "one = 1\n");
    p.cfork(&["hide", "e1"]);
    let said = p.cfork(&["land", "first", "--dry-run"]);
    assert!(said.contains("1 file:\n  src/new.py"), "{said}");
    assert!(said.contains("as hidden:\n  src/price.py (e1)"), "{said}");
    assert!(p.cfork(&["land", "first"]).contains("as hidden:\n  src/price.py (e1)"));
    assert!(!p.git(&["show", "HEAD"]).contains("s = 42"));
    assert!(p.fails(&["land", "first"]).contains("nothing but hidden edits"));
    p.cfork(&["unhide", "e1"]);
    p.cfork(&["land", "first"]);
    assert!(p.git(&["show", "HEAD"]).contains("+    s = 42"));
    p.sound();
}

#[test]
fn starting_to_build_on_somebody_is_said_once() {
    let p = shop();
    let (mut a, mut b) = (p.agent("First"), p.agent("Second"));
    a.write("src/new.py", "one = 1\ntwo = 2\n");
    b.read("src/new.py");
    let said = b.edit("src/new.py", "two = 2\n", "two = 2\nthree = 3\n");
    let note = "your edit to src/new.py builds on uncommitted lines of first";
    assert!(said.contains(note), "{said}");
    assert!(said.contains("cfork land second --after first"), "{said}");
    let said = b.edit("src/new.py", "two = 2\n", "two = 22\n");
    assert!(!said.contains("builds on uncommitted"), "once is enough: {said}");
    // Beside each other, or on what is committed, there is nothing to say.
    b.read("src/price.py");
    assert!(!b.edit("src/price.py", "    s = 0\n", "    s = 1\n").contains("builds on"));
    p.cfork(&["land", "first"]);
    p.cfork(&["land", "second"]);
    a.read("src/price.py");
    assert!(!a.edit("src/price.py", "    s = 1\n", "    s = 3\n").contains("builds on"));
}

/// A cache that one agent made and something else removed stood in the way of everybody's commits,
/// and would have been in that agent's.
#[test]
fn what_came_and_went_is_nobodys_work() {
    let p = shop();
    let (mut a, mut b) = (p.agent("First"), p.agent("Second"));
    a.write("src/new.py", "one = 1\n");
    a.write("cache/package.json", "{}\n");
    b.write("src/other.py", "two = 2\n");
    p.cfork(&["stop"]);
    std::fs::remove_dir_all(p.root.join("cache")).unwrap();
    std::fs::remove_file(p.root.join("src/price.py")).unwrap();
    let status = p.cfork(&["status"]);
    assert!(status.contains("1 edit in src/new.py") && !status.contains("cache"), "{status}");
    assert!(status.contains("src/price.py"), "Git has that one: {status}");
    for (who, file) in [("second", "src/other.py\n"), ("first", "src/new.py\n")] {
        let plan = p.cfork(&["land", who, "--dry-run"]);
        assert!(!plan.contains("cache") && !plan.contains("unclear"), "{plan}");
        p.cfork(&["land", who, "-m", who]);
        assert_eq!(p.git(&["show", "--format=", "--name-only", "HEAD"]), file);
    }
}

#[test]
fn landing_after_somebody_else() {
    let p = shop();
    let (mut a, mut b) = (p.agent("First"), p.agent("Second"));
    a.write("src/new.py", "one = 1\n");
    b.read("src/new.py");
    b.edit("src/new.py", "one = 1\n", "one = 1\ntwo = 2\n");
    let test = "grep -q two src/new.py && ! grep -rq later src";
    let said = b.bash_as_agent(&["land", "--after", "first", "-m", "Add two", "--test", test]);
    assert!(said.contains("second lands by itself as soon as first has"), "{said}");
    assert!(p.cfork(&["status"]).contains("lands after first"));
    assert!(a.bash("true").contains("second lands as soon as you have landed"));
    // Neither further work nor a new daemon gets in the way.
    b.write("src/more.py", "later = 1\n");
    p.restart();
    assert!(p.fails(&["land", "first", "--after", "second"]).contains("already waits for first"));
    assert_eq!(head(&p), "base");
    p.cfork(&["land", "first", "-m", "Add one"]);
    wait_for(|| head(&p) == "Add two", LONG);
    assert_eq!(p.git(&["show", "--format=", "--name-only", "HEAD"]), "src/new.py\n");
    assert_eq!(p.git(&["show", "HEAD~1:src/new.py"]), "one = 1\n", "each has their own");
    let mut said = String::new();
    let mut told = || {
        said += &b.bash("true");
        said.contains("first has landed, and then yours by itself. Landed second as")
    };
    wait_for(&mut told, LONG);
    assert!(said.contains("made it after you asked:\n  src/more.py (e"), "{said}");
    assert!(!p.cfork(&["status"]).contains("lands after"));
    // Nothing to wait for: at once.
    let said = p.cfork(&["land", "second", "--after", "first", "-m", "More"]);
    assert!(said.contains("nothing to wait for") && said.contains("Landed second"), "{said}");
    p.sound();
}

#[test]
fn a_landing_that_waited_and_failed_is_reported() {
    let p = shop();
    let (mut a, mut b) = (p.agent("First"), p.agent("Second"));
    a.write("src/one.py", "one = 1\n");
    b.write("src/two.py", "two = 2\n");
    let test = "echo looking; echo two is wrong >&2; false";
    b.bash_as_agent(&["land", "--after", "first", "--test", test]);
    assert_eq!(b.stop(), "", "it may end its turn");
    p.cfork(&["land", "first", "-m", "One"]);
    let mut said = String::new();
    let mut told = || {
        said += &b.bash("true");
        said.contains("second could not land after it")
    };
    wait_for(&mut told, LONG);
    assert!(said.contains("not landed: `echo looking") && said.contains("two is wrong"), "{said}");
    assert_eq!(head(&p), "One");
    // Called off, it stays where it is.
    a.write("src/one.py", "one = 11\n");
    b.bash_as_agent(&["land", "--after", "first"]);
    assert!(p.cfork(&["land", "second", "--cancel"]).contains("no longer waits"));
    p.cfork(&["land", "first", "-m", "Eleven"]);
    std::thread::sleep(Duration::from_millis(2500));
    assert_eq!(head(&p), "Eleven");
}

/// Both agents of a circle would wait for ever; so would one whose counterpart has gone home.
#[test]
fn whoever_waits_hears_that_the_other_is_gone() {
    let p = shop();
    let (mut a, mut b) = (p.agent("First"), p.agent("Second"));
    a.write("src/one.py", "one = 1\n");
    b.write("src/two.py", "two = 2\n");
    b.bash_as_agent(&["land", "--after", "first"]);
    a.hook("SessionEnd", serde_json::json!({}));
    let mut said = String::new();
    let mut told = || {
        said += &b.bash("true");
        said.contains("first ended without landing, and second still waits")
    };
    wait_for(&mut told, LONG);
    std::thread::sleep(Duration::from_millis(1500));
    assert!(!b.bash("true").contains("ended without landing"), "once");
    // It still does what it was asked for.
    p.cfork(&["land", "first"]);
    wait_for(|| p.git(&["log", "--format=%b", "-1"]).contains("Branch: second"), LONG);
}

#[test]
fn a_commit_by_hand_ends_the_waiting() {
    let p = shop();
    let (mut a, mut b) = (p.agent("First"), p.agent("Second"));
    a.write("src/one.py", "one = 1\n");
    b.write("src/two.py", "two = 2\n");
    b.bash_as_agent(&["land", "--after", "first"]);
    p.git(&["add", "-A"]);
    p.git(&["commit", "-qm", "All of it"]);
    let mut said = String::new();
    let mut told = || {
        said += &b.bash("true");
        said.contains("a commit made by hand has it")
    };
    wait_for(&mut told, LONG);
    assert_eq!(head(&p), "All of it");
}

/// One build failed because another started in the same directory.
/// As the instructions say it, and with the names `cfork dev` has for views.
#[test]
fn a_check_takes_the_name_of_a_view() {
    let p = shop();
    let (mut a, mut b) = (p.agent("First"), p.agent("Second"));
    a.write("one", "1\n");
    b.write("two", "2\n");
    assert!(a.bash("cfork check merged -- 'ls one two && echo both'").contains("both"));
    assert!(a.bash("cfork check mine -- 'ls one && ! test -e two && echo one'").contains("one"));
    assert!(a.bash("cfork check second -- 'ls two && ! test -e one && echo two'").contains("two"));
    let err = p.fails(&["check", "merged"]);
    assert!(err.contains("`cfork check merged -- npm test`"), "{err}");
    // Somebody forgot the dashes.
    let err = p.fails(&["check", "npm", "test"]);
    assert!(err.contains("cfork check merged -- npm test"), "{err}");
    let err = p.fails(&["check", "pytest"]);
    assert!(err.contains("cfork check merged -- pytest"), "{err}");
    p.git(&["config", "cfork.test", "test -e one && test -e two"]);
    p.cfork(&["check", "merged"]);
}

#[test]
fn two_checks_in_one_copy_take_turns() {
    let p = shop();
    let (mut a, mut b) = (p.agent("First"), p.agent("Second"));
    a.write("src/new.py", "one = 1\n");
    let (started, go) = (p.root.with_file_name("started"), p.root.with_file_name("go"));
    // Fails if anybody else is in there, or the files change meanwhile.
    let build = format!(
        "mkdir busy && touch {} && until test -e {}; do sleep 0.05; done; \
         ! grep two src/new.py && rmdir busy && echo first is through",
        started.display(),
        go.display()
    );
    let first = a.start(&format!("cfork check -- '{build}'"));
    wait_for(|| started.exists(), LONG);
    b.read("src/new.py");
    b.edit("src/new.py", "one = 1\n", "one = 1\ntwo = 2\n");
    let second = b.start("cfork check -- 'mkdir busy && grep two src/new.py && rmdir busy'");
    // Another view is another copy.
    assert!(b.bash("cfork check --mine -- 'echo mine is free'").contains("mine is free"));
    std::fs::write(go, "").unwrap();
    let said = a.finish(first);
    assert!(said.contains("first is through"), "{said}");
    let said = b.finish(second);
    assert!(said.contains("waiting for first, who runs `mkdir busy"), "{said}");
    assert!(said.contains("two = 2"), "what is there when its turn comes: {said}");
    // A check inside a check does not wait for itself.
    assert!(a.bash("cfork check -- 'cfork check -- echo inner'").contains("inner"));
}

#[test]
fn a_landing_without_a_test_mentions_tests_once() {
    let p = shop();
    let mut a = p.agent("First");
    a.write("src/one.py", "one = 1\n");
    let said = p.cfork(&["land", "first"]);
    assert!(said.contains("git config cfork.test"), "{said}");
    p.restart();
    a.write("src/two.py", "two = 2\n");
    assert!(!p.cfork(&["land", "first"]).contains("cfork.test"), "once per project");
    // Whoever has one need not hear of it.
    let p = shop();
    let mut a = p.agent("First");
    a.write("src/one.py", "one = 1\n");
    assert!(!p.cfork(&["land", "first", "--no-test"]).contains("cfork.test"));
    a.write("src/two.py", "two = 2\n");
    p.git(&["config", "cfork.test", "test -e src/two.py"]);
    assert!(!p.cfork(&["land", "first"]).contains("cfork.test"));
}

#[test]
fn an_idle_agent_in_t3_code_is_woken_with_the_result() {
    use std::os::unix::fs::PermissionsExt;
    let p = shop();
    let (cli, sent) = (p.root.with_file_name("t3"), p.root.with_file_name("sent"));
    let script = format!("#!/bin/sh\n[ \"$2\" = send ] && echo \"$3: $4\" >> {}\n", sent.display());
    std::fs::write(&cli, script).unwrap();
    std::fs::set_permissions(&cli, std::fs::Permissions::from_mode(0o755)).unwrap();
    let mut a = p.agent("First");
    let mut b = p.agent_in_t3("Second", "thread-2", &cli.display().to_string());
    a.write("src/one.py", "one = 1\n");
    b.write("src/two.py", "two = 2\n");
    b.bash_as_agent(&["land", "--after", "first"]);
    b.stop();
    p.cfork(&["land", "first"]);
    wait_for(|| std::fs::read_to_string(&sent).is_ok_and(|s| s.contains("Landed second as")), LONG);
    let said = std::fs::read_to_string(&sent).unwrap();
    assert!(said.starts_with("thread-2: [clusterfork] first has landed"), "{said}");
    assert!(!b.bash("true").contains("Landed second"), "told once");
}

/// A long test is no reason to fail because somebody else was faster.
#[test]
fn a_commit_during_the_test_starts_the_landing_again() {
    let p = shop();
    let (mut a, mut b) = (p.agent("First"), p.agent("Second"));
    a.write("src/one.py", "one = 1\n");
    b.write("src/two.py", "two = 2\n");
    let runs = p.root.with_file_name("runs");
    let test = format!(
        "ls src | tr '\\n' ' ' >> {0}; echo >> {0}; until test -e src/two.py; do sleep 0.05; done",
        runs.display()
    );
    let landing = a.start(&format!("cfork land first --test \"{test}\""));
    wait_for(|| runs.exists(), LONG);
    p.git(&["add", "src/two.py"]);
    p.git(&["commit", "-qm", "Two"]);
    // The first test never finishes by itself. Git makes it obsolete.
    wait_for(|| std::fs::read_to_string(&runs).unwrap().contains("two.py"), LONG);
    let said = a.finish(landing);
    assert!(said.contains("once more on top of that") && said.contains("Landed first"), "{said}");
    let runs = std::fs::read_to_string(runs).unwrap();
    assert_eq!(runs, "one.py price.py \none.py price.py two.py \n", "tested with the other's work");
    assert_eq!(p.git(&["log", "--format=%s"]), "First\nTwo\nbase\n");
}

#[test]
fn a_waiting_landing_outlives_the_daemon() {
    let p = shop();
    let (mut a, mut b) = (p.agent("First"), p.agent("Second"));
    a.write("src/one.py", "one = 1\n");
    b.write("src/two.py", "two = 2\n");
    let (runs, go) = (p.root.with_file_name("runs"), p.root.with_file_name("go"));
    let test = format!(
        "echo run >> {}; until test -e {}; do sleep 0.05; done",
        runs.display(),
        go.display()
    );
    b.bash_as_agent(&["land", "--after", "first", "--test", &test]);
    p.cfork(&["land", "first"]);
    wait_for(|| runs.exists(), LONG);
    let pid = p.pid();
    harness::kill(&pid);
    wait_for(|| !harness::runs(&pid), LONG);
    p.cfork(&["status"]);
    // Longer than the new daemon takes to look for landings that are due.
    std::thread::sleep(Duration::from_millis(2500));
    assert_eq!(std::fs::read_to_string(&runs).unwrap(), "run\n", "not started a second time");
    std::fs::write(go, "").unwrap();
    wait_for(|| p.git(&["log", "--format=%b", "-1"]).contains("Branch: second"), LONG);
    assert!(b.bash("true").contains("Landed second as"));
}

/// Seven subagents of one session shared a branch, and none could commit its own part.
#[test]
fn a_subagent_lands_its_own_work() {
    let p = shop();
    let mut main = p.agent("First");
    let (mut one, mut two) = (main.subagent("Worker"), main.subagent("Worker"));
    main.write("src/main.py", "main = 1\n");
    one.write("src/one.py", "one = 1\n");
    one.write("src/both.py", "a = 1\nb = 1\nc = 1\nd = 1\ne = 1\nf = 1\n");
    two.read("src/both.py");
    two.edit("src/both.py", "f = 1\n", "f = 2\n");
    two.write("src/two.py", "two = 1\n");
    let status = p.cfork(&["status"]);
    assert!(status.contains("  first/worker    2 edits"), "{status}");
    assert!(status.contains("  first/worker-2  2 edits"), "{status}");

    let said = two.bash_as_agent(&["land", "--dry-run"]);
    assert!(said.contains("would commit 2 files"), "{said}");
    assert!(said.contains("first/worker  src/both.py  +5 -0"), "{said}");
    assert!(!said.contains("one.py") && !said.contains("main.py"), "{said}");
    let diff = p.cfork(&["diff", "first/worker"]);
    assert!(diff.contains("one.py") && !diff.contains("two.py"), "{diff}");

    let said = one.bash_as_agent(&["land", "-m", "One"]);
    assert!(said.contains("Landed first/worker as") && said.contains("2 files"), "{said}");
    assert_eq!(p.git(&["show", "HEAD:src/both.py"]), "a = 1\nb = 1\nc = 1\nd = 1\ne = 1\nf = 1\n");
    assert!(p.git(&["status", "--short"]).contains("src/two.py"));
    let said = p.cfork(&["land", "worker-2", "-m", "Two"]);
    assert!(said.contains("Landed first/worker-2 as") && !said.contains("including"), "{said}");
    assert!(p.git(&["show", "HEAD:src/both.py"]).contains("f = 2"));
    let said = main.bash_as_agent(&["land", "-m", "Rest"]);
    assert!(said.contains("Landed first as") && said.contains("1 file"), "{said}");
    assert!(p.git(&["status", "--short"]).trim().is_empty());
    p.sound();
}

#[test]
fn a_landing_after_a_subagent() {
    let p = shop();
    let main = p.agent("First");
    let (mut one, mut two) = (main.subagent("Worker"), main.subagent("Worker"));
    one.write("src/one.py", "a = 1\n");
    two.read("src/one.py");
    two.edit("src/one.py", "a = 1\n", "a = 1\nb = 1\n");
    let said = two.bash_as_agent(&["land", "-m", "Two", "--after", "first/worker"]);
    assert!(said.contains("as soon as first/worker has"), "{said}");
    one.bash_as_agent(&["land", "-m", "One"]);
    wait_for(|| head(&p) == "Two", LONG);
    assert_eq!(p.git(&["log", "-3", "--format=%s"]), "Two\nOne\nbase\n");
    p.sound();
}

/// Two lines in a README stood beside somebody else's, and 22 finished files waited for it.
#[test]
fn a_file_can_be_left_out() {
    let p = shop();
    let (mut a, mut b) = (p.agent("First"), p.agent("Second"));
    a.write("README.md", "one\n");
    b.read("README.md");
    b.edit("README.md", "one\n", "one\ntwo\n");
    b.write("src/b.py", "b = 1\n");
    b.write("docs/b/c.md", "c\n");
    let said = b.bash_as_agent(&["land", "--dry-run"]);
    assert!(said.contains("To commit the rest now: `--without README.md`"), "{said}");
    assert!(p.fails(&["land", "second", "--without", "other"]).contains("nothing of other"));
    let said = b.bash_as_agent(&["land", "-m", "B", "--without", "README.md", "--without", "docs"]);
    assert!(said.contains("1 file") && !said.contains("by first"), "{said}");
    assert!(said.contains("Left out as asked") && said.contains("docs/b/c.md"), "{said}");
    assert_eq!(p.git(&["show", "--format=", "--name-only", "HEAD"]).trim(), "src/b.py");
    assert_eq!(p.file("README.md"), "one\ntwo\n");
    let said = p.fails(&["land", "first", "--without", "README.md"]);
    assert!(said.contains("nothing but what you left out"), "{said}");
    assert!(
        p.cfork(&["land", "second", "--after", "first", "--without", "docs"]).contains("1 file")
    );
    p.cfork(&["land", "first", "-m", "A"]);
    wait_for(|| head(&p) != "A" && head(&p) != "B", LONG);
    assert_eq!(p.git(&["show", "HEAD:README.md"]), "one\ntwo\n");
    assert!(p.git(&["status", "--short"]).contains("docs/"));
    p.sound();
}

const TOTAL: &str = "def total(items):\n    return 0\n";
const CART: &str = "from price import total\n\nprint(total([]))\n";

fn stand() -> Project {
    Project::new(&[("src/shop.py", "open = 1\n")])
}

/// Its commit had a call of a function that only somebody else's uncommitted file defines.
#[test]
fn a_landing_stops_that_uses_what_is_not_committed() {
    let p = stand();
    let (mut a, mut b) = (p.agent("First"), p.agent("Second"));
    b.write("src/price.py", TOTAL);
    a.write("src/cart.py", CART);
    let ran = p.root.with_file_name("ran");
    let test = format!("touch {}", ran.display());
    let refused = |said: &str| {
        assert!(said.contains("not landed: it uses what is not committed yet"), "{said}");
        assert!(said.contains("\n  src/price.py of second (`total`)\n"), "{said}");
        assert!(said.contains("`cfork land first --after second --message 'The cart'"), "{said}");
        assert!(said.contains("add `--lacking`") && !said.contains("subagents"), "{said}");
    };
    let land = ["land", "-m", "The cart", "--test", &test];
    // Somebody still at work, somebody who is done, and the person asking.
    refused(&a.fails(&land));
    b.stop();
    refused(&a.fails(&land));
    refused(&p.fails(&["land", "first", "-m", "The cart", "--test", &test]));
    assert!(!ran.exists() && head(&p) == "base", "neither tested nor committed");
    // A dry run goes well and says the same.
    let said = p.cfork(&["land", "first", "--dry-run", "-m", "The cart"]);
    assert!(said.contains("would commit 1 file") && said.contains("it would not land"), "{said}");
    refused(&said);
    assert_eq!(said.matches("src/price.py").count(), 1, "once is enough: {said}");
    let said = p.cfork(&["land", "first", "--dry-run", "--lacking"]);
    assert!(!said.contains("would not land") && said.contains("not committed yet: src/price"));
    // Without the file that uses it there is nothing to stop.
    a.write("src/other.py", "other = 1\n");
    a.bash_as_agent(&["land", "-m", "Other", "--without", "src/cart.py"]);
    assert_eq!(head(&p), "Other");
    // Names may be wrong.
    let said = a.bash_as_agent(&["land", "-m", "The cart", "--lacking", "--test", &test]);
    assert!(said.contains("Landed first as") && ran.exists(), "{said}");
    assert!(said.contains("not committed yet: src/price.py of second (`total`)"), "{said}");
    p.sound();
}

#[test]
fn everybodys_work_lacks_nothing() {
    let p = stand();
    let (mut a, mut b) = (p.agent("First"), p.agent("Second"));
    b.write("src/price.py", TOTAL);
    a.write("src/cart.py", CART);
    b.stop();
    a.bash_as_agent(&["land", "--all", "-m", "All"]);
    assert_eq!(head(&p), "All");
}

/// The command that the refusal names does it.
#[test]
fn what_it_uses_lands_first() {
    let p = stand();
    let (mut a, mut b) = (p.agent("First"), p.agent("Second"));
    b.write("src/price.py", TOTAL);
    a.write("src/cart.py", CART);
    let said = a.bash("cfork land -m \"Cart, it's\" || true");
    let command = said.split('`').find(|c| c.contains("--after")).unwrap();
    let said = a.bash(command);
    assert!(said.contains("as soon as second has") && !said.contains("also uses"), "{said}");
    // Going on with one's work stops nobody who waited, be it here or there.
    a.write("src/price_list.py", "from price import total\n");
    p.cfork(&["land", "second", "-m", "Price"]);
    b.edit("src/price.py", "    return 0\n", "    return 1\n");
    wait_for(|| head(&p) == "Cart, it's", LONG);
    assert_eq!(p.git(&["log", "--format=%s"]), "Cart, it's\nPrice\nbase\n");
    p.sound();
}

/// What it uses of its own was changed meanwhile as well, and so was the other's.
#[test]
fn later_work_does_not_stop_a_landing_that_waited() {
    let p = stand();
    let (mut a, mut b) = (p.agent("First"), p.agent("Second"));
    b.write("src/price.py", TOTAL);
    a.write("src/tax.py", "def tax():\n    return 1\n");
    a.write("src/cart.py", &format!("from tax import tax\n{CART}print(tax())\n"));
    let test = "until test -e ../../../go; do sleep 0.05; done";
    let go = p.root.with_file_name("go");
    let test = test.replace("../../../go", &go.display().to_string());
    a.bash_as_agent(&["land", "--after", "second", "-m", "Cart", "--test", "true"]);
    a.edit("src/tax.py", "    return 1\n", "    return 2\n");
    let landing = b.start(&format!("cfork land -m Price --test '{test}'"));
    // After its landing was put together, and before the other one's is.
    std::thread::sleep(Duration::from_millis(500));
    b.edit("src/price.py", "    return 0\n", "    return 1\n");
    std::fs::write(go, "").unwrap();
    assert!(b.finish(landing).contains("Landed second"));
    wait_for(|| head(&p) == "Cart", LONG);
    assert_eq!(p.git(&["show", "HEAD:src/tax.py"]), "def tax():\n    return 1\n");
    assert_eq!(p.git(&["show", "HEAD:src/price.py"]), TOTAL);
    wait_for(|| p.git(&["status", "--short"]) == " M src/price.py\n M src/tax.py\n", LONG);
    p.sound();
}

/// Neither can be first, and whoever waits for the other would wait for ever.
#[test]
fn two_that_use_each_others_work() {
    let p = stand();
    let (mut a, mut b) = (p.agent("First"), p.agent("Second"));
    a.write("src/cart.py", &format!("{CART}\ndef count():\n    return 1\n"));
    b.write("src/price.py", &format!("from cart import count\n\n\n{TOTAL}\nprint(count())\n"));
    let refused = |said: &str, me: &str, other: &str| {
        assert!(said.contains("not landed"), "{said}");
        assert!(said.contains(&format!("{other} uses work of {me}, too")), "{said}");
        assert!(!said.contains("--after"), "that would never end: {said}");
        assert!(said.contains("`--lacking`") && said.contains("`cfork land --all`"), "{said}");
    };
    refused(&a.fails(&["land"]), "first", "second");
    refused(&b.fails(&["land"]), "second", "first");
    refused(&a.fails(&["land", "--after", "second"]), "first", "second");
    refused(&b.fails(&["land", "--after", "first"]), "second", "first");
    assert!(!p.cfork(&["status"]).contains("lands after"));
    // With the flag one follows the other, which hears that it is waited for.
    a.bash_as_agent(&["land", "--after", "second", "-m", "Cart", "--lacking"]);
    assert!(p.cfork(&["status"]).contains("lands after second"));
    let said = b.fails(&["land", "-m", "Price"]);
    assert!(said.contains("first waits for second and lands right after it"), "{said}");
    assert!(!said.contains("--after"), "{said}");
    let said = b.fails(&["land", "--after", "first"]);
    assert!(said.contains("first waits for second and lands right after it"), "{said}");
    b.bash_as_agent(&["land", "-m", "Price", "--lacking"]);
    wait_for(|| head(&p) == "Cart", LONG);
    wait_for(|| p.git(&["status", "--short"]).is_empty(), LONG);
    p.sound();
}

/// An editor does that with every change. The index would be behind for good, and the next
/// `git commit` would take everything back.
#[test]
fn a_landing_while_git_has_the_index() {
    let p = stand();
    let mut a = p.agent("First");
    a.write("src/price.py", TOTAL);
    let lock = p.root.join(".git/index.lock");
    std::fs::write(&lock, "").unwrap();
    let editor = std::thread::spawn(move || {
        std::thread::sleep(Duration::from_millis(600));
        std::fs::remove_file(lock).unwrap();
    });
    a.bash_as_agent(&["land", "-m", "Price"]);
    editor.join().unwrap();
    assert_eq!(head(&p), "Price");
    assert_eq!(p.git(&["status", "--short"]), "");
}

/// What is written while Git has the folder is not looked at. It must not be missing in silence.
#[test]
fn what_is_written_while_git_works_is_waited_for() {
    let p = stand();
    let lock = p.root.join(".git/index.lock");
    std::fs::write(&lock, "").unwrap();
    p.put("src/new.py", "new = 1\n");
    let git = std::thread::spawn({
        let lock = lock.clone();
        move || {
            std::thread::sleep(Duration::from_millis(600));
            std::fs::remove_file(lock).unwrap();
        }
    });
    assert!(p.cfork(&["check", "--", "cat src/new.py"]).contains("new = 1"));
    git.join().unwrap();
    // One that stays is waited for only so long, also while Git reads something for somebody.
    let mut reader = p.command("git");
    let reader = reader.args(["cat-file", "--batch"]).stdin(std::process::Stdio::piped());
    let mut reader = reader.spawn().unwrap();
    std::fs::write(&lock, "").unwrap();
    p.put("src/newer.py", "newer = 1\n");
    let said = p.fails(&["check", "--", "cat src/newer.py"]);
    assert!(said.contains("a Git command has: src/newer.py"), "{said}");
    let said = p.fails(&["land", "--all", "-m", "All"]);
    assert!(said.contains("just being written") && said.contains("src/newer.py"), "{said}");
    drop(reader.stdin.take());
    reader.wait().unwrap();
    std::fs::remove_file(&lock).unwrap();
    p.cfork(&["land", "--all", "-m", "All"]);
    assert!(p.git(&["show", "--stat"]).contains("src/newer.py"));
    // Nobody waits for a program that has its file open all the time, but it is named.
    use std::io::Write;
    let mut log = std::fs::File::create(p.root.join("log.txt")).unwrap();
    log.write_all(b"one\n").unwrap();
    std::thread::sleep(Duration::from_secs(6));
    let begun = std::time::Instant::now();
    let said = p.fails(&["check", "--", "false"]);
    assert!(begun.elapsed() < Duration::from_secs(3), "{said}");
    // Only Linux can tell that it is open. Elsewhere it is read as it is.
    if cfg!(target_os = "linux") && std::env::var_os("CFORK_LIKE_MACOS").is_none() {
        assert!(said.contains("just being written") && said.contains("log.txt"), "{said}");
    }
    p.put("src/more.py", "more = 1\n");
    let said = p.cfork(&["land", "--all", "--dry-run"]);
    assert!(said.contains("src/more.py") && !said.contains("not landed"), "{said}");
}

#[test]
fn a_landing_that_waited_still_lacks_a_thirds() {
    let p = stand();
    let (mut a, mut b, mut c) = (p.agent("First"), p.agent("Second"), p.agent("Third"));
    b.write("src/price.py", TOTAL);
    c.write("src/tax.py", "def tax():\n    return 1\n");
    a.write("src/cart.py", &format!("from tax import tax\n{CART}print(tax())\n"));
    let said = a.fails(&["land"]);
    assert!(said.contains("src/price.py of second") && said.contains("src/tax.py of third"));
    assert!(said.contains("The rest has to be in by then"), "{said}");
    let said = a.bash_as_agent(&["land", "--after", "second", "-m", "Cart", "--test", "test -d ."]);
    assert!(said.contains("It also uses src/tax.py of third (`tax`)"), "{said}");
    p.cfork(&["land", "second", "-m", "Price"]);
    let mut said = String::new();
    let mut told = || {
        said += &a.bash("true");
        said.contains("first could not land after it")
    };
    wait_for(&mut told, LONG);
    assert_eq!(head(&p), "Price");
    assert!(said.contains("src/tax.py of third (`tax`)") && !said.contains("src/price"), "{said}");
    let command = said.split('`').find(|c| c.contains("--after")).unwrap();
    assert_eq!(command, "cfork land first --after third --message Cart --test 'test -d .'");
    a.bash(command);
    p.cfork(&["land", "third", "-m", "Tax"]);
    wait_for(|| head(&p) == "Cart", LONG);
    // Who wants it in any case says so when asking.
    c.write("src/rate.py", "def rate():\n    return 1\n");
    b.write("src/more.py", "more = 1\n");
    a.write("src/page.py", "from rate import rate\n\nprint(rate())\n");
    let said = a.bash_as_agent(&["land", "--after", "second", "-m", "Page", "--lacking"]);
    assert!(!said.contains("It also uses"), "{said}");
    p.restart();
    p.cfork(&["land", "second", "-m", "More"]);
    wait_for(|| head(&p) == "Page", LONG);
    p.sound();
}

/// To wait for the one that needs the other is to wait for both.
#[test]
fn the_last_of_several_is_the_one_to_wait_for() {
    let p = stand();
    let (mut a, mut b, mut c) = (p.agent("First"), p.agent("Second"), p.agent("Third"));
    b.write("src/rate.py", "def rate():\n    return 1\n");
    c.write("src/price.py", &format!("from rate import rate\n\n\n{TOTAL}\nprint(rate())\n"));
    a.write("src/cart.py", &format!("from rate import rate\n{CART}print(rate())\n"));
    let said = a.fails(&["land"]);
    assert!(said.contains("cfork land first --after third"), "{said}");
}

/// The commit has the function as it was, and that is good enough.
#[test]
fn a_function_that_somebody_changes_stops_nobody() {
    let p = Project::new(&[("src/price.py", TOTAL)]);
    let (mut a, mut b) = (p.agent("First"), p.agent("Second"));
    b.read("src/price.py");
    b.edit("src/price.py", "    return 0\n", "    return 1\n");
    a.write("src/cart.py", CART);
    let said = a.bash_as_agent(&["land", "-m", "Cart"]);
    assert!(said.contains("Landed first as"), "{said}");
    assert!(said.contains("not committed yet: src/price.py of second (`total`)"), "{said}");
    p.sound();
}

/// What is hidden does not land, so it has to be put back first. More of that is in `hidden.rs`.
#[test]
fn hidden_work_is_nothing_to_wait_for() {
    let p = stand();
    let (mut a, mut b) = (p.agent("First"), p.agent("Second"));
    b.write("src/price.py", TOTAL);
    a.write("src/cart.py", CART);
    p.cfork(&["hide", "second"]);
    let said = a.fails(&["land", "--after", "second"]);
    assert!(said.contains("src/price.py of second (`total`), hidden by hana"), "{said}");
    assert!(!said.contains("--after"), "{said}");
    p.cfork(&["unhide", "second"]);
    assert!(a.fails(&["land"]).contains("cfork land first --after second"));
}

/// Nobody is there to agree with.
#[test]
fn what_uses_it_in_turn_is_of_somebody_who_has_left() {
    let p = stand();
    let (mut a, mut b) = (p.agent("First"), p.agent("Second"));
    a.write("src/cart.py", &format!("{CART}\ndef count():\n    return 1\n"));
    b.write("src/price.py", &format!("from cart import count\n\n\n{TOTAL}\nprint(count())\n"));
    b.hook("SessionEnd", serde_json::json!({}));
    let said = a.fails(&["land", "-m", "Cart"]);
    assert!(said.contains("second uses work of first, too, and is gone"), "{said}");
    assert!(!said.contains("--after") && !said.contains("Agree"), "{said}");
    a.bash_as_agent(&["land", "-m", "Cart", "--lacking"]);
    a.bash("cfork land second");
    assert_eq!(p.git(&["status", "--short"]), "");
    p.sound();
}

#[test]
fn what_one_leaves_out_oneself_is_missing_too() {
    let p = stand();
    let mut a = p.agent("First");
    a.write("src/price.py", TOTAL);
    a.write("src/cart.py", CART);
    let land = ["land", "-m", "Cart", "--without", "src/price.py"];
    let said = a.fails(&land);
    assert!(said.contains("src/price.py of first (`total`)"), "{said}");
    assert!(said.contains("is first's own and was left out"), "{said}");
    assert!(!said.contains("--after"), "nobody waits for oneself: {said}");
    let said = a.bash_as_agent(&[&land[..], &["--lacking"]].concat());
    assert!(said.contains("Left out as asked") && said.contains("uses that"), "{said}");
    a.bash_as_agent(&["land", "-m", "Price"]);
    p.sound();
}

/// The result tells of what is missing then, and not of what was missing before the test.
#[test]
fn what_was_missing_comes_during_the_test() {
    let p = stand();
    let (mut a, mut b) = (p.agent("First"), p.agent("Second"));
    b.write("src/price.py", TOTAL);
    a.write("src/cart.py", CART);
    let (runs, go) = (p.root.with_file_name("runs"), p.root.with_file_name("go"));
    let test = format!(
        "echo run >> {}; until test -e {}; do sleep 0.05; done",
        runs.display(),
        go.display()
    );
    let landing = a.start(&format!("cfork land first -m Cart --lacking --test '{test}'"));
    wait_for(|| runs.exists(), LONG);
    p.git(&["add", "src/price.py"]);
    p.git(&["commit", "-qm", "Price"]);
    std::fs::write(go, "").unwrap();
    let said = a.finish(landing);
    assert!(said.contains("once more on top of that") && said.contains("Landed first"), "{said}");
    assert!(!said.contains("not committed yet"), "{said}");
    assert_eq!(p.git(&["log", "--format=%s"]), "Cart\nPrice\nbase\n");
    p.sound();
}

/// Whoever is gone lands nothing, so it is for somebody else to do.
#[test]
fn what_it_uses_is_of_somebody_who_has_left() {
    let p = stand();
    let (mut a, mut b) = (p.agent("First"), p.agent("Second"));
    b.write("src/price.py", TOTAL);
    a.write("src/cart.py", CART);
    a.bash_as_agent(&["land", "--after", "second", "-m", "Cart"]);
    b.hook("SessionEnd", serde_json::json!({}));
    let mut said = String::new();
    let mut told = || {
        said += &a.bash("true");
        said.contains("second ended without landing")
    };
    wait_for(&mut told, LONG);
    assert!(said.contains("`cfork land second`, and yours follows"), "{said}");
    let said = a.fails(&["land"]);
    assert!(said.contains("second is gone") && !said.contains("--after"), "{said}");
    a.bash_as_agent(&["land", "second", "-m", "Price"]);
    wait_for(|| head(&p) == "Cart", LONG);
    p.sound();
}

/// The person's own work, and what somebody made whom nobody saw.
#[test]
fn what_it_uses_is_the_persons() {
    let p = stand();
    let mut a = p.agent("First");
    p.put("src/price.py", TOTAL);
    a.write("src/cart.py", CART);
    let said = a.fails(&["land", "-m", "Cart"]);
    assert!(said.contains("src/price.py of hana (`total`)"), "{said}");
    assert!(said.contains("cfork land first --after hana"), "{said}");
    // Theirs stops as well: what is wrong with the commit does not depend on who asks for it.
    a.write("src/tax.py", "def tax():\n    return 1\n");
    p.put("src/page.py", "from tax import tax\n\nprint(tax())\n");
    let said = p.fails(&["land", "human", "-m", "Page"]);
    assert!(said.contains("src/tax.py of first (`tax`)"), "{said}");
}

#[test]
fn a_group_waits_for_somebody_outside_of_it() {
    let p = stand();
    let (mut main, mut b) = (p.agent("First"), p.agent("Second"));
    let mut one = main.subagent("Worker");
    b.write("src/price.py", TOTAL);
    one.write("src/cart.py", CART);
    main.write("src/page.py", "import cart\n");
    one.hook("SubagentStop", serde_json::json!({ "stop_hook_active": false }));
    let said = main.bash("true");
    assert!(said.contains("uses that: src/price.py of second (`total`)"), "{said}");
    let said = main.fails(&["land", "--with-subagents", "-m", "Shop"]);
    let command = said.split('`').find(|c| c.contains("--after")).unwrap();
    assert_eq!(command, "cfork land first --with-subagents --after second --message Shop");
    main.bash(command);
    p.cfork(&["land", "second", "-m", "Price"]);
    wait_for(|| head(&p) == "Shop", LONG);
    wait_for(|| p.git(&["status", "--short"]).is_empty(), LONG);
    p.sound();
}

#[test]
fn one_of_a_group_uses_anothers_work() {
    let p = stand();
    let mut main = p.agent("First");
    let (mut one, mut two) = (main.subagent("Worker"), main.subagent("Worker"));
    one.write("src/price.py", TOTAL);
    two.write("src/cart.py", CART);
    let said = two.fails(&["land", "-m", "Cart"]);
    assert!(said.contains("src/price.py of first/worker (`total`)"), "{said}");
    assert!(said.contains("cfork land first/worker-2 --after first/worker --message"), "{said}");
    assert!(said.contains("that is for first to do"), "{said}");
    assert!(said.contains("cfork land first --with-subagents --message Cart"), "{said}");
    // It ends, and whoever started it is told what to do and why not simply that.
    one.hook("SubagentStop", serde_json::json!({ "stop_hook_active": false }));
    two.hook("SubagentStop", serde_json::json!({ "stop_hook_active": false }));
    let said = main.bash("true");
    assert!(said.contains("`cfork land --with-subagents`"), "{said}");
    let why = "By itself first/worker-2 lands only once this is committed, as it uses that: \
               src/price.py of first/worker (`total`)";
    assert!(said.contains(why), "{said}");
    assert!(!said.contains("By itself first/worker lands"), "{said}");
    main.write("src/shop.py", "from cart import total\n");
    let said = main.fails(&["land", "first/worker-2"]);
    assert!(!said.contains("that is for"), "it is that one who asks: {said}");
    // Nobody else would land that of one who has finished.
    assert!(said.contains("`cfork land first/worker`") && !said.contains("--after"), "{said}");
    main.bash("cfork land --with-subagents -m Shop");
    assert_eq!(head(&p), "Shop");
    assert!(p.git(&["status", "--short"]).is_empty());
    p.sound();
}

/// A subagent that has finished lands nothing itself, but somebody is there who can.
#[test]
fn a_landing_after_a_subagent_that_has_finished() {
    let p = stand();
    let main = p.agent("First");
    let (mut one, mut two) = (main.subagent("Worker"), main.subagent("Worker"));
    one.write("src/price.py", TOTAL);
    two.write("src/cart.py", CART);
    one.hook("SubagentStop", serde_json::json!({ "stop_hook_active": false }));
    two.bash_as_agent(&["land", "-m", "Cart", "--after", "first/worker"]);
    assert!(main.bash("true").contains("first/worker-2 lands as soon as first/worker has landed"));
    std::thread::sleep(Duration::from_millis(1500));
    assert!(!two.bash("true").contains("ended without landing"));
    main.bash("cfork land first/worker -m Price");
    wait_for(|| head(&p) == "Cart", LONG);
    p.sound();
}
