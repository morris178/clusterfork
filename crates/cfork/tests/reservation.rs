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
fn the_branch_in_front_takes_the_lines_it_needs_without_waiting_back() {
    let p = project();
    let (mut fees, mut export) = (p.agent("Fees"), p.agent("Export"));
    let change = |a: &mut Agent, from: &str, to: &str| {
        if cfg!(feature = "relay") {
            a.bash(&format!("cfork edit README --old {from} --new {to}"))
        } else {
            a.read("README");
            a.edit("README", from, to)
        }
    };
    change(&mut fees, "hello", "fees");
    change(&mut export, "fees", "fees_csv");
    write(&mut export, "download");
    let queued = export.bash("cfork land --after fees -m Export --test 'test -f download'");
    assert!(queued.contains("as soon as fees"), "{queued}");
    let note = change(&mut fees, "fees_csv", "renamed_csv");
    let dry = fees.bash("cfork land --dry-run");
    for text in [note, dry] {
        assert!(text.contains("export is already waiting for fees"), "{text}");
        assert!(!text.contains("--after export"), "{text}");
    }
    assert!(fees.fails(&["land", "--after", "export"]).contains("already waits"));
    fees.bash("cfork land -m Fees --test 'grep -q renamed_csv README && ! test -f download'");
    history(&p, "Export\nFees\nbase\n");
    assert_eq!(p.git(&["show", "HEAD^:README"]), "renamed_csv\n");
    assert_eq!(p.git(&["status", "--porcelain"]), "");
}

fn change_readme(agent: &mut Agent, from: &str, to: &str) {
    if cfg!(feature = "relay") {
        agent.bash_as_agent(&["edit", "README", "--old", from, "--new", to]);
    } else {
        agent.edit("README", from, to);
    }
}

const ORIGINAL: &str = "dues\nseparator\nkeys dues\n";
const FEES: &str = "fees\nseparator\nkeys fees games\n";
const BOTH: &str = "fees games\nseparator\nkeys fees games\n";

fn overlapping_edits(fees: &mut Agent, export: &mut Agent) {
    fees.read("README");
    export.read("README");
    change_readme(fees, "dues\nseparator", "fees\nseparator");
    // Export loses on the first line but wins on the last one.
    change_readme(export, ORIGINAL, "dues games\nseparator\nkeys dues games\n");
    fees.read("README");
    change_readme(fees, "keys dues games", "keys fees games");
}

fn resolve_and_queue(export: &mut Agent) {
    export.read("README");
    change_readme(export, "fees\nseparator", "fees games\nseparator");
    write(export, "download");
    let queued = export.bash("cfork land --after fees -m Export --test 'grep -qx \"fees games\" README && test -f download'");
    assert!(queued.contains("as soon as fees"), "{queued}");
}

#[test]
fn the_queued_branch_keeps_its_resolution_of_a_partial_dependency() {
    let p = Project::new(&[("README", ORIGINAL)]);
    let (mut fees, mut export) = (p.agent("Fees"), p.agent("Export"));
    overlapping_edits(&mut fees, &mut export);
    assert_eq!(p.file("README"), FEES);
    assert!(p.cfork(&["status"]).contains("clash"));
    assert!(export.fails(&["land", "--after", "fees"]).contains("unsettled"));
    let blocked = fees.fails(&["land"]);
    assert!(blocked.contains("export needs to settle") && !blocked.contains("yield"), "{blocked}");
    resolve_and_queue(&mut export);
    assert_eq!(p.file("README"), BOTH);
    assert!(!p.cfork(&["status"]).contains("clash"));
    export.stop();
    let dry = fees.bash("cfork land --dry-run");
    assert!(dry.contains("stays in export") && !dry.contains("yield"), "{dry}");
    let said = fees.bash("cfork land -m Fees --test 'grep -qx fees README && grep -qx \"keys fees games\" README && ! test -f download'");
    assert!(said.contains("Landed fees"), "{said}");
    history(&p, "Export\nFees\nbase\n");
    assert_eq!(p.git(&["show", "HEAD^:README"]), FEES);
    assert_eq!(p.git(&["show", "HEAD:README"]), BOTH);
    assert_eq!(p.git(&["status", "--porcelain"]), "");
}

