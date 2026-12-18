//! Both builds exercise real processes, Git trees and build-directory locks.
mod harness;
use harness::{Agent, CFORK, Project, wait_for};
use serde_json::Value;
use std::process::{Child, Stdio};
use std::time::Duration;

const LONG: Duration = Duration::from_secs(30);

fn setup(command: &str) -> Project {
    let p = Project::new(&[("README", "base\n")]);
    p.git(&[
        "config",
        "cfork.sharedCheck",
        &command.replace("ROOT", &p.root.display().to_string()),
    ]);
    p
}

fn start(p: &Project, args: &[&str]) -> Child {
    p.command(CFORK).args(args).stdout(Stdio::piped()).stderr(Stdio::piped()).spawn().unwrap()
}

fn finish(child: Child, exit: i32) -> String {
    let out = child.wait_with_output().unwrap();
    let text = String::from_utf8_lossy(&[out.stdout, out.stderr].concat()).into_owned();
    assert_eq!(out.status.code(), Some(exit), "{text}");
    text
}

fn state(p: &Project) -> Value {
    serde_json::from_str(&p.cfork(&["status", "--json"])).unwrap()
}

fn checks(p: &Project) -> Vec<Value> {
    let data: Value = serde_json::from_str(&p.cfork(&["report", "--json"])).unwrap();
    data["checks"].as_array().unwrap().clone()
}

fn queued(p: &Project, n: usize) {
    wait_for(|| state(p)["checks"].as_array().unwrap().len() == n, LONG);
}

fn release(p: &Project) {
    p.put("../go", "");
}

fn add(a: &mut Agent, path: &str) {
    if cfg!(feature = "relay") {
        assert!(a.bash(&format!("echo here | cfork write {path}")).contains(path));
    } else {
        a.write(path, "here\n");
    }
}

fn held_validation() -> Project {
    setup("echo run >> ROOT/../runs; until test -f ROOT/../go; do sleep .02; done; echo checked")
}

fn two_rounds() -> Project {
    setup(
        "echo run >> ROOT/../runs; n=$(wc -l < ROOT/../runs); echo output-$n; touch ROOT/../started$n; if test $n -le 2; then until test -f ROOT/../go$n; do sleep .02; done; fi",
    )
}

fn change_readme(agent: &mut Agent, from: &str, to: &str) {
    if cfg!(feature = "relay") {
        agent.bash(&format!("cfork edit README --old {from} --new {to}"));
    } else {
        agent.read("README");
        agent.edit("README", from, to);
    }
}

#[test]
fn independent_lines_cover_the_worker_and_joiner_but_overwrites_do_not() {
    for overwrite in [false, true] {
        let p = Project::new(&[("README", "first\nsecond\nmiddle\nthird\n")]);
        p.git(&[
            "config",
            "cfork.sharedCheck",
            &format!(
                "echo run >> {0}/../runs; until test -f {0}/../go; do sleep .02; done",
                p.root.display()
            ),
        ]);
        let (mut a, mut b, mut c) = (p.agent("First"), p.agent("Second"), p.agent("Third"));
        change_readme(&mut a, "first", "ONE");
        change_readme(&mut b, "second", "TWO");
        let first = a.start("cfork check --shared");
        wait_for(|| p.exists("../runs"), LONG);
        change_readme(&mut c, if overwrite { "ONE" } else { "third" }, "THREE");
        let second = b.start("cfork check --shared");
        queued(&p, 2);
        release(&p);
        let said = a.finish(first);
        let joined = b.finish(second);
        assert!(joined.contains("independent lines") && joined.contains("joined"), "{joined}");
        assert_eq!(said.contains("independent lines"), !overwrite, "{said}");
        assert_eq!(p.file("../runs").lines().count(), if overwrite { 2 } else { 1 });
        let rows = checks(&p);
        assert!(
            rows.iter()
                .any(|r| r["by"] == "second" && r["independent"] == serde_json::json!(["README"]))
        );
    }
}

/// Leave each run independently blocked so we can exercise both completion
/// orders, even when the newer primary finishes before the old follow-up.
fn rolling() -> Project {
    let p = setup(
        "echo run >> ROOT/../runs; n=$(wc -l < ROOT/../runs); echo output-$n; touch ROOT/../started$n; if test $n -le 3; then until test -f ROOT/../go$n; do sleep .02; done; fi",
    );
    p.git(&["config", "cfork.sharedOverlap", "true"]);
    p
}

#[test]
fn a_new_batch_uses_the_released_slot_without_stealing_the_previous_follow_up() {
    for old_first in [true, false] {
        let p = rolling();
        let (mut a, mut b, mut c, mut d) =
            (p.agent("First"), p.agent("Second"), p.agent("Third"), p.agent("Fourth"));
        add(&mut a, "one");
        let primary = a.start("cfork check --shared");
        wait_for(|| p.exists("../started1"), LONG);
        add(&mut b, "two");
        let follow = b.start("cfork check --shared");
        wait_for(|| p.exists("../started2"), LONG);
        p.put("../go1", "");
        assert!(a.finish(primary).contains("output-1"));

        // An unchanged caller still joins the older worker. The new
        // changes arrived too late for either of the first two trees.
        let covered = a.start("cfork check --shared");
        queued(&p, 2);
        add(&mut c, "three");
        add(&mut d, "four");
        let next = c.start("cfork check --shared");
        wait_for(|| p.exists("../started3"), LONG);
        let join = d.start("cfork check --shared");
        queued(&p, 4);
        assert!(p.cfork(&["status"]).contains("fourth joining shared by third"));
        if old_first {
            p.put("../go2", "");
            queued(&p, 2);
            p.put("../go3", "");
        } else {
            p.put("../go3", "");
            queued(&p, 2);
            p.put("../go2", "");
        }
        for output in [a.finish(covered), b.finish(follow)] {
            assert!(output.contains("output-2") && !output.contains("output-3"), "{output}");
        }
        for output in [c.finish(next), d.finish(join)] {
            assert!(output.contains("output-3") && !output.contains("output-2"), "{output}");
        }
        let rows = checks(&p);
        assert!(rows.iter().any(|r| r["by"] == "third"
            && r["round"] == 2
            && r["overlap"] == true
            && r["follow_up"] == false
            && r["result"] == "ran"));
        assert!(
            rows.iter().any(|r| r["by"] == "fourth" && r["round"] == 2 && r["result"] == "joined")
        );
        let cached = c.bash("cfork check --shared");
        assert!(cached.contains("reused") && cached.contains("output-3"), "{cached}");
        assert_eq!(p.file("../runs").lines().count(), 3);
    }
}

#[test]
fn new_work_queued_behind_a_busy_slot_does_not_inherit_an_exhausted_retry() {
    let p = rolling();
    let (mut a, mut b, mut c, mut d) =
        (p.agent("First"), p.agent("Second"), p.agent("Third"), p.agent("Fourth"));
    add(&mut a, "one");
    let primary = a.start("cfork check --shared");
    wait_for(|| p.exists("../started1"), LONG);
    add(&mut b, "two");
    let follow = b.start("cfork check --shared");
    wait_for(|| p.exists("../started2"), LONG);
    p.put("../go1", "");
    assert!(a.finish(primary).contains("output-1"));

    let hold = format!(
        "touch {0}/../busy; until test -f {0}/../done; do sleep .02; done",
        p.root.display()
    );
    let quick = start(&p, &["check", "--quick", "--", &hold]);
    wait_for(|| p.exists("../busy"), LONG);
    add(&mut c, "three");
    add(&mut d, "four");
    let first = c.start("cfork check --shared");
    let second = d.start("cfork check --shared");
    wait_for(
        || {
            state(&p)["checks"]
                .as_array()
                .unwrap()
                .iter()
                .filter(|j| j["round"] == 2 && j["started"].is_null())
                .count()
                == 2
        },
        LONG,
    );
    assert!(!p.exists("../started3"));
    p.put("../go2", "");
    assert!(b.finish(follow).contains("output-2"));
    wait_for(|| p.exists("../started3"), LONG);
    p.put("../go3", "");
    p.put("../done", "");
    finish(quick, 0);
    for said in [c.finish(first), d.finish(second)] {
        assert!(said.contains("output-3") && !said.contains("No current result"), "{said}");
    }
    assert_eq!(p.file("../runs").lines().count(), 3);
}

#[test]
fn an_existing_request_cannot_extend_its_retry_into_the_next_batch() {
    let p = rolling();
    let (mut a, mut b, mut c) = (p.agent("First"), p.agent("Second"), p.agent("Third"));
    add(&mut a, "one");
    let primary = a.start("cfork check --shared");
    wait_for(|| p.exists("../started1"), LONG);
    add(&mut a, "late");
    add(&mut b, "two");
    let follow = b.start("cfork check --shared");
    wait_for(|| p.exists("../started2"), LONG);
    p.put("../go1", "");
    wait_for(
        || state(&p)["checks"].as_array().unwrap().iter().filter(|j| j["round"] == 1).count() == 2,
        LONG,
    );
    add(&mut a, "later");
    add(&mut c, "three");
    let next = c.start("cfork check --shared");
    wait_for(|| p.exists("../started3"), LONG);
    p.put("../go3", "");
    assert!(c.finish(next).contains("output-3"));
    p.put("../go2", "");
    assert!(b.finish(follow).contains("output-2"));
    let said = a.finish(primary);
    assert!(said.contains("No current result") && !said.contains("output-3"), "{said}");
    assert_eq!(p.file("../runs").lines().count(), 3);
}

