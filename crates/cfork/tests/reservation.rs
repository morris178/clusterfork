//! The next commit belongs to the landing whose test is running, in both builds.
mod harness;

use harness::{Agent, CFORK, Project, wait_for};
use std::process::Stdio;
use std::time::Duration;

const LONG: Duration = Duration::from_secs(30);

fn project() -> Project {
    Project::new(&[("README", "hello\n")])
}

fn write(a: &mut Agent, file: &str) {
    if cfg!(feature = "relay") {
        let said = a.bash(&format!("echo here | cfork write {file}"));
        assert!(said.contains(file), "{said}");
    } else {
        a.write(file, "here\n");
    }
}

fn test(p: &Project, then: &str) -> String {
    format!(
        "echo run >> {0}/../runs; until test -e {0}/../go; do sleep 0.02; done; {then}",
        p.root.display()
    )
}

fn started(p: &Project) {
    wait_for(|| p.exists("../runs"), LONG);
}

fn go(p: &Project) {
    std::fs::write(p.root.with_file_name("go"), "").unwrap();
}

fn history(p: &Project, expected: &str) {
    wait_for(|| p.git(&["log", "--format=%s"]) == expected, LONG);
    p.sound();
}

#[test]
fn the_oldest_ready_landing_goes_next() {
    let p = project();
    let (mut a, mut b, mut c, mut d) =
        (p.agent("First"), p.agent("Second"), p.agent("Third"), p.agent("Fourth"));
    write(&mut a, "one");
    write(&mut b, "two");
    write(&mut c, "three");
    write(&mut d, "four");
    p.git(&["config", "cfork.test", &test(&p, "test -e one && ! test -e two")]);
    let first = a.start("cfork land -m One");
    started(&p);
    // This one asked first, but needs Third. Second is ready before either of them.
    let said = d.bash("cfork land --after third --no-test -m Four");
    assert!(said.contains("as soon as third"), "{said}");
    assert!(p.cfork(&["land", "second", "--dry-run"]).contains("would commit"));
    let said = b.bash("cfork land --no-test -m Two");
    assert!(said.contains("second queued to land"), "{said}");
    let check = if cfg!(feature = "relay") {
        format!("test -e two && ! test -e later && ! test -w {}/README", p.root.display())
    } else {
        "test -e two && ! test -e later".into()
    };
    let said = c.bash_as_agent(&["land", "-m", "Three", "--test", &check]);
    assert!(said.contains("third queued to land"), "{said}");
    let status = p.cfork(&["status"]);
    assert!(status.contains("first is testing") && status.contains("second queued to land"));
    let status: serde_json::Value = serde_json::from_str(&p.cfork(&["status", "--json"])).unwrap();
    assert_eq!(status["testing"], "first");
    assert_eq!(status["queued"], serde_json::json!(["second", "third"]));
    write(&mut b, "later");
    write(&mut d, "gift");
    let log = p.cfork(&["log", "-n", "1"]);
    d.bash_as_agent(&["give", log.split_whitespace().next().unwrap(), "--to", "second"]);
    assert_eq!(p.git(&["log", "--format=%s"]), "base\n");
    go(&p);
    let said = a.finish(first);
    assert!(said.contains("Landed first"), "{said}");
    history(&p, "Four\nThree\nTwo\nOne\nbase\n");
    assert_eq!(p.file("../runs"), "run\n");
    assert_eq!(p.git(&["status", "--short"]), "?? gift\n?? later\n");
    let said = b.bash("true");
    assert!(said.contains("Landed second") && said.contains("later"), "{said}");
}

#[test]
fn a_failed_test_releases_the_turn_and_a_queued_failure_is_reported_once() {
    let p = project();
    let (mut a, mut b, mut c) = (p.agent("First"), p.agent("Second"), p.agent("Third"));
    write(&mut a, "one");
    write(&mut b, "two");
    write(&mut c, "three");
    let first = a.start(&format!("cfork land --test '{}'", test(&p, "false")));
    started(&p);
    let fail = format!("echo tried >> {}/../tried; echo broken; exit 1", p.root.display());
    assert!(b.bash_as_agent(&["land", "--test", &fail]).contains("queued to land"));
    assert!(c.bash("cfork land -m Three").contains("queued to land"));
    go(&p);
    assert!(a.finish(first).contains("failed on the tree"));
    history(&p, "Three\nbase\n");
    assert_eq!(p.file("../tried"), "tried\n");
    let said = b.bash("true");
    assert!(said.contains("second could not land") && said.contains("broken"), "{said}");
}

#[test]
fn queued_all_can_be_cancelled_and_never_takes_later_edits() {
    let p = project();
    let (mut a, mut b) = (p.agent("First"), p.agent("Second"));
    write(&mut a, "one");
    write(&mut b, "two");
    let first = a.start(&format!("cfork land -m One --test '{}'", test(&p, "true")));
    started(&p);
    assert!(p.fails(&["land", "--all"]).contains("middle of a turn"));
    let all = [
        "land",
        "--all",
        "--unfinished",
        "-m",
        "All",
        "--test",
        "test -e one && test -e two && ! test -e later",
    ];
    assert!(p.cfork(&all).contains("--all --cancel"));
    p.cfork(&["land", "--all", "--cancel"]);
    assert!(!p.cfork(&["status"]).contains("queued to land"));
    assert!(p.cfork(&all).contains("queued to land"));
    write(&mut b, "later");
    go(&p);
    assert!(a.finish(first).contains("Landed first"));
    history(&p, "All\nOne\nbase\n");
    assert_eq!(p.git(&["show", "--format=", "--name-only", "HEAD"]), "two\n");
    assert!(p.git(&["log", "-1", "--format=%b"]).contains("Clusterfork-Branch: second"));
}

