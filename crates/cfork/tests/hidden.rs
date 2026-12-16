//! Commits and checks of work that uses what somebody took out of the folder.

mod harness;

use harness::{Agent, Project, wait_for};
use std::time::Duration;

const LONG: Duration = Duration::from_secs(60);
const TOTAL: &str = "def total(items):\n    return 0\n";
const CART: &str = "from price import total\n\nprint(total([]))\n";

fn stand() -> Project {
    Project::new(&[("src/shop.py", "open = 1\n")])
}

fn head(p: &Project) -> String {
    p.git(&["log", "-1", "--format=%s"]).trim().into()
}

fn has(said: &str, all: &[&str]) {
    all.iter().for_each(|one| assert!(said.contains(one), "{one:?} is not in: {said}"));
}

fn lacks(said: &str, all: &[&str]) {
    all.iter().for_each(|one| assert!(!said.contains(one), "{one:?} is in: {said}"));
}

/// The commands that a message names, in its order.
fn commands(said: &str) -> Vec<String> {
    let all = said.split('`').skip(1).step_by(2).filter(|c| c.starts_with("cfork "));
    all.map(String::from).collect()
}

/// As a person types them.
fn run(p: &Project, command: &str) -> String {
    let out = p.command("sh").args(["-c", command]).output().unwrap();
    let text = String::from_utf8_lossy(&[out.stdout, out.stderr].concat()).to_string();
    assert!(out.status.success(), "{command}: {text}");
    text
}

/// What an agent hears until something comes.
fn hears(agent: &Agent, what: &str) -> String {
    let mut said = String::new();
    let mut heard = || {
        said += &agent.bash("true");
        said.contains(what)
    };
    wait_for(&mut heard, LONG);
    said
}

/// It landed without a word, and the commit was broken.
#[test]
fn a_hidden_branch_that_is_used() {
    let p = stand();
    let (mut a, mut b) = (p.agent("First"), p.agent("Second"));
    b.write("src/price.py", TOTAL);
    a.write("src/cart.py", CART);
    p.cfork(&["hide", "second"]);
    let line = "\n  src/price.py of second (`total`), hidden by ";
    // It is the person who has hidden it, so no agent is sent to put it back.
    let said = a.fails(&["land", "-m", "Cart"]);
    has(&said, &["not landed: it uses what is hidden", line, "add `--lacking`"]);
    has(&said, &["hana, the person here, hid second", "for hana to decide: ask, and don't run"]);
    lacks(&said, &["--after", "Put it back", "--all", "subagents"]);
    let dry = a.bash_as_agent(&["land", "--dry-run"]);
    has(&dry, &["would commit 1 file", "it would not land", line, "for hana to decide"]);
    assert_eq!(dry.matches("price.py").count(), 1, "once is enough: {dry}");
    for which in ["--mine", "merged"] {
        let said = a.bash(&format!("cfork check {which} -- true 2>&1"));
        has(
            &said,
            &["without what it uses and is hidden: src/price.py of second (`total`), hidden"],
        );
    }
    assert_eq!(head(&p), "base");
    // Whoever may do it gets commands that lead all the way.
    let said = p.fails(&["land", "first", "-m", "Cart"]);
    has(&said, &[line, "hidden by you\n"]);
    let all = commands(&said);
    assert_eq!(all, ["cfork unhide second", "cfork land first --after second --message Cart"]);
    all.iter().for_each(|c| _ = run(&p, c));
    b.bash_as_agent(&["land", "-m", "Price"]);
    wait_for(|| head(&p) == "Cart", LONG);
    p.sound();
}

#[test]
fn a_commit_without_what_is_hidden() {
    let p = stand();
    let (mut a, mut b) = (p.agent("First"), p.agent("Second"));
    b.write("src/price.py", TOTAL);
    a.write("src/cart.py", CART);
    p.cfork(&["hide", "second"]);
    let said = a.bash_as_agent(&["land", "-m", "Cart", "--lacking"]);
    has(
        &said,
        &["Landed first as", "as it is hidden: src/price.py of second (`total`), hidden by"],
    );
    assert_eq!(head(&p), "Cart");
    // Nothing that has nothing to do with it is stopped.
    a.write("src/other.py", "other = 1\n");
    let said = a.bash_as_agent(&["land", "-m", "Other"]);
    lacks(&said, &["hidden", "price"]);
    p.sound();
}