#[test]
fn passing_work_lands_while_a_new_batch_tests_newer_edits() {
    let p = rolling();
    let (mut a, mut b, mut c) = (p.agent("First"), p.agent("Second"), p.agent("Third"));
    add(&mut a, "one");
    let primary = a.start("cfork check --shared");
    wait_for(|| p.exists("../started1"), LONG);
    add(&mut b, "two");
    let follow = b.start("cfork check --shared");
    wait_for(|| p.exists("../started2"), LONG);
    p.put("../go1", "");
    assert!(a.finish(primary).contains("output-1"));
    add(&mut c, "three");
    let next = c.start("cfork check --shared");
    wait_for(|| p.exists("../started3"), LONG);
    p.put("../go2", "");
    assert!(b.finish(follow).contains("output-2"));
    b.bash("cfork land -m Second");
    assert_eq!(p.git(&["log", "-1", "--format=%s"]), "Second\n");
    p.put("../go3", "");
    assert!(c.finish(next).contains("output-3"));
    c.bash("cfork land -m Third");
    assert_eq!(p.git(&["log", "--format=%s"]), "Third\nSecond\nbase\n");
    assert_eq!(p.file("../runs").lines().count(), 3);
    assert!(checks(&p).iter().any(|r| r["by"] == "third"
        && r["historical"] == true
        && r["changed"] == serde_json::json!(["head"])));
}

#[test]
fn a_rewrite_of_the_callers_lines_is_reported_even_when_head_also_moved() {
    let p = two_rounds();
    let (mut a, mut b, mut c) = (p.agent("First"), p.agent("Second"), p.agent("Third"));
    change_readme(&mut a, "base", "fees");
    add(&mut b, "two");
    let first = a.start("cfork check --shared");
    wait_for(|| p.exists("../started1"), LONG);
    change_readme(&mut c, "fees", "fees-and-games");
    b.bash("cfork land -m Second");
    p.put("../go1", "");
    wait_for(|| p.exists("../started2"), LONG);
    p.put("../go2", "");
    let said = a.finish(first);
    assert!(said.contains("output-2") && said.contains("coverage: README"), "{said}");
    let rows = checks(&p);
    assert_eq!(rows[0]["result"], "superseded");
    assert_eq!(rows[0]["changed"], serde_json::json!(["tree", "head"]));
    assert_eq!(rows[0]["uncovered"], serde_json::json!(["README"]));
    assert_eq!(rows[1]["result"], "ran");
}

#[test]
fn the_early_follow_up_covers_new_work_even_if_it_finishes_first() {
    for ahead_first in [true, false] {
        let p = two_rounds();
        p.git(&["config", "cfork.sharedOverlap", "true"]);
        let (mut a, mut b, mut c, mut d) =
            (p.agent("First"), p.agent("Second"), p.agent("Third"), p.agent("Fourth"));
        add(&mut a, "one");
        add(&mut c, "covered");
        let first = a.start("cfork check --shared");
        wait_for(|| p.exists("../started1"), LONG);
        add(&mut a, "late");
        add(&mut b, "two");
        add(&mut d, "four");
        let same = c.start("cfork check --shared");
        queued(&p, 2);
        let second = b.start("cfork check --shared");
        wait_for(|| p.exists("../started2"), LONG);
        let fourth = d.start("cfork check --shared");
        wait_for(
            || {
                state(&p)["checks"]
                    .as_array()
                    .unwrap()
                    .iter()
                    .filter(|j| j["overlap"] == true)
                    .count()
                    == 2
            },
            LONG,
        );
        let status = state(&p);
        assert_eq!(
            status["checks"].as_array().unwrap().iter().filter(|j| !j["started"].is_null()).count(),
            2
        );
        p.cfork(&["clean"]);
        if ahead_first {
            p.put("../go2", "");
            queued(&p, 2);
            p.put("../go1", "");
        } else {
            p.put("../go1", "");
            wait_for(|| checks(&p).iter().any(|r| r["by"] == "third"), LONG);
            p.put("../go2", "");
        }
        let said = c.finish(same);
        assert!(said.contains("output-1") && !said.contains("output-2"), "{said}");
        for said in [a.finish(first), b.finish(second), d.finish(fourth)] {
            assert!(said.contains("output-2") && !said.contains("output-1"), "{said}");
        }
        let rows = checks(&p);
        assert_eq!(rows.iter().filter(|r| r["overlap"] == true && r["result"] == "ran").count(), 1);
        assert_eq!(
            rows.iter().filter(|r| r["overlap"] == true && r["result"] == "joined").count(),
            2
        );
        let cached = b.bash("cfork check --shared");
        assert!(cached.contains("reused") && cached.contains("output-2"), "{cached}");
        assert_eq!(p.file("../runs"), "run\nrun\n");
    }
}

#[test]
fn losing_the_primary_after_the_early_result_keeps_that_result_for_its_readers() {
    let p = two_rounds();
    p.git(&["config", "cfork.sharedOverlap", "true"]);
    let (mut a, mut b) = (p.agent("First"), p.agent("Second"));
    add(&mut a, "one");
    let mut primary = start(&p, &["check", "--shared"]);
    wait_for(|| p.exists("../started1"), LONG);
    let joined = a.start("cfork check --shared");
    queued(&p, 2);
    add(&mut b, "two");
    let early = b.start("cfork check --shared");
    wait_for(|| p.exists("../started2"), LONG);
    p.put("../go2", "");
    assert!(b.finish(early).contains("output-2"));
    primary.kill().unwrap();
    primary.wait().unwrap();
    p.put("../go1", "");
    let said = a.finish(joined);
    assert!(said.contains("output-2") && said.contains("joined"), "{said}");
    assert_eq!(p.file("../runs"), "run\nrun\n");
    queued(&p, 0);
}

#[test]
fn an_early_follow_up_must_wait_for_capacity() {
    let p = two_rounds();
    p.git(&["config", "cfork.sharedOverlap", "true"]);
    let (mut a, mut b) = (p.agent("First"), p.agent("Second"));
    add(&mut a, "one");
    let first = a.start("cfork check --shared");
    wait_for(|| p.exists("../started1"), LONG);
    let hold = format!(
        "touch {0}/../busy; until test -f {0}/../done; do sleep .02; done",
        p.root.display()
    );
    let quick = start(&p, &["check", "--quick", "--", &hold]);
    wait_for(|| p.exists("../busy"), LONG);
    add(&mut b, "two");
    let second = b.start("cfork check --shared");
    queued(&p, 3);
    assert!(!p.exists("../started2"));
    p.put("../done", "");
    finish(quick, 0);
    wait_for(|| p.exists("../started2"), LONG);
    p.put("../go1", "");
    p.put("../go2", "");
    assert!(a.finish(first).contains("output-1"));
    assert!(b.finish(second).contains("output-2"));
    assert_eq!(p.file("../runs"), "run\nrun\n");
}

#[test]
fn a_failed_shared_check_cannot_silently_land_through_tail() {
    let p = setup(
        "echo run >> ROOT/../runs; until test -f ROOT/../go; do sleep .02; done; test ! -f broken",
    );
    let (mut a, mut b) = (p.agent("First"), p.agent("Second"));
    add(&mut a, "broken");
    let first = a.start("cfork check --shared 2>&1 | tail -5");
    wait_for(|| p.exists("../runs"), LONG);
    add(&mut b, "other");
    release(&p);
    let said = a.finish(first);
    assert!(said.contains("FAILED") && said.contains("merged has moved"), "{said}");
    p.restart();
    a.bash("cfork check --mine --quick -- true");
    let refusal = p.fails(&["land", "first", "-m", "Broken"]);
    assert!(refusal.contains("not landed"), "{refusal}");
    assert_eq!(p.git(&["log", "-1", "--format=%s"]), "base\n");
    assert_eq!(p.file("../runs"), "run\nrun\n");
    p.cfork(&["land", "second", "-m", "Other"]);
    assert_eq!(p.file("../runs"), "run\nrun\n");
}

#[test]
fn a_failure_in_other_work_can_land_only_after_the_commit_passes() {
    let p = setup("echo run >> ROOT/../runs; test -f own && test ! -f unfinished");
    let (mut a, mut b) = (p.agent("First"), p.agent("Second"));
    add(&mut a, "own");
    add(&mut b, "unfinished");
    assert!(a.bash("cfork check --shared").contains("FAILED"));
    a.bash("cfork land -m Verified");
    assert_eq!(p.git(&["log", "-1", "--format=%s"]), "Verified\n");
    assert_eq!(p.git(&["ls-tree", "--name-only", "HEAD"]), "README\nown\n");
    assert_eq!(p.file("../runs"), "run\nrun\n");
}

#[test]
fn a_new_shared_pass_clears_the_failed_landing_guard() {
    let p = setup("echo run >> ROOT/../runs; test -f fixed");
    let mut a = p.agent("First");
    add(&mut a, "one");
    assert!(a.bash("cfork check --shared").contains("FAILED"));
    add(&mut a, "fixed");
    a.bash("cfork check --shared");
    p.restart();
    p.cfork(&["land", "first", "-m", "Fixed"]);
    assert_eq!(p.file("../runs"), "run\nrun\n");
    assert_eq!(p.git(&["log", "-1", "--format=%s"]), "Fixed\n");
}

