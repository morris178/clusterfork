//! Both builds exercise real processes, Git trees and build-directory locks.
mod harness;
use harness::{CFORK, Project, wait_for};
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
    p.cfork(&["init", "--no-codex"]);
    assert!(p.file("CLAUDE.md").contains("checks on merged"));
    assert!(p.fails(&["check", "--shared"]).contains("cfork.sharedCheck"));
    p.git(&["config", "cfork.sharedCheck", "true"]);
    p.cfork(&["init", "--no-codex"]);
    assert!(p.file("CLAUDE.md").contains("check --mine --affected"));
    assert!(p.file("CLAUDE.md").contains("check --shared"));
    p.git(&["config", "cfork.checkJobs", "0"]);
    assert!(p.fails(&["check", "--shared"]).contains("positive"));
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