/// An agent that hid something itself needs to ask nobody.
#[test]
fn whoever_hid_it_may_put_it_back() {
    let p = stand();
    let (mut a, mut b, c) = (p.agent("First"), p.agent("Second"), p.agent("Third"));
    b.write("src/price.py", TOTAL);
    a.write("src/cart.py", CART);
    b.hook("SessionEnd", serde_json::json!({}));
    a.bash("cfork hide second");
    let said = c.fails(&["land", "first"]);
    has(&said, &["hidden by first", "for first to decide: `cfork tell first \"...\"`"]);
    lacks(&said, &["unhide", "--after"]);
    c.bash("cfork tell first \"May second come back?\"");
    assert!(a.bash("true").contains("May second come back?"));
    let said = a.fails(&["land", "-m", "Cart"]);
    has(&said, &["hidden by you", "second is gone"]);
    let all = commands(&said);
    assert_eq!(all, ["cfork unhide second", "cfork land second"]);
    all.iter().for_each(|c| _ = a.bash(c));
    a.bash_as_agent(&["land", "-m", "Cart"]);
    assert_eq!(head(&p), "Cart");
    p.sound();
}

/// One edit of its own, without which the rest of it does not work.
#[test]
fn a_single_edit_that_is_hidden() {
    let p = stand();
    let mut a = p.agent("First");
    a.write("src/price.py", TOTAL);
    a.write("src/cart.py", CART);
    p.cfork(&["hide", "e1"]);
    has(&a.fails(&["land"]), &["src/price.py of first (`total`), hidden by hana", "hid e1", "ask"]);
    // What the commit doesn't have, a check of it doesn't have either.
    let said = a.bash("cfork check --mine -- test ! -e src/price.py 2>&1 && echo fine");
    has(&said, &["is hidden: src/price.py of first (`total`)", "fine"]);
    let said = p.fails(&["land", "first", "-m", "Cart it's"]);
    let all = commands(&said);
    assert_eq!(all, ["cfork unhide e1", "cfork land first --message 'Cart it'\\''s'"]);
    all.iter().for_each(|c| _ = run(&p, c));
    assert_eq!(head(&p), "Cart it's");
    assert_eq!(p.git(&["status", "--short"]), "");
    p.sound();
}

/// It was not hidden itself, but stands on lines that were.
#[test]
fn what_fell_out_with_something_hidden() {
    let p = stand();
    let (mut a, mut b, mut c) = (p.agent("First"), p.agent("Second"), p.agent("Third"));
    b.write("src/price.py", "def rate():\n    return 1\n");
    c.read("src/price.py");
    c.edit("src/price.py", "    return 1\n", &format!("    return 1\n\n\n{TOTAL}"));
    a.write("src/cart.py", CART);
    p.cfork(&["hide", "e1", "--yes"]);
    assert!(!p.exists("src/price.py"));
    let said = p.fails(&["land", "first", "-m", "Cart"]);
    has(&said, &["src/price.py of third (`total`), hidden by you"]);
    lacks(&said, &["The rest"]);
    let all = commands(&said);
    assert_eq!(all, ["cfork unhide e1", "cfork land first --after third --message Cart"]);
    all.iter().for_each(|c| _ = run(&p, c));
    c.bash_as_agent(&["land", "-m", "Price"]);
    wait_for(|| head(&p) == "Cart", LONG);
    p.sound();
}

/// Others are not supposed to see it. They hear where a name is that they use themselves, what
/// `cfork status` says anyway, and nothing of what else is in there.
#[test]
fn a_private_attempt() {
    let p = stand();
    let (mut a, b) = (p.agent("First"), p.agent("Second"));
    b.bash_as_agent(&["try", "--hidden", "bold"]);
    let text = format!("{TOTAL}\n\ndef secret():\n    pass\n");
    std::fs::write(views(&p).join("bold/src/price.py"), text).unwrap();
    b.bash("true");
    wait_for(|| p.cfork(&["status"]).contains("src/price.py"), LONG);
    a.write("src/cart.py", CART);
    let said = a.fails(&["land", "-m", "Cart"]);
    has(&said, &["src/price.py of bold (`total`), a private attempt\n", "not for others to use"]);
    has(&said, &["for bold to decide: `cfork tell bold \"...\"`"]);
    lacks(&said, &["secret", "unhide", "--after"]);
    a.bash("cfork tell bold \"May I have total?\"");
    assert!(b.bash("true").contains("May I have total?"));
    // The one whose attempt it is needs to ask nobody.
    let said = b.fails(&["land", "first", "-m", "Cart"]);
    let all = commands(&said);
    assert_eq!(all, ["cfork unhide bold", "cfork land first --after bold --message Cart"]);
    all.iter().for_each(|c| _ = b.bash(c));
    b.bash("cfork land bold -m Price");
    wait_for(|| head(&p) == "Cart", LONG);
    p.sound();
}

fn views(p: &Project) -> std::path::PathBuf {
    let said = p.cfork(&["status"]);
    let dir = said.split("works in ").nth(1).expect("a private copy").split([';', ')']).next();
    std::path::Path::new(dir.unwrap()).parent().unwrap().into()
}