#[test]
fn a_queued_landing_retests_failed_work_after_its_predecessor() {
    let p = setup("echo run >> ROOT/../runs; test -f one && test -f two");
    let (mut a, mut b) = (p.agent("First"), p.agent("Second"));
    add(&mut b, "two");
    assert!(b.bash("cfork check --shared").contains("FAILED"));
    add(&mut a, "one");
    let said = b.bash("cfork land --after first -m Two");
    assert!(said.contains("as soon as"), "{said}");
    a.bash("cfork land -m One");
    wait_for(|| p.git(&["log", "-1", "--format=%s"]) == "Two\n", LONG);
    assert_eq!(p.file("../runs"), "run\nrun\n");
    assert_eq!(p.git(&["log", "--format=%s"]), "Two\nOne\nbase\n");
}

#[test]
fn the_worker_can_need_a_follow_up_while_a_subscriber_finishes_on_the_first_run() {
    let p = two_rounds();
    let (mut a, mut b, mut c, mut d) =
        (p.agent("First"), p.agent("Second"), p.agent("Third"), p.agent("Fourth"));
    add(&mut a, "one");
    add(&mut b, "two");
    let worker = a.start("cfork check --shared");
    wait_for(|| p.exists("../started1"), LONG);
    add(&mut a, "late");
    let covered = b.start("cfork check --shared");
    add(&mut c, "three");
    let third = c.start("cfork check --shared");
    add(&mut d, "four");
    let fourth = d.start("cfork check --shared");
    queued(&p, 4);
    assert!(p.cfork(&["status"]).contains("second joining shared by first"));
    p.put("../go1", "");
    wait_for(|| p.exists("../started2"), LONG);
    // Keep the second command blocked. Its worker cannot hold up an answer
    // to the caller whose files were already present in the first tree.
    queued(&p, 3);
    let answered = checks(&p);
    p.put("../go2", "");
    let said = b.finish(covered);
    assert!(
        said.contains("joined") && said.contains("output-1") && said.contains("merged has moved"),
        "{said}"
    );
    assert!(
        answered
            .iter()
            .any(|r| r["by"] == "second" && r["result"] == "joined" && r["historical"] == true)
    );
    for said in [a.finish(worker), c.finish(third), d.finish(fourth)] {
        assert!(said.contains("output-2") && !said.contains("output-1"), "{said}");
    }
    assert_eq!(p.file("../runs"), "run\nrun\n");
    let rows = checks(&p);
    assert_eq!(rows.iter().filter(|r| r["result"] == "ran").count(), 1);
    assert_eq!(rows.iter().filter(|r| r["result"] == "joined").count(), 3);
    assert_eq!(rows.iter().filter(|r| r["result"] == "superseded").count(), 1);
}

#[test]
fn a_new_caller_during_the_follow_up_cannot_start_a_third_run() {
    let p = two_rounds();
    let (mut a, mut b, mut c) = (p.agent("First"), p.agent("Second"), p.agent("Third"));
    add(&mut a, "one");
    let first = a.start("cfork check --shared");
    wait_for(|| p.exists("../started1"), LONG);
    add(&mut b, "two");
    let second = b.start("cfork check --shared");
    queued(&p, 2);
    p.put("../go1", "");
    wait_for(|| p.exists("../started2"), LONG);
    assert!(a.finish(first).contains("output-1"));
    add(&mut c, "three");
    let third = c.start("cfork check --shared");
    queued(&p, 2);
    p.put("../go2", "");
    assert!(b.finish(second).contains("output-2"));
    let said = c.finish(third);
    assert!(said.contains("No current result"), "{said}");
    assert_eq!(p.file("../runs"), "run\nrun\n");
}

#[test]
fn live_subscribers_get_the_workers_environment_but_the_completed_cache_stays_exact() {
    let p = setup(
        "echo run >> ROOT/../runs; until test -f ROOT/../go; do sleep .02; done; echo $TEST_FLAVOR",
    );
    let request = |flavor: &str| {
        p.command(CFORK)
            .env("TEST_FLAVOR", flavor)
            .args(["check", "--shared"])
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .spawn()
            .unwrap()
    };
    let first = request("first-env");
    wait_for(|| p.exists("../runs"), LONG);
    let second = request("second-env");
    queued(&p, 2);
    release(&p);
    finish(first, 0);
    let said = finish(second, 0);
    assert!(
        said.contains("joined")
            && said.contains("first-env")
            && said.contains("worker's environment"),
        "{said}"
    );
    let rows = checks(&p);
    assert_eq!(rows[1]["worker_environment"], true);
    assert_eq!(rows[1]["result"], "joined");
    assert_eq!(p.file("../runs"), "run\n");
    assert!(finish(request("second-env"), 0).contains("second-env"));
    assert_eq!(checks(&p)[2]["cache_miss"], serde_json::json!(["environment"]));
    assert_eq!(p.file("../runs"), "run\nrun\n");
}

#[test]
fn current_requires_the_callers_environment_even_for_a_live_run() {
    let p = setup(
        "echo run >> ROOT/../runs; until test -f ROOT/../go; do sleep .02; done; echo $TEST_FLAVOR",
    );
    let worker = start(&p, &["check", "--shared"]);
    wait_for(|| p.exists("../runs"), LONG);
    let exact = p
        .command(CFORK)
        .env("TEST_FLAVOR", "exact-env")
        .args(["check", "--shared", "--current"])
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .unwrap();
    queued(&p, 2);
    release(&p);
    finish(worker, 0);
    assert!(finish(exact, 0).contains("exact-env"));
    assert_eq!(p.file("../runs"), "run\nrun\n");
    let rows = checks(&p);
    assert_eq!(rows[1]["result"], "ran");
    assert_eq!(rows[1]["follow_up"], true);
}

#[test]
fn a_failed_live_run_counts_as_failure_for_unchanged_files_even_if_others_edit() {
    let p = setup(
        "echo run >> ROOT/../runs; until test -f ROOT/../go; do sleep .02; done; echo 'one.ts(1,1): error TS1234: broken'; exit 7",
    );
    let (mut a, mut b, mut c) = (p.agent("First"), p.agent("Second"), p.agent("Third"));
    add(&mut a, "one.ts");
    add(&mut b, "two");
    let first = a.start("cfork check --shared");
    wait_for(|| p.exists("../runs"), LONG);
    add(&mut c, "three");
    let second = b.start("cfork check --shared");
    queued(&p, 2);
    release(&p);
    for said in [a.finish(first), b.finish(second)] {
        assert!(
            said.contains("failed") && said.contains("merged has moved") && said.contains("TS1234"),
            "{said}"
        );
    }
    let rows = checks(&p);
    assert_eq!(rows.len(), 2);
    assert_eq!(rows[1]["result"], "joined");
    assert!(rows.iter().all(|r| r["historical"] == true && r["exit"] == 7));
    assert_eq!(p.file("../runs"), "run\n");
}

#[test]
fn current_requires_the_latest_tree_even_when_the_worker_is_already_covered() {
    let p = held_validation();
    let (mut a, mut b, mut c) = (p.agent("First"), p.agent("Second"), p.agent("Third"));
    add(&mut a, "one");
    add(&mut b, "two");
    let first = a.start("cfork check --shared");
    wait_for(|| p.exists("../runs"), LONG);
    let second = b.start("cfork check --shared --current");
    queued(&p, 2);
    add(&mut c, "unrelated");
    release(&p);
    assert!(a.finish(first).contains("merged has moved"));
    let said = b.finish(second);
    assert!(said.contains("checked") && !said.contains("merged has moved"), "{said}");
    assert_eq!(p.file("../runs"), "run\nrun\n");
    let rows = checks(&p);
    assert_eq!(rows[0]["historical"], true);
    assert_eq!(rows[1]["historical"], false);
}

#[test]
fn the_current_contents_of_the_callers_files_decide_coverage() {
    for restored in [true, false] {
        let p = held_validation();
        let (mut a, mut b) = (p.agent("First"), p.agent("Second"));
        add(&mut a, "one");
        let first = a.start("cfork check --shared");
        wait_for(|| p.exists("../runs"), LONG);
        let mut change = |from: &str, to: &str| {
            if cfg!(feature = "relay") {
                a.bash(&format!("cfork edit one --old {from} --new {to}"));
            } else {
                a.read("one");
                a.edit("one", from, to);
            }
        };
        change("here", "there");
        if restored {
            change("there", "here");
        }
        add(&mut b, "unrelated");
        release(&p);
        let said = a.finish(first);
        assert_eq!(p.file("one"), if restored { "here\n" } else { "there\n" });
        assert_eq!(said.contains("merged has moved"), restored, "{said}");
        assert_eq!(p.file("../runs").lines().count(), if restored { 1 } else { 2 });
        assert_eq!(checks(&p).last().unwrap()["follow_up"], !restored);
    }
}

#[test]
fn a_new_file_at_the_source_of_a_move_invalidates_the_result() {
    let p = held_validation();
    let (a, mut b) = (p.agent("First"), p.agent("Second"));
    if cfg!(feature = "relay") {
        a.bash("cfork mv README destination");
    } else {
        a.bash("mv README destination");
    }
    assert!(p.exists("destination") && !p.exists("README"));
    let first = a.start("cfork check --shared");
    wait_for(|| p.exists("../runs"), LONG);
    add(&mut b, "README");
    release(&p);
    let said = a.finish(first);
    assert!(said.contains("discarding"), "{said}");
    assert_eq!(p.file("../runs"), "run\nrun\n");
    assert_eq!(checks(&p)[1]["follow_up"], true);
}