#[test]
fn cancelling_the_resolution_during_the_first_test_stops_the_commit() {
    let p = Project::new(&[("README", ORIGINAL)]);
    let (mut fees, mut export) = (p.agent("Fees"), p.agent("Export"));
    overlapping_edits(&mut fees, &mut export);
    resolve_and_queue(&mut export);
    let first = fees.start(&format!("cfork land -m Fees --test '{}'", test(&p, "true")));
    started(&p);
    export.bash("cfork land --cancel");
    go(&p);
    let said = fees.finish(first);
    assert!(said.contains("queued resolution") && said.contains("changed"), "{said}");
    assert_eq!(p.git(&["log", "--format=%s"]), "base\n");
    let said = fees.fails(&["land"]);
    assert!(said.contains("only in this proposed commit") && !said.contains("yield"), "{said}");
    assert_eq!(p.file("README"), BOTH);
    p.sound();
}

#[test]
fn a_second_collision_while_settling_the_first_keeps_both_resolutions() {
    let base = "mayDues\ncomment dues\nA\nkeys dues\nB\nmayDues dues\n";
    let p = Project::new(&[("README", base)]);
    let (mut fees, mut export) = (p.agent("Fees"), p.agent("Export"));
    fees.read("README");
    export.read("README");
    change_readme(&mut fees, base, "mayFees\ncomment fees\nA\nkeys dues\nB\nmayFees dues\n");
    change_readme(
        &mut export,
        base,
        "mayDues\ncomment games dues\nA\nkeys games dues\nB\ngames mayDues dues\n",
    );
    let seen = "mayFees\ncomment fees\nA\nkeys games dues\nB\nmayFees dues\n";
    assert_eq!(p.file("README"), seen);
    export.read("README");
    fees.read("README");
    let first = "mayFees\ncomment fees\nA\nkeys games fees\nB\nmayFees fees\n";
    change_readme(&mut fees, seen, first);
    change_readme(
        &mut export,
        seen,
        "mayFees\ncomment games fees\nA\nkeys games dues\nB\ngames mayFees dues\n",
    );
    assert!(p.cfork(&["status"]).contains("clash"));
    assert_eq!(
        p.file("README"),
        "mayFees\ncomment games fees\nA\nkeys games fees\nB\nmayFees fees\n"
    );
    export.read("README");
    change_readme(&mut export, "mayFees fees\n", "games mayFees fees\n");
    let merged = "mayFees\ncomment games fees\nA\nkeys games fees\nB\ngames mayFees fees\n";
    assert_eq!(p.file("README"), merged);
    assert!(!p.cfork(&["status"]).contains("clash"));
    let said = export.bash("cfork land --after fees -m Export");
    assert!(said.contains("as soon as fees"), "{said}");
    export.stop();
    let said = fees.bash("cfork land -m Fees");
    assert!(said.contains("Landed fees"), "{said}");
    history(&p, "Export\nFees\nbase\n");
    assert_eq!(p.git(&["show", "HEAD^:README"]), first);
    assert_eq!(p.git(&["show", "HEAD:README"]), merged);
    assert_eq!(p.git(&["status", "--porcelain"]), "");
}