/// Nobody can mean a method that they have never seen: the name is enough for a word, not to stop.
#[test]
fn a_method_in_a_private_attempt_stops_nobody() {
    let p = Project::new(&[("src/cart.py", "class Cart:\n    pass\n")]);
    let (mut a, b) = (p.agent("First"), p.agent("Second"));
    b.bash_as_agent(&["try", "--hidden", "bold"]);
    let text = "class Cart:\n    def refreshing(self):\n        pass\n";
    std::fs::write(views(&p).join("bold/src/cart.py"), text).unwrap();
    b.bash("true");
    wait_for(|| p.cfork(&["status"]).contains("src/cart.py"), LONG);
    a.write("src/page.py", "from cart import Cart\n\n\ndef show(page):\n    page.refreshing()\n");
    let said = a.bash_as_agent(&["land", "-m", "Page"]);
    has(&said, &["Landed first as"]);
    assert_eq!(head(&p), "Page");
}

#[test]
fn an_agent_that_is_hidden_itself() {
    let p = stand();
    let mut a = p.agent("First");
    a.write("src/price.py", TOTAL);
    p.cfork(&["hide", "first"]);
    let said = a.fails(&["land", "-m", "Price"]);
    has(&said, &["first is not in the folder, hidden by hana", "for hana to decide: ask"]);
    has(&p.fails(&["land", "first", "--lacking"]), &["first is not in the folder"]);
    let said = p.fails(&["land", "first", "-m", "Price"]);
    let all = commands(&said);
    assert_eq!(all, ["cfork unhide first", "cfork land first --message Price"]);
    all.iter().for_each(|c| _ = run(&p, c));
    assert_eq!(head(&p), "Price");
    // One that went off by itself comes back by itself.
    a.bash("cfork try --hidden bold");
    std::fs::write(views(&p).join("bold/src/tax.py"), "tax = 1\n").unwrap();
    wait_for(|| p.cfork(&["status"]).contains("src/tax.py"), LONG);
    let said = a.fails(&["land", "-m", "Tax"]);
    let all = commands(&said);
    assert_eq!(all, ["cfork unhide bold", "cfork land bold --message Tax"]);
    all.iter().for_each(|c| _ = a.bash(c));
    assert_eq!(head(&p), "Tax");
    p.sound();
}

#[test]
fn everybodys_work_without_what_is_hidden() {
    let p = stand();
    let (mut a, mut b) = (p.agent("First"), p.agent("Second"));
    b.write("src/price.py", TOTAL);
    a.write("src/cart.py", CART);
    b.stop();
    p.cfork(&["hide", "second"]);
    let said = a.fails(&["land", "--all", "-m", "All"]);
    has(&said, &["it uses what is hidden", "src/price.py of second (`total`)", "don't run"]);
    let said = p.fails(&["land", "--all", "--unfinished", "-m", "All"]);
    let all = commands(&said);
    assert_eq!(all, ["cfork unhide second", "cfork land --all --unfinished --message All"]);
    all.iter().for_each(|c| _ = run(&p, c));
    assert_eq!(head(&p), "All");
    assert_eq!(p.git(&["status", "--short"]), "");
    // Left out in another way it is missing just the same.
    b.write("src/tax.py", "def tax():\n    return 1\n");
    a.write("src/page.py", "from tax import tax\n\nprint(tax())\n");
    let land = ["land", "--all", "--unfinished", "--without", "src/tax.py"];
    has(&p.fails(&land), &["src/tax.py of second (`tax`)", "was left out: take that along"]);
    p.sound();
}

/// Between the beginning of a landing and its end its test runs, and that may take long.
#[test]
fn hidden_while_the_test_runs() {
    let p = stand();
    let mut a = p.agent("First");
    a.write("src/price.py", TOTAL);
    a.write("src/other.py", "other = 1\n");
    let (runs, go) = (p.root.with_file_name("runs"), p.root.with_file_name("go"));
    let test = format!(
        "echo run >> {}; until test -e {}; do sleep 0.05; done",
        runs.display(),
        go.display()
    );
    let landing = a.start(&format!("cfork land first -m Work --test '{test}'"));
    wait_for(|| runs.exists(), LONG);
    p.cfork(&["hide", "e1"]);
    std::fs::write(&go, "").unwrap();
    let said = a.finish(landing);
    has(&said, &["something in it was hidden meanwhile", "Landed first", "as hidden"]);
    assert_eq!(std::fs::read_to_string(&runs).unwrap(), "run\nrun\n", "tested as it is committed");
    assert_eq!(p.git(&["show", "--format=", "--name-only", "HEAD"]), "src/other.py\n");
    // Now everything, and then nothing is committed.
    p.cfork(&["unhide", "e1"]);
    for file in [&runs, &go] {
        std::fs::remove_file(file).unwrap();
    }
    let landing = a.start(&format!("cfork land first -m More --test '{test}' || true"));
    wait_for(|| runs.exists(), LONG);
    p.cfork(&["hide", "first"]);
    std::fs::write(&go, "").unwrap();
    has(&a.finish(landing), &["first is not in the folder, hidden by hana"]);
    assert_eq!(head(&p), "Work");
    p.sound();
}