#[test]
fn a_killed_worker_is_replaced_once_for_all_surviving_subscribers() {
    let p = held_validation();
    let mut worker = start(&p, &["check", "--shared"]);
    wait_for(|| p.exists("../runs"), LONG);
    let second = start(&p, &["check", "--shared"]);
    let third = start(&p, &["check", "--shared"]);
    queued(&p, 3);
    p.restart();
    queued(&p, 3);
    worker.kill().unwrap();
    worker.wait().unwrap();
    wait_for(|| p.file("../runs").lines().count() >= 2, LONG);
    release(&p);
    for said in [finish(second, 0), finish(third, 0)] {
        assert!(said.contains("checked"), "{said}");
    }
    assert_eq!(p.file("../runs"), "run\nrun\n");
    let rows = checks(&p);
    assert_eq!(rows.len(), 2);
    assert_eq!(rows[0]["result"], "ran");
    assert_eq!(rows[1]["result"], "joined");
}

#[test]
fn unchanged_callers_share_a_snapshot_but_never_certify_the_new_tree() {
    let p = held_validation();
    let (mut a, mut b, mut c) = (p.agent("First"), p.agent("Second"), p.agent("Third"));
    add(&mut a, "one");
    add(&mut b, "two");
    let first = a.start("cfork check --shared --snapshot");
    wait_for(|| p.exists("../runs"), LONG);
    add(&mut c, "unrelated");
    let second = b.start("cfork check --shared --snapshot");
    queued(&p, 2);
    release(&p);
    for said in [a.finish(first), b.finish(second)] {
        assert!(said.contains("checked") && said.contains("merged has moved"), "{said}");
    }
    assert_eq!(p.file("../runs"), "run\n");
    let rows = checks(&p);
    assert_eq!(rows.len(), 2);
    assert_eq!(rows[1]["result"], "joined");
    for row in &rows {
        assert_eq!(row["tree"], rows[0]["tree"]);
        assert_eq!(row["historical"], true);
        assert_eq!(row["changed"], serde_json::json!(["tree"]));
    }
    assert!(p.cfork(&["status"]).contains("merged has moved"));
    // A strict request for the new tree must actually run.
    a.bash("cfork check --shared");
    assert_eq!(p.file("../runs"), "run\nrun\n");
    let current = &checks(&p)[2];
    assert_ne!(rows[0]["tree"], current["tree"]);
    assert_eq!(current["historical"], false);
    assert_eq!(current["cache_miss"], serde_json::json!(["tree"]));
}

#[test]
fn a_background_snapshot_reports_its_scope_only_to_the_requester() {
    let p = held_validation();
    let (mut a, mut b) = (p.agent("First"), p.agent("Second"));
    add(&mut a, "one");
    let said = a.bash("cfork check --shared --background --snapshot");
    assert!(said.contains("Shared validation requested"), "{said}");
    wait_for(|| p.exists("../runs"), LONG);
    add(&mut b, "two");
    release(&p);
    wait_for(|| !state(&p)["last_validation"].is_null(), LONG);
    assert_eq!(checks(&p)[0]["historical"], true);
    assert!(a.bash("true").contains("merged has moved"));
    assert!(!b.bash("true").contains("merged has moved"));
    assert_eq!(p.file("../runs"), "run\n");
    // A caller arriving after the result must test the new tree.
    a.bash("cfork check --shared --snapshot");
    assert_eq!(p.file("../runs"), "run\nrun\n");
}

#[test]
fn committing_another_branch_can_change_head_without_changing_the_tested_tree() {
    let p = held_validation();
    let (mut a, mut b) = (p.agent("First"), p.agent("Second"));
    add(&mut a, "one");
    add(&mut b, "two");
    let first = a.start("cfork check --shared --snapshot");
    wait_for(|| p.exists("../runs"), LONG);
    p.cfork(&["land", "second", "-m", "Second"]);
    release(&p);
    let said = a.finish(first);
    assert!(said.contains("merged has moved"), "{said}");
    assert_eq!(p.file("../runs"), "run\n");
    assert_eq!(checks(&p)[0]["changed"], serde_json::json!(["head"]));
    a.bash("cfork check --shared");
    let reports = checks(&p);
    assert_eq!(reports[0]["tree"], reports[1]["tree"]);
    assert_ne!(reports[0]["head"], reports[1]["head"]);
    assert_eq!(reports[1]["cache_miss"], serde_json::json!(["head"]));
}

#[test]
fn a_new_edit_or_a_change_to_the_same_file_needs_a_follow_up() {
    for own in [true, false] {
        let p = held_validation();
        let (mut a, mut b) = (p.agent("First"), p.agent("Second"));
        add(&mut a, "one");
        let first = a.start("cfork check --shared --snapshot");
        wait_for(|| p.exists("../runs"), LONG);
        if own {
            add(&mut a, "late");
        } else if cfg!(feature = "relay") {
            b.bash("cfork edit one --old here --new different");
        } else {
            b.read("one");
            b.edit("one", "here", "different");
        }
        release(&p);
        let said = a.finish(first);
        assert!(said.contains("discarding") && !said.contains("merged has moved"), "{said}");
        assert_eq!(p.file("../runs"), "run\nrun\n");
        assert_eq!(checks(&p)[0]["result"], "superseded");
    }
}

#[test]
fn snapshot_requires_a_pass_with_the_same_dependencies() {
    for stale_failure in [true, false] {
        let p = setup(
            "echo run >> ROOT/../runs; until test -f ROOT/../go; do sleep .02; done; test -f ready",
        );
        let (mut a, mut b) = (p.agent("First"), p.agent("Second"));
        add(&mut a, "one");
        if !stale_failure {
            add(&mut b, "ready");
        }
        let first = a.start("cfork check --shared --snapshot");
        wait_for(|| p.exists("../runs"), LONG);
        if stale_failure {
            add(&mut b, "ready");
        } else {
            p.put(".env.local", "new\n");
        }
        release(&p);
        let said = a.finish(first);
        assert!(said.contains("discarding"), "{said}");
        assert_eq!(p.file("../runs"), "run\nrun\n");
        let rows = checks(&p);
        assert_eq!(rows[0]["exit"], i32::from(stale_failure));
        assert_eq!(rows[0]["result"], "superseded");
        let reason = if stale_failure { "tree" } else { "dependencies" };
        assert!(rows[0]["changed"].as_array().unwrap().iter().any(|k| k == reason));
        assert_eq!(rows[1]["exit"], 0);
        assert_eq!(rows[1]["historical"], false);
    }
}

#[test]
fn validation_never_chases_a_third_tree() {
    let p = setup(
        "echo run >> ROOT/../runs; n=$(wc -l < ROOT/../runs); until test -f ROOT/../go$n; do sleep .02; done",
    );
    let first = start(&p, &["check", "--shared"]);
    wait_for(|| p.exists("../runs"), LONG);
    p.put("README", "second\n");
    p.put("../go1", "");
    wait_for(|| p.file("../runs") == "run\nrun\n", LONG);
    p.put("README", "third\n");
    p.put("../go2", "");
    p.put("../go3", "");
    assert!(finish(first, 1).contains("No current result"));
    assert_eq!(p.file("../runs"), "run\nrun\n");
    assert!(checks(&p).iter().all(|r| r["result"] == "superseded"));
}

#[test]
fn one_run_for_concurrent_requests_even_on_failure() {
    for exit in [0, 7] {
        let p = setup(&format!(
            "echo run >> ROOT/../runs; until test -f ROOT/../go; do sleep .02; done; echo validation-output; exit {exit}"
        ));
        let first = start(&p, &["check", "--shared"]);
        wait_for(|| p.exists("../runs"), LONG);
        let second = start(&p, &["check", "--shared"]);
        queued(&p, 2);
        // A waiter on the same view cannot consume the spare slot.
        assert_eq!(p.cfork(&["check", "--quick", "--", "echo", "ready"]), "ready\n");
        release(&p);
        assert!(finish(first, exit).contains("validation-output"));
        let said = finish(second, exit);
        assert!(said.contains("joined") && said.contains("validation-output"), "{said}");
        assert_eq!(p.file("../runs"), "run\n");
        let done = checks(&p);
        assert_eq!(done.len(), 3);
        assert_eq!(done[2]["result"], "joined");
        assert_eq!(done[2]["tree"], done[1]["tree"]);
        assert!(done[2]["queue_ms"].as_u64().unwrap() > 0);
        assert_eq!(done[2]["exit"], exit);
        if exit != 0 {
            finish(start(&p, &["check", "--shared"]), exit);
            assert_eq!(p.file("../runs"), "run\nrun\n");
        }
    }
}

#[test]
fn sharing_is_explicit_and_never_approves_a_different_input() {
    let p = setup("echo run >> ROOT/../runs; cat README");
    assert_eq!(p.cfork(&["check", "--shared"]), "base\n");
    assert_eq!(p.cfork(&["check", "--shared"]), "base\n");
    assert_eq!(checks(&p)[1]["result"], "reused");
    p.cfork(&["check", "--shared", "--fresh"]);
    assert_eq!(p.file("../runs"), "run\nrun\n");
    let changed = p
        .command(CFORK)
        .env("TEST_FLAVOR", "another")
        .args(["check", "--shared"])
        .output()
        .unwrap();
    assert!(changed.status.success());
    assert_eq!(p.file("../runs").lines().count(), 3);
    assert_eq!(checks(&p)[2]["cache_miss"], serde_json::json!(["fresh"]));
    assert_eq!(checks(&p)[3]["cache_miss"], serde_json::json!(["environment"]));
    p.put("README", "edited\n");
    assert_eq!(p.cfork(&["check", "--shared"]), "edited\n");
    p.put("README", "another\n");
    assert_eq!(p.cfork(&["check", "--shared"]), "another\n");
    p.git(&["config", "cfork.sharedCheck", "echo new-validator"]);
    assert_eq!(p.cfork(&["check", "--shared"]), "new-validator\n");
    let command = format!("echo run >> {}/../runs", p.root.display());
    for _ in 0..2 {
        p.cfork(&["check", "--", &command]);
    }
    assert_eq!(p.file("../runs").lines().count(), 7);
    assert!(p.fails(&["check", "--shared", "--", "true"]).contains("cannot be used"));
}