#[test]
fn the_second_commit_can_fail_its_test_and_retry_without_losing_the_resolution() {
    let p = Project::new(&[("README", ORIGINAL)]);
    let (mut fees, mut export) = (p.agent("Fees"), p.agent("Export"));
    overlapping_edits(&mut fees, &mut export);
    export.read("README");
    change_readme(&mut export, "fees\nseparator", "fees games\nseparator");
    let mut third = p.agent("Third");
    write(&mut third, "unrelated");
    let queued = export.bash("cfork land --after third -m Export");
    assert!(queued.contains("as soon as third"), "{queued}");
    assert!(fees.fails(&["land"]).contains("only in this proposed commit"));
    export.bash("cfork land --cancel");
    let queued = export.bash("cfork land --after fees -m Export --test false");
    assert!(queued.contains("as soon as fees"), "{queued}");
    let said = fees.bash("cfork land -m Fees");
    assert!(said.contains("Landed fees"), "{said}");
    wait_for(|| export.bash("true").contains("export could not land"), LONG);
    assert_eq!(p.git(&["show", "HEAD:README"]), FEES);
    assert_eq!(p.file("README"), BOTH);
    p.restart();
    let said = export.bash("cfork land -m Export --test 'grep -qx \"fees games\" README'");
    assert!(said.contains("Landed export"), "{said}");
    history(&p, "Export\nFees\nbase\n");
    assert_eq!(p.git(&["show", "HEAD:README"]), BOTH);
    assert_eq!(p.git(&["status", "--porcelain"]), "?? unrelated\n");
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

fn train() -> Project {
    let p = project();
    p.git(&["config", "cfork.mergeTrain", "true"]);
    p.git(&["config", "cfork.landTimeout", "20"]);
    p
}

#[test]
fn the_second_test_can_finish_first_but_commits_in_order() {
    let p = train();
    let (mut a, mut b, mut c) = (p.agent("First"), p.agent("Second"), p.agent("Third"));
    write(&mut a, "one");
    write(&mut b, "two");
    write(&mut c, "three");
    let first = a
        .start(&format!("cfork land -m One --test '{}'", test(&p, "test -e one && ! test -e two")));
    started(&p);
    let root = p.root.display();
    let lock = if cfg!(feature = "relay") {
        format!("test ! -w {root}/README && ")
    } else {
        String::new()
    };
    let second = format!(
        "echo run >> {root}/../second; {lock}test -e one && test -e two && ! test -e three && ! test -e later && touch {root}/../passed"
    );
    let said = b.bash_as_agent(&["land", "-m", "Two", "--test", &second]);
    assert!(said.contains("queued to land"), "{said}");
    write(&mut b, "later");
    let third =
        format!("echo run >> {root}/../third; test -e two && test -e three && ! test -e later");
    c.bash_as_agent(&["land", "-m", "Three", "--test", &third]);
    wait_for(|| p.exists("../passed"), LONG);
    let status: serde_json::Value = serde_json::from_str(&p.cfork(&["status", "--json"])).unwrap();
    assert_eq!(status["testing"], "first");
    assert_eq!(status["testing_ahead"], "second");
    assert_eq!(status["queued"], serde_json::json!(["second", "third"]));
    assert!(!p.exists("../third"));
    assert_eq!(p.git(&["log", "--format=%s"]), "base\n");
    go(&p);
    assert!(a.finish(first).contains("Landed first"));
    history(&p, "Three\nTwo\nOne\nbase\n");
    assert_eq!(p.file("../second"), "run\n");
    assert_eq!(p.file("../third"), "run\n");
    assert_eq!(p.git(&["status", "--short"]), "?? later\n");
    assert_eq!(p.git(&["show", "--format=", "--name-only", "HEAD~1"]), "two\n");
}

#[test]
fn losing_the_predicted_parent_discards_both_passes_and_failures() {
    for stale in ["true", "false"] {
        let p = train();
        let (mut a, mut b) = (p.agent("First"), p.agent("Second"));
        write(&mut a, "one");
        write(&mut b, "two");
        let first = a.start(&format!("cfork land -m One --test '{}'", test(&p, "false")));
        started(&p);
        let root = p.root.display();
        let test = format!(
            "if test -e one; then echo both >> {root}/../second; {stale}; \
             else echo alone >> {root}/../second; test -e two; fi"
        );
        let said = b.bash_as_agent(&["land", "-m", "Two", "--test", &test]);
        assert!(said.contains("queued to land"), "{said}");
        wait_for(|| p.exists("../second"), LONG);
        go(&p);
        assert!(a.finish(first).contains("failed on the tree"));
        history(&p, "Two\nbase\n");
        assert_eq!(p.file("../second"), "both\nalone\n");
        assert_eq!(p.git(&["status", "--short"]), "?? one\n");
    }
}

#[test]
fn a_real_failure_on_the_predicted_tree_is_reported_only_after_its_turn() {
    let p = train();
    let (mut a, mut b, mut c) = (p.agent("First"), p.agent("Second"), p.agent("Third"));
    write(&mut a, "one");
    write(&mut b, "two");
    write(&mut c, "three");
    let first = a.start(&format!("cfork land -m One --test '{}'", test(&p, "true")));
    started(&p);
    let fail = format!("echo run >> {}/../tried; echo bad-combination; exit 1", p.root.display());
    b.bash_as_agent(&["land", "-m", "Two", "--test", &fail]);
    c.bash("cfork land --no-test -m Three");
    wait_for(|| p.exists("../tried"), LONG);
    assert!(!b.bash("true").contains("could not land"));
    go(&p);
    assert!(a.finish(first).contains("Landed first"));
    history(&p, "Three\nOne\nbase\n");
    assert_eq!(p.file("../tried"), "run\n");
    let note = b.bash("true");
    assert!(note.contains("second could not land") && note.contains("bad-combination"), "{note}");
    assert!(!b.bash("true").contains("could not land"));
}

#[test]
fn cancel_a_test_ahead_and_replace_the_request() {
    let p = train();
    let (mut a, mut b) = (p.agent("First"), p.agent("Second"));
    write(&mut a, "one");
    write(&mut b, "two");
    let first = a.start(&format!("cfork land -m One --test '{}'", test(&p, "true")));
    started(&p);
    let command = format!("echo $$ > {}/../shell; sleep 60", p.root.display());
    b.bash_as_agent(&["land", "-m", "Discard", "--test", &command]);
    wait_for(|| p.exists("../shell"), LONG);
    let shell = p.file("../shell");
    b.bash("cfork land --cancel");
    let next =
        format!("echo run >> {}/../replacement; test -e one && test -e two", p.root.display());
    let said = b.bash_as_agent(&["land", "-m", "Two", "--test", &next]);
    assert!(said.contains("queued to land"), "{said}");
    wait_for(|| p.exists("../replacement") && !harness::runs(&shell), LONG);
    go(&p);
    assert!(a.finish(first).contains("Landed first"));
    history(&p, "Two\nOne\nbase\n");
    assert_eq!(p.file("../replacement"), "run\n");
}

#[test]
fn a_manual_commit_invalidates_both_candidates() {
    let p = train();
    let (mut a, mut b) = (p.agent("First"), p.agent("Second"));
    write(&mut a, "one");
    write(&mut b, "two");
    let root = p.root.display();
    let first = a.start(&format!(
        "cfork land -m One --test 'echo run >> {root}/../runs; if ! test -e manual; then sleep 60; fi; test -e one && ! test -e two'"
    ));
    started(&p);
    let check = format!(
        "if test -e manual; then echo new >> {root}/../second; test -e one && test -e two; \
         else echo old >> {root}/../second; sleep 60; fi"
    );
    b.bash_as_agent(&["land", "-m", "Two", "--test", &check]);
    wait_for(|| p.exists("../second"), LONG);
    p.put("manual", "manual\n");
    p.git(&["add", "manual"]);
    p.git(&["commit", "-qm", "Manual"]);
    assert!(a.finish(first).contains("Landed first"));
    history(&p, "Two\nOne\nManual\nbase\n");
    assert_eq!(p.file("../runs"), "run\nrun\n");
    assert_eq!(p.file("../second"), "old\nnew\n");
}

#[test]
fn only_the_freshly_planned_tree_can_reuse_a_pass() {
    let p = train();
    let (mut a, mut b) = (p.agent("First"), p.agent("Second"));
    write(&mut a, "one");
    write(&mut b, "two");
    write(&mut b, "extra");
    let edit = p.cfork(&["log", "-n", "1"]);
    let edit = edit.split_whitespace().next().unwrap();
    let first = a.start(&format!("cfork land -m One --test '{}'", test(&p, "true")));
    started(&p);
    let root = p.root.display();
    let check = format!(
        "if test -e extra; then echo old >> {root}/../second; else echo new >> {root}/../second; fi; test -e one && test -e two"
    );
    b.bash_as_agent(&["land", "-m", "Two", "--test", &check]);
    wait_for(|| p.exists("../second"), LONG);
    p.cfork(&["hide", edit]);
    go(&p);
    assert!(a.finish(first).contains("Landed first"));
    history(&p, "Two\nOne\nbase\n");
    assert_eq!(p.file("../second"), "old\nnew\n");
    assert_eq!(p.git(&["show", "--format=", "--name-only", "HEAD"]), "two\n");
}

#[test]
fn the_third_test_starts_while_the_second_is_still_running() {
    let p = train();
    let (mut a, mut b, mut c) = (p.agent("First"), p.agent("Second"), p.agent("Third"));
    write(&mut a, "one");
    write(&mut b, "two");
    write(&mut c, "three");
    let first = a.start(&format!("cfork land -m One --test '{}'", test(&p, "true")));
    started(&p);
    let root = p.root.display();
    let second = format!(
        "echo run >> {root}/../second; until test -e {root}/../go2; do sleep 0.02; done; \
         test -e one && test -e two && ! test -e three"
    );
    b.bash_as_agent(&["land", "-m", "Two", "--test", &second]);
    wait_for(|| p.exists("../second"), LONG);
    let third =
        format!("test -e one && test -e two && test -e three && echo run >> {root}/../third");
    c.bash_as_agent(&["land", "-m", "Three", "--test", &third]);
    assert!(!p.exists("../third"));
    go(&p);
    assert!(a.finish(first).contains("Landed first"));
    wait_for(|| p.exists("../third"), LONG);
    assert_eq!(p.git(&["log", "--format=%s"]), "One\nbase\n");
    let status: serde_json::Value = serde_json::from_str(&p.cfork(&["status", "--json"])).unwrap();
    assert_eq!(status["testing"], "second");
    assert_eq!(status["testing_ahead"], "third");
    std::fs::write(p.root.with_file_name("go2"), "").unwrap();
    history(&p, "Three\nTwo\nOne\nbase\n");
    assert_eq!(p.file("../second"), "run\n");
    assert_eq!(p.file("../third"), "run\n");
}

#[test]
fn testing_ahead_is_opt_in_and_does_not_skip_an_untested_request() {
    for enabled in [false, true] {
        let p = if enabled { train() } else { project() };
        let (mut a, mut b, mut c) = (p.agent("First"), p.agent("Second"), p.agent("Third"));
        write(&mut a, "one");
        write(&mut b, "two");
        write(&mut c, "three");
        let first = a.start(&format!("cfork land -m One --test '{}'", test(&p, "true")));
        started(&p);
        if enabled {
            b.bash("cfork land --no-test -m Two");
        } else {
            b.bash("cfork land --test 'test -e one' -m Two");
        }
        c.bash("cfork land --test 'test -e two' -m Three");
        let status: serde_json::Value =
            serde_json::from_str(&p.cfork(&["status", "--json"])).unwrap();
        assert!(status["testing_ahead"].is_null(), "{status}");
        assert_eq!(status["queued"], serde_json::json!(["second", "third"]));
        go(&p);
        assert!(a.finish(first).contains("Landed first"));
        history(&p, "Three\nTwo\nOne\nbase\n");
    }
}

#[test]
fn an_older_dependency_can_take_the_turn_before_a_predicted_commit() {
    let p = train();
    let (mut a, mut b, mut c) = (p.agent("First"), p.agent("Second"), p.agent("Third"));
    write(&mut a, "one");
    write(&mut b, "two");
    write(&mut c, "three");
    b.bash("cfork land --after first --no-test -m Two");
    let first = a.start(&format!("cfork land -m One --test '{}'", test(&p, "true")));
    started(&p);
    let command = format!(
        "if test -e two; then echo after; else echo before; fi >> {}/../trials",
        p.root.display()
    );
    c.bash_as_agent(&["land", "-m", "Three", "--test", &command]);
    wait_for(|| p.exists("../trials"), LONG);
    go(&p);
    assert!(a.finish(first).contains("Landed first"));
    history(&p, "Three\nTwo\nOne\nbase\n");
    assert_eq!(p.file("../trials"), "before\nafter\n");
}

#[test]
fn restarting_with_a_prediction_does_not_publish_it_or_lose_the_request() {
    let p = train();
    let (mut a, mut b) = (p.agent("First"), p.agent("Second"));
    write(&mut a, "one");
    write(&mut b, "two");
    let first = a.start(&format!("cfork land -m One --test '{}'", test(&p, "true")));
    started(&p);
    let command = format!(
        "if test -e one; then echo both; else echo alone; fi >> {}/../trials",
        p.root.display()
    );
    b.bash_as_agent(&["land", "-m", "Two", "--test", &command]);
    wait_for(|| p.exists("../trials"), LONG);
    p.restart();
    assert!(a.finish(first).contains("daemon restarted"));
    history(&p, "Two\nbase\n");
    assert_eq!(p.file("../trials"), "both\nalone\n");
}

fn shared_train(command: &str) -> Project {
    let p = project();
    p.git(&["config", "cfork.sharedOverlap", "true"]);
    p.git(&["config", "cfork.checkJobs", "2"]);
    p.git(&["config", "cfork.landTimeout", "20"]);
    p.git(&[
        "config",
        "cfork.sharedCheck",
        &command.replace("ROOT", &p.root.display().to_string()),
    ]);
    p
}

fn status(p: &Project) -> serde_json::Value {
    serde_json::from_str(&p.cfork(&["status", "--json"])).unwrap()
}

#[test]
fn shared_train_pipelines_automatic_retries_and_after_in_two_slots() {
    let p = shared_train(
        r#"
        test -f ROOT/../allow || exit 2
        test -f one && test ! -f later || exit 3
        echo "$TMPDIR" >> ROOT/../dirs
        if test -f three; then
            test -f two && touch ROOT/../third
        elif test -f two; then
            touch ROOT/../second
            until test -f ROOT/../go2; do sleep .02; done
        else
            touch ROOT/../runs
            until test -f ROOT/../go; do sleep .02; done
        fi
    "#,
    );
    let temp = p.root.with_file_name("temp");
    std::fs::create_dir(&temp).unwrap();
    p.git(&["config", "cfork.checkTmpdir", temp.to_str().unwrap()]);
    if cfg!(feature = "relay") {
        let cmd = p.git(&["config", "cfork.sharedCheck"]);
        p.git(&[
            "config",
            "cfork.sharedCheck",
            &format!("test ! -w {}/README || exit 4; {cmd}", p.root.display()),
        ]);
    }
    let (mut a, mut b, mut c) = (p.agent("First"), p.agent("Second"), p.agent("Third"));
    write(&mut a, "one");
    write(&mut b, "two");
    write(&mut c, "three");
    for agent in [&a, &b, &c] {
        assert!(agent.bash("cfork check --shared").contains("FAILED"));
    }
    p.put("../allow", "");
    let first = a.start("cfork land -m One");
    started(&p);
    assert!(b.bash("cfork land -m Two").contains("queued"));
    wait_for(|| p.exists("../second"), LONG);
    assert!(c.bash("cfork land --after second -m Three").contains("as soon as"));
    write(&mut c, "later");
    let live = status(&p);
    assert_eq!(live["testing_ahead"], "second");
    assert_eq!(live["checks"].as_array().unwrap().len(), 2);
    assert!(!p.exists("../third"));
    go(&p);
    assert!(a.finish(first).contains("Landed first"));
    wait_for(|| p.exists("../third"), LONG);
    assert_eq!(p.git(&["log", "--format=%s"]), "One\nbase\n");
    assert_eq!(status(&p)["testing_ahead"], "third");
    p.put("../go2", "");
    history(&p, "Three\nTwo\nOne\nbase\n");
    assert_eq!(p.git(&["status", "--short"]), "?? later\n");
    let dirs = p.file("../dirs");
    assert_eq!(dirs.lines().collect::<std::collections::BTreeSet<_>>().len(), 3);
    for path in dirs.lines().map(std::path::Path::new) {
        assert_eq!(path.parent(), Some(temp.as_path()));
        assert!(!path.exists());
    }
    let report: serde_json::Value = serde_json::from_str(&p.cfork(&["report", "--json"])).unwrap();
    let rows = report["checks"].as_array().unwrap();
    assert_eq!(rows.len(), 6, "{rows:?}");
    for (who, rev) in [("first", "HEAD~2"), ("second", "HEAD~1"), ("third", "HEAD")] {
        let row = rows.iter().find(|r| r["by"] == who && r["view"] == "land").unwrap();
        assert_eq!(row["ahead"], who != "first");
        assert_eq!(row["exit"], 0);
        assert_eq!(row["tree"], p.git(&["rev-parse", &format!("{rev}^{{tree}}")]).trim());
        assert_eq!(row["head"], p.git(&["rev-parse", &format!("{rev}^")]).trim());
    }
}

#[test]
fn shared_train_releases_a_failed_prerequisite_without_dropping_the_follower() {
    let p = shared_train(
        "if test -f two; then echo run >> ROOT/../trials; test -f one; else touch ROOT/../runs; until test -f ROOT/../go; do sleep .02; done; test -f ROOT/../fixed; fi",
    );
    let (mut a, mut b) = (p.agent("First"), p.agent("Second"));
    write(&mut a, "one");
    write(&mut b, "two");
    let first = a.start("cfork land --shared -m One");
    started(&p);
    assert!(b.bash("cfork land --after first --shared -m Two").contains("as soon as"));
    wait_for(|| p.exists("../trials"), LONG);
    go(&p);
    assert!(a.finish(first).contains("not landed"));
    wait_for(|| status(&p)["testing_ahead"].is_null(), LONG);
    assert_eq!(p.git(&["log", "--format=%s"]), "base\n");
    assert!(status(&p)["branches"].as_array().unwrap().iter().any(|b| b["lands_after"] == "first"));
    p.put("../fixed", "");
    assert!(a.bash("cfork land --shared -m One").contains("Landed first"));
    history(&p, "Two\nOne\nbase\n");
    assert_eq!(p.file("../trials"), "run\nrun\n");
}

#[test]
fn shared_train_never_extends_permission_to_custom_tests_or_overrides_an_opt_out() {
    for mode in ["custom", "serial", "one-slot", "disabled"] {
        let p = shared_train(
            "if test -f two; then touch ROOT/../second; else touch ROOT/../runs; until test -f ROOT/../go; do sleep .02; done; fi",
        );
        match mode {
            "serial" => {
                p.git(&["config", "cfork.mergeTrain", "false"]);
            }
            "one-slot" => {
                p.git(&["config", "cfork.checkJobs", "1"]);
            }
            "disabled" => {
                p.git(&["config", "cfork.sharedOverlap", "false"]);
            }
            _ => {}
        }
        let (mut a, mut b) = (p.agent("First"), p.agent("Second"));
        write(&mut a, "one");
        write(&mut b, "two");
        let first = a.start("cfork land --shared -m One");
        started(&p);
        let said = if mode == "custom" {
            b.bash(&format!("cfork land --test 'touch {}/../second' -m Two", p.root.display()))
        } else {
            b.bash("cfork land --shared -m Two")
        };
        assert!(said.contains("queued"), "{said}");
        assert!(status(&p)["testing_ahead"].is_null());
        assert!(!p.exists("../second"));
        go(&p);
        assert!(a.finish(first).contains("Landed first"));
        history(&p, "Two\nOne\nbase\n");
        assert!(p.exists("../second"));
    }
}

#[test]
fn shared_train_rechecks_configuration_after_an_early_pass() {
    let p = shared_train(
        "if test -f two; then touch ROOT/../second; else touch ROOT/../runs; until test -f ROOT/../go; do sleep .02; done; fi",
    );
    p.git(&["config", "cfork.mergeTrain", "true"]);
    let (mut a, mut b) = (p.agent("First"), p.agent("Second"));
    write(&mut a, "one");
    write(&mut b, "two");
    let first = a.start(&format!("cfork land --test '{}' -m One", test(&p, "true")));
    started(&p);
    assert!(b.bash("cfork land --shared -m Two").contains("queued"));
    wait_for(|| p.exists("../second") && status(&p)["checks"].as_array().unwrap().len() == 1, LONG);
    p.git(&["config", "cfork.sharedCheck", "exit 7"]);
    go(&p);
    assert!(a.finish(first).contains("Landed first"));
    wait_for(
        || status(&p)["queued"] == serde_json::json!([]) && status(&p)["testing"].is_null(),
        LONG,
    );
    assert_eq!(p.git(&["log", "--format=%s"]), "One\nbase\n");
    assert!(b.bash("true").contains("cfork.sharedCheck changed"));
}