#[test]
fn hidden_while_a_landing_waits() {
    let p = stand();
    let (mut a, mut b, mut c) = (p.agent("First"), p.agent("Second"), p.agent("Third"));
    b.write("src/price.py", TOTAL);
    a.write("src/cart.py", CART);
    a.bash_as_agent(&["land", "--after", "second", "-m", "Cart"]);
    p.cfork(&["hide", "second"]);
    let said = hears(&a, "no longer in the folder");
    has(&said, &["hidden by hana", "for hana to decide", "`cfork land first --cancel`"]);
    // Nobody can start to wait for that either.
    c.write("src/page.py", CART);
    let said = p.fails(&["land", "third", "--after", "second", "-m", "Page"]);
    let all = commands(&said);
    assert_eq!(all, ["cfork unhide second", "cfork land third --after second --message Page"]);
    run(&p, &all[0]);
    p.cfork(&["land", "second", "-m", "Price"]);
    wait_for(|| head(&p) == "Cart", LONG);
    // What it uses of a third goes while it waits.
    c.write("src/rate.py", "def rate():\n    return 1\n");
    b.write("src/more.py", "more = 1\n");
    a.write("src/sum.py", "from rate import rate\n\nprint(rate())\n");
    a.bash_as_agent(&["land", "--after", "second", "-m", "Sum"]);
    p.cfork(&["hide", "third"]);
    p.cfork(&["land", "second", "-m", "More"]);
    let said = hears(&a, "could not land after it");
    has(&said, &["src/rate.py of third (`rate`), hidden by hana", "for hana to decide"]);
    assert_eq!(head(&p), "More");
    p.sound();
}

/// A command says what it didn't find, and that is in hidden work.
#[test]
fn a_name_that_is_missing_is_hidden() {
    let p = stand();
    let (mut a, mut b) = (p.agent("First"), p.agent("Second"));
    b.write("src/price.py", TOTAL);
    a.write("src/cart.py", "import importlib\n\nprint(importlib)\n");
    p.cfork(&["hide", "second"]);
    let fails = "echo undefined: total; exit 1";
    for which in ["--mine", "merged"] {
        let said = a.bash(&format!("cfork check {which} -- '{fails}' 2>&1 || true"));
        has(&said, &["missing there, but in hidden work:\n  src/price.py of second (`total`)"]);
        has(&said, &["hidden by hana", "for hana to decide"]);
    }
    let said = a.fails(&["land", "--test", fails]);
    has(&said, &["missing there, but in hidden work:\n  src/price.py of second (`total`)"]);
}

/// One of a group is hidden: what is left out is named, and what the rest uses of it stops.
#[test]
fn a_hidden_one_of_a_group() {
    let p = stand();
    let mut main = p.agent("First");
    let mut one = main.subagent("Worker");
    one.write("src/price.py", TOTAL);
    one.hook("SubagentStop", serde_json::json!({ "stop_hook_active": false }));
    main.write("src/shop.py", "open = 2\n");
    p.cfork(&["hide", "first/worker"]);
    let said = main.bash_as_agent(&["land", "--with-subagents", "-m", "Shop"]);
    has(&said, &["Landed first as", "as hidden:\n  src/price.py"]);
    main.write("src/cart.py", CART);
    main.stop();
    let said = p.fails(&["land", "first", "--with-subagents", "-m", "Cart"]);
    has(&said, &["src/price.py of first/worker (`total`), hidden by you"]);
    let all = commands(&said);
    let land = "cfork land first --with-subagents --message Cart";
    assert_eq!(all, ["cfork unhide first/worker", land]);
    all.iter().for_each(|c| _ = run(&p, c));
    assert_eq!(p.git(&["status", "--short"]), "");
    p.sound();
}

/// Neither has a line of its own that one could find.
#[test]
fn a_hidden_file_without_lines() {
    let p = Project::new(&[("src/old.py", TOTAL)]);
    let (mut a, b) = (p.agent("First"), p.agent("Second"));
    b.bash("git mv src/old.py src/price.py");
    a.write("src/cart.py", CART);
    p.cfork(&["hide", "second"]);
    assert!(p.exists("src/old.py") && !p.exists("src/price.py"));
    let said = a.fails(&["land"]);
    has(&said, &["it uses what is hidden", "\n  src/price.py of second, hidden by hana\n"]);
    p.sound();
}