#[test]
fn a_dead_or_expired_reservation_does_not_hold_up_the_queue() {
    for how in ["kill", "restart", "timeout"] {
        let p = project();
        let (mut a, mut b) = (p.agent("First"), p.agent("Second"));
        write(&mut a, "one");
        write(&mut b, "two");
        if how == "timeout" {
            p.git(&["config", "cfork.landTimeout", "2"]);
        }
        let command = format!("echo $$ > {}/../shell; {}", p.root.display(), test(&p, "true"));
        let mut first = p
            .command(CFORK)
            .args(["land", "first", "--test", &command])
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .spawn()
            .unwrap();
        started(&p);
        assert!(
            b.bash("cfork land -m Two --test 'test -e two && ! test -e one'")
                .contains("queued to land")
        );
        match how {
            "kill" => first.kill().unwrap(),
            "restart" => p.restart(),
            _ => {}
        }
        wait_for(|| first.try_wait().unwrap().is_some(), LONG);
        let done = first.wait_with_output().unwrap();
        let err = String::from_utf8_lossy(&done.stderr);
        assert!(!done.status.success(), "{err}");
        if how == "timeout" {
            assert!(err.contains("timed out"), "{err}");
        }
        if how == "restart" {
            assert!(err.contains("daemon restarted"), "{err}");
        }
        history(&p, "Two\nbase\n");
        let shell = p.file("../shell");
        wait_for(|| !harness::runs(&shell), LONG);
    }
}

#[test]
fn git_interrupts_even_a_background_test() {
    let p = project();
    let (mut a, mut b) = (p.agent("First"), p.agent("Second"));
    write(&mut a, "one");
    write(&mut b, "two");
    let test = format!(
        "echo run >> {}/../runs; if ! test -e manual; then trap \"\" TERM; sleep 60; exit 1; fi",
        p.root.display()
    );
    b.bash_as_agent(&["land", "--after", "first", "--test", &test, "-m", "Two"]);
    p.cfork(&["land", "first", "-m", "One"]);
    started(&p);
    p.put("manual", "manual\n");
    p.git(&["add", "manual"]);
    p.git(&["commit", "-qm", "Manual"]);
    history(&p, "Two\nManual\nOne\nbase\n");
    assert_eq!(p.file("../runs"), "run\nrun\n");
}

#[test]
fn cancelling_a_running_worker_frees_the_test_copy() {
    let p = project();
    let (mut a, mut b, mut c) = (p.agent("First"), p.agent("Second"), p.agent("Third"));
    write(&mut a, "one");
    write(&mut b, "two");
    write(&mut c, "three");
    b.bash_as_agent(&["land", "--after", "first", "--test", &test(&p, "true")]);
    p.cfork(&["land", "first", "-m", "One"]);
    started(&p);
    assert!(
        c.bash("cfork land -m Three --test 'test -e three && ! test -e two'")
            .contains("queued to land")
    );
    b.bash("cfork land --cancel");
    history(&p, "Three\nOne\nbase\n");
    assert_eq!(p.git(&["status", "--short"]), "?? two\n");
}

#[test]
fn an_edit_that_arrives_during_the_test_waits_its_turn() {
    let p = project();
    let (mut a, mut b, c) = (p.agent("First"), p.agent("Second"), p.agent("Third"));
    write(&mut a, "one");
    write(&mut b, "two");
    let log = p.cfork(&["log", "-n", "1"]);
    let edit = log.split_whitespace().next().unwrap();
    c.bash_as_agent(&[
        "land",
        "--with",
        edit,
        "--ask",
        "-m",
        "Fix",
        "--test",
        "test -e one && test -e two",
    ]);
    let first = a.start(&format!("cfork land -m One --test '{}'", test(&p, "true")));
    started(&p);
    b.bash_as_agent(&["give", edit, "--to", "third"]);
    go(&p);
    assert!(a.finish(first).contains("Landed first"));
    history(&p, "Fix\nOne\nbase\n");
    assert_eq!(p.file("../runs"), "run\n");
}

#[test]
fn a_hung_background_test_releases_the_next_chain() {
    let p = project();
    let (mut a, mut b, mut c, mut d) =
        (p.agent("First"), p.agent("Second"), p.agent("Third"), p.agent("Fourth"));
    write(&mut a, "one");
    write(&mut b, "two");
    write(&mut c, "three");
    write(&mut d, "four");
    p.git(&["config", "cfork.landTimeout", "2"]);
    b.bash_as_agent(&["land", "--after", "first", "--test", &test(&p, "true")]);
    p.cfork(&["land", "first", "-m", "One"]);
    started(&p);
    d.bash("cfork land --after third -m Four");
    write(&mut a, "next");
    a.bash("cfork land --after fourth -m Next");
    assert!(c.bash("cfork land -m Three").contains("queued to land"));
    history(&p, "Next\nFour\nThree\nOne\nbase\n");
    assert!(b.bash("true").contains("timed out"));
    assert_eq!(p.file("../runs"), "run\n");
}