#[test]
fn distinct_codex_tool_calls_join_and_reuse_the_same_validation() {
    let p = setup("echo run >> ROOT/../runs; until test -f ROOT/../go; do sleep .02; done");
    let request = |id: &str| {
        p.command(CFORK)
            .env("CODEX_TOOL_CALL_ID", id)
            .args(["check", "--shared"])
            .stderr(Stdio::piped())
            .spawn()
            .unwrap()
    };
    let first = request("first");
    wait_for(|| p.exists("../runs"), LONG);
    let second = request("second");
    queued(&p, 2);
    release(&p);
    finish(first, 0);
    assert!(finish(second, 0).contains("joined"));
    assert!(finish(request("third"), 0).contains("reused"));
    assert_eq!(p.file("../runs"), "run\n");
}

#[test]
fn edits_during_a_run_are_batched_and_stale_failures_discarded() {
    let p = setup(
        "cat README >> ROOT/../runs; until test -f ROOT/../go; do sleep .02; done; cat README; grep -q final README",
    );
    let first = start(&p, &["check", "--shared"]);
    wait_for(|| p.exists("../runs"), LONG);
    p.put("README", "middle\n");
    let second = start(&p, &["check", "--shared"]);
    queued(&p, 2);
    p.put("README", "final\n");
    release(&p);
    let one = finish(first, 0);
    assert!(one.contains("discarding") && one.contains("final"), "{one}");
    assert!(finish(second, 0).contains("final"));
    assert_eq!(p.file("../runs"), "base\nfinal\n");
    let report = checks(&p);
    assert_eq!(report[0]["result"], "superseded");
    assert_ne!(report[0]["tree"], report[1]["tree"]);
    assert_eq!(report[2]["result"], "joined");
}

#[test]
fn a_stale_pass_is_not_a_pass_on_the_next_tree() {
    let p = setup(
        "touch ROOT/../started; until test -f ROOT/../go; do sleep .02; done; grep -q base README || exit 4",
    );
    let first = start(&p, &["check", "--shared"]);
    wait_for(|| p.exists("../started"), LONG);
    p.put("README", "broken\n");
    release(&p);
    assert!(finish(first, 4).contains("discarding"));
    assert_eq!(checks(&p)[0]["result"], "superseded");
}

#[test]
fn affected_is_transitive_view_specific_and_never_builds_shell_text() {
    let p = Project::new(&[
        ("tsconfig.json", r#"{"compilerOptions":{"paths":{"@/*":["src/*"]}}}"#),
        ("src/logic.ts", "export const x=1;\n"),
        ("src/index.ts", "export { x } from './logic';\n"),
        ("src/a test.test.ts", "import {x} from '@/index';\n"),
        ("src/b.test.ts", "import './unrelated';\n"),
        ("src/unrelated.ts", "export {};\n"),
    ]);
    p.put("src/logic.ts", "export const x=2;\n");
    assert_eq!(p.cfork(&["check", "--affected"]), "./src/a test.test.ts\n");
    assert_eq!(p.cfork(&["check", "--affected", "--", "printf", "[%s]"]), "[./src/a test.test.ts]");
    p.put("src/b.test.ts", "import './unrelated'; // changed\n");
    assert_eq!(p.cfork(&["check", "--affected"]), "./src/a test.test.ts\n./src/b.test.ts\n");
    p.put("prisma/schema.prisma", "model Changed {}\n");
    assert_eq!(p.cfork(&["check", "--affected", "--", "echo", "all"]), "all\n");
}

#[test]
fn brief_keeps_the_exit_code_and_does_not_change_what_other_callers_receive() {
    let p = setup(
        "echo run >> ROOT/../runs; until test -f ROOT/../go; do sleep .02; done; echo first-line; yes noisy | head -n 900; echo last-line; exit 7",
    );
    let full = start(&p, &["check", "--shared"]);
    wait_for(|| p.exists("../runs"), LONG);
    let short = start(&p, &["check", "--shared", "--brief"]);
    queued(&p, 2);
    release(&p);
    let said = finish(short, 7);
    assert!(
        said.contains("first-line") && said.contains("last-line") && said.contains("Full log in"),
        "{said}"
    );
    assert!(
        said.contains("joined")
            && said.contains("FAILED (exit 7)")
            && said.matches("noisy").count() < 800,
        "{said}"
    );
    assert_eq!(finish(full, 7).matches("noisy").count(), 900);
    assert_eq!(p.file("../runs"), "run\n");
}

#[test]
fn brief_keeps_branch_coverage_and_never_approves_a_later_edit() {
    let p = two_rounds();
    let (mut a, mut b) = (p.agent("First"), p.agent("Second"));
    add(&mut a, "one");
    let run = a.start("cfork check --shared --brief");
    wait_for(|| p.exists("../started1"), LONG);
    add(&mut b, "two");
    p.put("../go1", "");
    let said = a.finish(run);
    assert!(said.contains("merged has moved") && said.contains("passed"), "{said}");

    add(&mut a, "changed-after-review");
    let updated = a.start("cfork check --shared --brief");
    wait_for(|| p.exists("../started2"), LONG);
    p.put("../go2", "");
    let said = a.finish(updated);
    assert!(said.contains("shared check passed") && said.contains("output-2"), "{said}");
    assert_eq!(p.file("../runs"), "run\nrun\n");
    let rows = checks(&p);
    assert_ne!(rows[0]["tree"], rows[1]["tree"]);
}

#[test]
fn concurrent_check_children_have_private_temporary_directories_and_clean_them_up() {
    use std::os::unix::fs::PermissionsExt;
    use std::path::PathBuf;
    let p = setup(
        r#"echo "$TMPDIR" > ROOT/../shared-dir; touch "$TMPDIR/data"; until test -f ROOT/../go; do sleep .02; done; test -f "$TMPDIR/data""#,
    );
    let root = p.root.parent().unwrap().join("temporary files");
    std::fs::create_dir(&root).unwrap();
    p.git(&["config", "--local", "cfork.checkTmpdir", root.to_str().unwrap()]);
    let run = start(&p, &["check", "--shared"]);
    wait_for(|| p.exists("../shared-dir") && !p.file("../shared-dir").is_empty(), LONG);
    let shared = PathBuf::from(p.file("../shared-dir").trim());
    assert_eq!(shared.parent().unwrap(), root.canonicalize().unwrap());
    assert_eq!(shared.metadata().unwrap().permissions().mode() & 0o777, 0o700);
    let quick = finish(
        start(
            &p,
            &[
                "check",
                "--mine",
                "--quick",
                "--",
                r#"test ! -e "$TMPDIR/data" || exit 8; echo "$TMPDIR"; touch "$TMPDIR/data"; exit 9"#,
            ],
        ),
        9,
    );
    let other = PathBuf::from(quick.lines().next().unwrap());
    assert_eq!(other.parent(), shared.parent());
    assert_ne!(other, shared);
    assert!(!other.exists());
    release(&p);
    finish(run, 0);
    assert!(!shared.exists());
    assert_eq!(std::fs::read_dir(root).unwrap().count(), 0);
}

#[test]
fn the_temp_root_is_part_of_a_shared_result_but_the_random_directory_is_not() {
    let p = setup(r#"echo run >> ROOT/../runs; echo "temp=$TMPDIR""#);
    let first = p.cfork(&["check", "--shared"]);
    assert_eq!(first, "temp=\n");
    let root = p.root.parent().unwrap().join("temporary");
    std::fs::create_dir(&root).unwrap();
    p.git(&["config", "cfork.checkTmpdir", root.to_str().unwrap()]);
    let second = p.cfork(&["check", "--shared"]);
    assert!(second.contains("cfork-") && second != first);
    assert_eq!(p.cfork(&["check", "--shared", "--brief"]), second);
    assert_eq!(p.file("../runs"), "run\nrun\n");
    let rows = checks(&p);
    assert_eq!(rows[1]["cache_miss"], serde_json::json!(["checkTmpdir"]));
    assert_eq!(rows[2]["result"], "reused");
}

#[test]
fn a_misconfigured_or_changed_temp_root_cannot_silently_run_or_pass() {
    let p = held_validation();
    for root in ["relative", p.root.to_str().unwrap()] {
        p.git(&["config", "cfork.checkTmpdir", root]);
        assert!(p.fails(&["check", "--shared"]).contains("cfork.checkTmpdir"));
        assert!(!p.exists("../runs"));
    }
    p.git(&["config", "--unset", "cfork.checkTmpdir"]);
    let run = start(&p, &["check", "--shared"]);
    wait_for(|| p.exists("../runs"), LONG);
    p.git(&["config", "cfork.checkTmpdir", p.root.parent().unwrap().to_str().unwrap()]);
    release(&p);
    assert!(finish(run, 1).contains("cfork.checkTmpdir changed"));
    queued(&p, 0);
}

#[test]
fn snapshot_failures_are_concise_but_still_identify_the_author() {
    let p = setup(
        "echo first-line; yes noisy | head -n 900; echo 'bad.ts(1,1): error TS1234: broken'; exit 2",
    );
    let (mut owner, asker) = (p.agent("First"), p.agent("Second"));
    add(&mut owner, "bad.ts");
    let said = asker.bash("cfork check --shared --snapshot 2>&1");
    assert!(
        said.contains("first-line") && said.contains("Full log in") && said.contains("TS1234"),
        "{said}"
    );
    assert!(said.contains("by first") && said.matches("noisy").count() < 800, "{said}");
    let full = finish(start(&p, &["check", "--shared"]), 2);
    assert_eq!(full.matches("noisy").count(), 900);
}

#[test]
fn no_shortcut_for_uncertain_or_uncovered_changes() {
    for source in ["import './gone';", "import(variable);", "import './other';"] {
        let p = Project::new(&[
            ("test.test.ts", source),
            ("other.ts", "export {};"),
            ("change.ts", "export {};"),
        ]);
        p.put("change.ts", "export const n=1;");
        p.put("new.test.ts", "import './change';");
        if source.contains("other") {
            p.put("uncovered.ts", "export {};");
        }
        let result = finish(start(&p, &["check", "--affected", "--", "echo", "full"]), 0);
        assert!(result.starts_with("full\n") && result.contains("full suite"), "{result}");
    }
}

#[test]
fn the_two_slots_can_be_borrowed_and_a_quick_check_gets_the_next_one() {
    let p = setup("touch ROOT/../full; until test -f ROOT/../go; do sleep .02; done");
    let full = start(&p, &["check", "--shared"]);
    wait_for(|| p.exists("../full"), LONG);
    let hold = format!(
        "touch {0}/../busy; until test -f {0}/../done; do sleep .02; done",
        p.root.display()
    );
    let other = start(&p, &["check", "--", &hold]);
    wait_for(|| p.exists("../busy"), LONG);
    let third = start(&p, &["check", "--", &format!("touch {}/../third", p.root.display())]);
    queued(&p, 3);
    let quick = start(
        &p,
        &[
            "check",
            "--quick",
            "--",
            &format!(
                "touch {0}/../fast; until test -f {0}/../go; do sleep .02; done",
                p.root.display()
            ),
        ],
    );
    queued(&p, 4);
    assert!(!p.exists("../fast"));
    p.put("../done", "");
    finish(other, 0);
    wait_for(|| p.exists("../fast"), LONG);
    assert!(!p.exists("../third"));
    release(&p);
    for child in [quick, full, third] {
        finish(child, 0);
    }
    assert!(p.exists("../third"));
    queued(&p, 0);
}

#[test]
fn a_killed_worker_cannot_hold_a_slot_even_across_a_restart() {
    let p = setup("touch ROOT/../running; until test -f ROOT/../go; do sleep .02; done");
    p.git(&["config", "cfork.checkJobs", "1"]);
    let mut job = start(&p, &["check", "--shared"]);
    wait_for(|| p.exists("../running"), LONG);
    let quick = start(&p, &["check", "--quick", "--", "echo", "hello"]);
    queued(&p, 2);
    p.restart();
    queued(&p, 2);
    job.kill().unwrap();
    job.wait().unwrap();
    assert!(finish(quick, 0).contains("hello"));
    release(&p);
    queued(&p, 0);
}

#[test]
fn landing_shares_capacity_but_always_tests_the_commit_itself() {
    let p = setup("touch ROOT/../running; until test -f ROOT/../go; do sleep .02; done");
    p.git(&["config", "cfork.checkJobs", "1"]);
    let mut a = p.agent("First");
    if cfg!(feature = "relay") {
        a.bash("echo one | cfork write one");
    } else {
        a.write("one", "one\n");
    }
    let job = start(&p, &["check", "--shared"]);
    wait_for(|| p.exists("../running"), LONG);
    let test = format!("test -f one && touch {}/../tested", p.root.display());
    let land = start(&p, &["land", "first", "--test", &test, "-m", "One"]);
    queued(&p, 2);
    assert!(!p.exists("../tested"));
    release(&p);
    finish(job, 0);
    assert!(finish(land, 0).contains("Landed first"));
    assert!(p.exists("../tested"));
    assert_eq!(p.git(&["log", "-1", "--format=%s"]), "One\n");
}

#[test]
fn a_landing_can_time_out_while_waiting_for_a_slot() {
    let p = setup("true");
    p.git(&["config", "cfork.checkJobs", "1"]);
    p.git(&["config", "cfork.landTimeout", "1"]);
    let mut a = p.agent("First");
    if cfg!(feature = "relay") {
        a.bash("echo one | cfork write one");
    } else {
        a.write("one", "one\n");
    }
    let hold = format!(
        "touch {0}/../running; until test -f {0}/../go; do sleep .02; done",
        p.root.display()
    );
    let job = start(&p, &["check", "--", &hold]);
    wait_for(|| p.exists("../running"), LONG);
    let test = format!("touch {}/../tested", p.root.display());
    let mut land = start(&p, &["land", "first", "--test", &test, "-m", "One"]);
    queued(&p, 2);
    wait_for(|| land.try_wait().unwrap().is_some(), LONG);
    let said = finish(land, 1);
    assert!(said.contains("timed out") && !p.exists("../tested"), "{said}");
    queued(&p, 1);
    release(&p);
    finish(job, 0);
    assert!(p.cfork(&["land", "first", "--test", &test, "-m", "One"]).contains("Landed first"));
    assert!(p.exists("../tested"));
}

#[test]
fn background_reports_only_to_requester_and_owner_of_failing_line() {
    let p = setup(
        "touch ROOT/../running; until test -f ROOT/../go; do sleep .02; done; echo 'bad.ts(1,1): error TS1234: broken'; exit 3",
    );
    let (mut owner, asker, other) = (p.agent("First"), p.agent("Second"), p.agent("Other"));
    if cfg!(feature = "relay") {
        owner.bash("echo broken | cfork write bad.ts");
    } else {
        owner.write("bad.ts", "broken\n");
    }
    let said = asker.bash("cfork check --shared --background");
    assert!(said.contains("Shared validation requested"), "{said}");
    wait_for(|| p.exists("../running"), LONG);
    assert!(state(&p)["last_validation"].is_null());
    release(&p);
    wait_for(|| state(&p)["last_validation"]["timing"]["exit"] == 3, LONG);
    let news = asker.bash("true");
    assert!(news.contains("Shared validation failed"), "{news}");
    let note = owner.bash("true");
    assert!(note.contains("Shared validation failed") && note.contains("bad.ts:1"), "{note}");
    assert!(!other.bash("true").contains("Shared validation"));
    assert!(!owner.bash("true").contains("Shared validation"));
}

#[test]
fn configuration_is_local_and_changes_the_instructions_only_when_enabled() {
    let p = Project::bare(&[("README", "base\n")]);
    let tool = if cfg!(feature = "relay") { "cfork-relay" } else { "cfork" };
    let config = p.file(".git/config");
    let said = p.cfork(&["init", "--no-codex"]);
    assert!(said.contains("git config --local cfork.sharedCheck"), "{said}");
    assert_eq!(p.file(".git/config"), config);
    let plain = p.file("CLAUDE.md");
    assert!(plain.contains("checks on merged"));
    assert!(plain.contains(&format!("{tool} check merged -- <command>")));
    assert!(plain.contains(&format!("{tool} land <branch>")));
    assert!(plain.contains("cfork.test") && !plain.contains("--shared"));
    assert!(p.fails(&["check", "--shared"]).contains("cfork.sharedCheck"));

    p.git(&["config", "cfork.sharedCheck", "true"]);
    let config = p.file(".git/config");
    let said = p.cfork(&["init", "--codex"]);
    assert!(said.contains("git config --local cfork.sharedOverlap true"), "{said}");
    assert!(said.contains("git config --local cfork.mergeTrain true"), "{said}");
    assert_eq!(p.file(".git/config"), config);
    for file in ["CLAUDE.md", "AGENTS.md"] {
        let text = p.file(file);
        assert_eq!(text.matches("clusterfork:start").count(), 1);
        assert!(text.contains(&format!("{tool} check --mine --quick -- <command>")));
        assert!(text.contains("check --mine --affected"));
        assert!(text.contains("Run any tests you add or change"));
        assert!(text.contains("Lint new or substantially rewritten test files"));
        assert!(text.contains(&format!("{tool} land --shared <branch> -m")));
        assert!(text.contains("check --shared --brief"));
        assert!(
            text.contains("without committing") && text.contains("no local `cfork.sharedCheck`")
        );
        assert!(text.contains("retries") && text.contains("--after"));
        assert!(text.contains("without a pipe") && text.contains("end your turn"));
        assert!(!text.contains("check --shared` once") && !text.contains("join-only"));
        assert!(!text.contains("pnpm"));
    }
    p.git(&["config", "--unset", "cfork.sharedCheck"]);
    p.cfork(&["init", "--no-codex"]);
    assert_eq!(p.file("CLAUDE.md"), plain);
    p.git(&["config", "cfork.sharedCheck", "true"]);
    p.git(&["config", "cfork.checkJobs", "0"]);
    assert!(p.fails(&["check", "--shared"]).contains("positive"));
}

#[test]
fn init_suggests_only_unset_and_usable_check_settings() {
    let p = Project::bare(&[("README", "base\n")]);
    p.git(&["config", "cfork.sharedCheck", "true"]);
    // No disk or RAM filesystem has a GiB free for each of these slots.
    p.git(&["config", "cfork.checkJobs", &usize::MAX.to_string()]);
    let said = p.cfork(&["init", "--no-codex"]);
    assert!(!said.contains("cfork.checkTmpdir"), "{said}");
    p.git(&["config", "cfork.checkJobs", "1"]);
    let said = p.cfork(&["init", "--no-codex"]);
    assert!(!said.contains("cfork.sharedOverlap") && !said.contains("cfork.mergeTrain"), "{said}");
    p.git(&["config", "cfork.checkJobs", "2"]);
    p.git(&["config", "cfork.sharedOverlap", "false"]);
    p.git(&["config", "cfork.mergeTrain", "false"]);
    p.git(&["config", "cfork.checkTmpdir", "/some/path"]);
    let config = p.file(".git/config");
    let said = p.cfork(&["init", "--no-codex"]);
    assert!(!said.contains("cfork.sharedOverlap") && !said.contains("cfork.mergeTrain"), "{said}");
    assert!(!said.contains("cfork.checkTmpdir"), "{said}");
    assert_eq!(p.file(".git/config"), config);
}

#[test]
fn six_agents_share_one_validator_and_keep_their_own_timings() {
    let p = setup(
        "echo run >> ROOT/../runs; until test -f ROOT/../go; do sleep .02; done; echo checked",
    );
    let agents = ["First", "Second", "Third", "Fourth", "Fifth", "Sixth"].map(|name| p.agent(name));
    let runs = agents.each_ref().map(|a| a.start("cfork check --shared"));
    queued(&p, 6);
    let status = state(&p);
    assert_eq!(
        status["checks"].as_array().unwrap().iter().filter(|j| !j["started"].is_null()).count(),
        1
    );
    release(&p);
    for (agent, job) in agents.iter().zip(runs) {
        let said = agent.finish(job);
        assert!(said.contains("checked"), "{said}");
    }
    assert_eq!(p.file("../runs"), "run\n");
    let report = checks(&p);
    assert_eq!(report.len(), 6);
    assert_eq!(
        report
            .iter()
            .map(|r| r["by"].as_str().unwrap())
            .collect::<std::collections::BTreeSet<_>>()
            .len(),
        6
    );
    assert_eq!(report.iter().filter(|r| r["result"] == "joined" && r["run_ms"] == 0).count(), 5);
}

#[test]
fn the_validator_cannot_approve_a_changed_configuration() {
    let p = setup("touch ROOT/../running; until test -f ROOT/../go; do sleep .02; done");
    let job = start(&p, &["check", "--shared"]);
    wait_for(|| p.exists("../running"), LONG);
    p.git(&["config", "cfork.sharedCheck", "exit 5"]);
    release(&p);
    assert!(finish(job, 1).contains("cfork.sharedCheck changed"));
    finish(start(&p, &["check", "--shared"]), 5);
}

#[test]
fn cleaning_removes_a_pass_and_does_not_invalidate_an_active_check() {
    let p = setup("echo run >> ROOT/../runs; until test -f ROOT/../go; do sleep .02; done");
    let job = start(&p, &["check", "--shared"]);
    wait_for(|| p.exists("../runs"), LONG);
    p.cfork(&["clean"]);
    release(&p);
    finish(job, 0);
    p.cfork(&["check", "--shared"]);
    assert_eq!(p.file("../runs"), "run\n");
    p.cfork(&["clean"]);
    p.cfork(&["check", "--shared"]);
    assert_eq!(p.file("../runs"), "run\nrun\n");
}

#[test]
fn timeout_is_never_reused_and_releases_capacity() {
    let p = setup("echo run >> ROOT/../runs; sleep 60");
    p.git(&["config", "cfork.landTimeout", "1"]);
    assert!(p.fails(&["check", "--shared"]).contains("timed out"));
    queued(&p, 0);
    assert_eq!(checks(&p)[0]["result"], "interrupted");
    p.git(&["config", "cfork.sharedCheck", "echo ok"]);
    assert_eq!(p.cfork(&["check", "--shared"]), "ok\n");
}

#[test]
fn join_only_recovers_a_failed_caller_without_another_run_or_landing_reservation() {
    let p = setup(
        "echo run >> ROOT/../runs; test -f fixed || exit 2; touch ROOT/../started; until test -f ROOT/../go; do sleep .02; done; echo covered",
    );
    p.git(&["config", "cfork.checkJobs", "1"]);
    let (mut undo, mut fees) = (p.agent("Undo"), p.agent("Fees"));
    add(&mut undo, "undo");
    add(&mut fees, "fees");
    assert!(undo.bash("cfork check --shared --brief").contains("FAILED"));
    add(&mut fees, "fixed");
    let retry = fees.start("cfork check --shared --brief");
    wait_for(|| p.exists("../started"), LONG);
    let joined = undo.start("cfork check --shared --join-only --brief");
    queued(&p, 2);
    assert!(state(&p)["testing"].is_null());
    release(&p);
    let said = undo.finish(joined);
    assert!(said.contains("joined") && said.contains("covered"), "{said}");
    assert!(fees.finish(retry).contains("passed"));
    let said = undo.bash("cfork land -m Undo");
    assert!(said.contains("Landed undo"), "{said}");
    assert_eq!(p.git(&["ls-tree", "--name-only", "HEAD"]), "README\nundo\n");
    assert_eq!(p.file("../runs"), "run\nrun\n");
    assert!(
        checks(&p).iter().any(|r| r["by"] == "undo" && r["result"] == "joined" && r["exit"] == 0)
    );
}

#[test]
fn join_only_never_starts_a_worker_or_takes_an_old_result() {
    let p = held_validation();
    let join = ["check", "--shared", "--join-only"];
    assert!(p.fails(&join).contains("No check started"));
    assert!(!p.exists("../runs"));
    let run = start(&p, &["check", "--shared"]);
    wait_for(|| p.exists("../runs"), LONG);
    p.put("later", "fixed\n");
    assert!(p.fails(&join).contains("No check started"));
    release(&p);
    finish(run, 0);
    assert!(p.fails(&join).contains("No check started"));
    queued(&p, 0);
    assert_eq!(p.file("../runs"), "run\nrun\n");
}

#[test]
fn join_only_does_not_follow_up_when_its_own_work_changes() {
    let p = held_validation();
    let (mut a, mut b) = (p.agent("First"), p.agent("Second"));
    add(&mut a, "one");
    add(&mut b, "two");
    let run = a.start("cfork check --shared");
    wait_for(|| p.exists("../runs"), LONG);
    let join = b.start("cfork check --shared --join-only");
    queued(&p, 2);
    add(&mut b, "late");
    release(&p);
    let said = b.finish(join);
    assert!(said.contains("No follow-up started"), "{said}");
    a.finish(run);
    queued(&p, 0);
    assert_eq!(p.file("../runs"), "run\n");
    assert!(b.bash("cfork land -m Verified").contains("Landed second"));
    assert_eq!(p.file("../runs"), "run\nrun\n");
}

#[test]
fn join_only_cannot_become_a_worker_if_the_validator_dies() {
    let p = held_validation();
    let mut run = start(&p, &["check", "--shared"]);
    wait_for(|| p.exists("../runs"), LONG);
    let joined = start(&p, &["check", "--shared", "--join-only"]);
    queued(&p, 2);
    run.kill().unwrap();
    run.wait().unwrap();
    release(&p);
    let said = finish(joined, 1);
    assert!(said.contains("interrupted"), "{said}");
    assert_eq!(p.file("../runs"), "run\n");
    queued(&p, 0);
}

#[test]
fn the_automatic_landing_retest_uses_private_temp_space_and_reports_its_tree() {
    let p = setup(
        r#"echo "$TMPDIR" >> ROOT/../dirs; touch "$TMPDIR/data" || exit 5; test ! -f broken || exit 7; echo begin; yes noisy | head -1500; echo end"#,
    );
    let root = p.root.parent().unwrap().join("temporary files");
    std::fs::create_dir(&root).unwrap();
    p.git(&["config", "cfork.checkTmpdir", root.to_str().unwrap()]);
    let (mut a, mut b) = (p.agent("First"), p.agent("Second"));
    add(&mut a, "own");
    add(&mut b, "broken");
    assert!(a.bash("cfork check --shared --brief").contains("FAILED"));
    let said = a.bash("cfork land -m Verified");
    for expected in ["Landed first", "begin", "Full log in", "end"] {
        assert!(said.contains(expected), "{said}");
    }
    assert!(said.matches("noisy").count() < 800);
    let dirs = p.file("../dirs");
    let paths = dirs.lines().map(std::path::Path::new).collect::<Vec<_>>();
    assert_eq!(paths.len(), 2);
    assert_ne!(paths[0], paths[1]);
    for path in paths {
        assert_eq!(path.parent(), Some(root.as_path()));
        assert!(!path.exists());
    }
    let rows = checks(&p);
    assert_eq!(rows.len(), 2);
    assert_eq!(rows[0]["exit"], 7);
    assert_eq!(rows[1]["view"], "land");
    assert_eq!(rows[1]["exit"], 0);
    assert_eq!(rows[1]["tree"], p.git(&["rev-parse", "HEAD^{tree}"]).trim());
    assert_ne!(rows[0]["tree"], rows[1]["tree"]);
    assert_eq!(p.git(&["ls-tree", "--name-only", "HEAD"]), "README\nown\n");
    // A user-specified test keeps the environment it requested.
    let said = b.bash("cfork land -m Explicit --test 'test -z \"$TMPDIR\"'");
    assert!(said.contains("Landed second"), "{said}");
}

#[test]
fn a_queued_automatic_retest_gets_the_configured_temp_root_and_stays_confined() {
    let p = setup(
        r#"echo "$TMPDIR" >> ROOT/../dirs; test -f ROOT/../allow || exit 3; touch ROOT/../retesting; until test -f ROOT/../go; do sleep .02; done; test -f one && test -f two && test ! -f later"#,
    );
    let root = p.root.parent().unwrap().join("temp");
    std::fs::create_dir(&root).unwrap();
    p.git(&["config", "cfork.checkTmpdir", root.to_str().unwrap()]);
    if cfg!(feature = "relay") {
        let cmd = p.git(&["config", "cfork.sharedCheck"]);
        p.git(&[
            "config",
            "cfork.sharedCheck",
            &format!("{} && ! test -w {}/README", cmd.trim(), p.root.display()),
        ]);
    }
    let (mut a, mut b) = (p.agent("First"), p.agent("Second"));
    add(&mut a, "one");
    add(&mut b, "two");
    assert!(b.bash("cfork check --shared").contains("FAILED"));
    let queued = b.bash("cfork land --after first -m Two");
    assert!(queued.contains("as soon as"), "{queued}");
    add(&mut b, "later");
    p.put("../allow", "");
    a.bash("cfork land -m One");
    wait_for(|| p.exists("../retesting"), LONG);
    let live = state(&p);
    release(&p);
    assert!(
        live["checks"]
            .as_array()
            .unwrap()
            .iter()
            .any(|j| j["view"] == "land" && j["by"] == "second"),
        "{live}"
    );
    wait_for(|| p.git(&["log", "-1", "--format=%s"]) == "Two\n", LONG);
    let rows = checks(&p);
    assert!(rows.iter().any(|j| j["view"] == "land" && j["by"] == "second"), "{rows:?}");
    let dirs = p.file("../dirs");
    assert_eq!(dirs.lines().count(), 2);
    for path in dirs.lines().map(std::path::Path::new) {
        assert_eq!(path.parent(), Some(root.as_path()));
        assert!(!path.exists());
    }
    // update-ref precedes index synchronization within the daemon request.
    p.sound();
    assert_eq!(p.git(&["status", "--porcelain"]), "?? later\n");
}

#[test]
fn an_unusable_temp_root_or_a_failed_retest_never_commits() {
    let p = setup(r#"echo run >> ROOT/../runs; echo broken; exit 9"#);
    let mut a = p.agent("First");
    add(&mut a, "bad");
    assert!(a.bash("cfork check --shared").contains("FAILED"));
    p.git(&["config", "cfork.checkTmpdir", "relative"]);
    assert!(a.fails(&["land"]).contains("cfork.checkTmpdir"));
    assert_eq!(p.file("../runs"), "run\n");
    p.git(&["config", "--unset", "cfork.checkTmpdir"]);
    let failure = a.fails(&["land"]);
    assert!(failure.contains("broken") && failure.contains("failed on the tree"), "{failure}");
    assert_eq!(p.git(&["log", "-1", "--format=%s"]), "base\n");
    assert_eq!(checks(&p).last().unwrap()["exit"], 9);
}

#[test]
fn join_only_selects_the_matching_overlapping_worker_and_keeps_its_failure() {
    let p = setup(
        "echo run >> ROOT/../runs; if test -f two; then touch ROOT/../new; until test -f ROOT/../go; do sleep .02; done; echo new-failure; exit 7; fi; touch ROOT/../old; until test -f ROOT/../go; do sleep .02; done; echo old-pass",
    );
    p.git(&["config", "cfork.sharedOverlap", "true"]);
    let (mut a, mut b, mut c) = (p.agent("First"), p.agent("Second"), p.agent("Third"));
    add(&mut a, "one");
    add(&mut c, "three");
    let primary = a.start("cfork check --shared");
    wait_for(|| p.exists("../old"), LONG);
    add(&mut b, "two");
    let follow = b.start("cfork check --shared");
    wait_for(|| p.exists("../new"), LONG);
    let joined = c.start("cfork check --shared --join-only --brief; echo exit-$?");
    queued(&p, 3);
    release(&p);
    let said = c.finish(joined);
    assert!(said.contains("new-failure") && said.contains("exit-7"), "{said}");
    assert!(a.finish(primary).contains("old-pass"));
    assert!(b.finish(follow).contains("FAILED"));
    assert_eq!(p.file("../runs"), "run\nrun\n");
    let said = c.bash("cfork land -m Verified");
    assert!(said.contains("testing exactly") && said.contains("Landed third"), "{said}");
    assert_eq!(p.file("../runs"), "run\nrun\nrun\n");
}

#[cfg(feature = "relay")]
fn held_generator(p: &Project, dry: bool) -> Child {
    let generate = format!(
        "echo fresh > generated; touch {0}/../prepared; while test -d {0} && ! test -f {0}/../publish; do sleep .02; done",
        p.root.display()
    );
    let mut args = vec!["run"];
    if dry {
        args.push("--dry-run");
    }
    args.extend(["--", "sh", "-c", &generate]);
    let child = start(p, &args);
    wait_for(|| p.exists("../prepared"), LONG);
    child
}

#[cfg(feature = "relay")]
#[test]
fn shared_snapshot_waits_for_a_publishing_generator_and_includes_its_changes() {
    use std::io::{BufRead, BufReader};
    let p = setup("echo run >> ROOT/../runs; grep -q fresh generated");
    let generator = held_generator(&p, false);
    let mut worker = start(&p, &["check", "--shared", "--brief"]);
    let mut stderr = BufReader::new(worker.stderr.take().unwrap());
    let mut line = String::new();
    while stderr.read_line(&mut line).unwrap() > 0 && !line.contains("before shared validation") {}
    worker.stderr = Some(stderr.into_inner());
    p.put("../publish", "");
    finish(generator, 0);
    assert!(line.contains("before shared validation"), "{line}");
    finish(worker, 0);
    assert_eq!(p.file("../runs"), "run\n");
    assert_eq!(p.file("generated"), "fresh\n");
}

#[cfg(feature = "relay")]
#[test]
fn shared_snapshot_does_not_wait_for_dry_or_dead_publishers() {
    let p = setup("test ! -f generated");
    let dry = held_generator(&p, true);
    let said = finish(start(&p, &["check", "--shared"]), 0);
    p.put("../publish", "");
    finish(dry, 0);
    assert!(!said.contains("before shared validation"), "{said}");
    assert!(!p.exists("generated"));

    // A signalled command leaves its prepared copy behind without run_finish.
    let stopped = start(&p, &["run", "--", "sh", "-c", "echo fresh > generated; kill -TERM $$"]);
    finish(stopped, 143);
    let said = finish(start(&p, &["check", "--shared", "--fresh"]), 0);
    assert!(!said.contains("before shared validation"), "{said}");
    assert!(!p.exists("generated"));
}

#[cfg(feature = "relay")]
#[test]
fn only_the_shared_worker_waits_for_a_publisher_and_the_wait_is_bounded() {
    let p = setup("test ! -f generated");
    let generator = held_generator(&p, false);
    let quick = finish(start(&p, &["check", "--quick", "--", "true"]), 0);
    let join = p.fails(&["check", "--shared", "--join-only"]);
    let mut worker = start(&p, &["check", "--shared"]);
    wait_for(|| worker.try_wait().unwrap().is_some(), LONG);
    p.put("../publish", "");
    finish(generator, 0);
    assert!(!quick.contains("before shared validation"), "{quick}");
    assert!(
        join.contains("No check started") && !join.contains("before shared validation"),
        "{join}"
    );
    let said = finish(worker, 0);
    assert!(said.contains("before shared validation"), "{said}");
    assert_eq!(p.file("generated"), "fresh\n");
}

#[test]
fn shared_landing_tests_only_the_proposed_commit_and_never_uses_a_merged_pass() {
    let p = setup("echo run >> ROOT/../runs; test -f own && test ! -f broken");
    let (mut a, mut b) = (p.agent("First"), p.agent("Second"));
    add(&mut a, "own");
    a.bash("cfork check --shared");
    assert_eq!(checks(&p)[0]["exit"], 0);
    add(&mut b, "broken");
    let said = a.bash("cfork land --shared -m Isolated");
    assert!(said.contains("testing exactly") && said.contains("Landed first"), "{said}");
    assert_eq!(p.git(&["ls-tree", "--name-only", "HEAD"]), "README\nown\n");
    assert_eq!(p.file("../runs"), "run\nrun\n");
    let rows = checks(&p);
    assert_eq!(rows[1]["view"], "land");
    assert_eq!(rows[1]["tree"], p.git(&["rev-parse", "HEAD^{tree}"]).trim());
    assert!(b.fails(&["land", "--shared"]).contains("not landed"));
    assert_eq!(p.git(&["log", "-1", "--format=%s"]), "Isolated\n");
}

#[test]
fn shared_landing_requires_the_configured_validator_even_after_queueing() {
    let p = setup("touch ROOT/../must-not-run");
    let (mut a, mut b) = (p.agent("First"), p.agent("Second"));
    add(&mut a, "one");
    add(&mut b, "two");
    for flag in ["--test=true", "--no-test", "--dry-run", "--cancel"] {
        assert!(p.fails(&["land", "--shared", flag]).contains("cannot be used"));
    }
    let queued = b.bash("cfork land --after first --shared -m Two");
    assert!(queued.contains("as soon as"), "{queued}");
    p.git(&["config", "--unset", "cfork.sharedCheck"]);
    assert!(a.fails(&["land", "--shared"]).contains("cfork.sharedCheck"));
    a.bash("cfork land -m One");
    wait_for(
        || state(&p)["branches"].as_array().unwrap().iter().all(|b| b["lands_after"].is_null()),
        LONG,
    );
    assert!(!p.exists("../must-not-run"));
    assert_eq!(p.git(&["log", "--format=%s"]), "One\nbase\n");
}
