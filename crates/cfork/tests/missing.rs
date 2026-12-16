//! What a failed check says about names that are missing and are in others' work.

mod harness;

use harness::{Agent, Project};
use serde_json::json;

fn end(agent: &Agent) {
    agent.hook("SubagentStop", json!({ "stop_hook_active": false }));
}

fn has(said: &str, all: &[&str]) {
    assert!(all.iter().all(|one| said.contains(one)), "{all:?} in: {said}");
}

/// With a real program, and the command it names works.
#[test]
fn what_somebody_is_still_working_on() {
    let p = Project::new(&[("src/cart.py", "import sys\n")]);
    let main = p.agent("build the shop page");
    let (mut one, mut two) = (main.subagent("general-purpose"), main.subagent("general-purpose"));
    one.write("src/tax.py", "def tax():\n    return 43\n");
    one.write("src/rate.py", "def rate():\n    return 1\n");
    two.write("src/cart.py", "import sys\nfrom tax import tax\n\nprint(\"sum\", tax() - 1)\n");
    let runs = p.root.parent().unwrap().join("runs");
    let command = format!("echo run >> {}; python3 src/cart.py", runs.display());
    let said = two.bash(&format!("cfork check --mine -- '{command}'"));
    has(&said, &["missing there, but in uncommitted work of others that was left out:"]);
    has(&said, &["`tax`: src/tax.py of build-shop-page/helper, who is still at work"]);
    let again = format!("cfork check --mine --with src/tax.py -- '{command}'");
    has(&said, &[&format!("With that: `{again}`")]);
    assert!(!said.contains("rate.py"), "{said}");
    // It may do more than look, so that is for whoever asked.
    assert_eq!(std::fs::read_to_string(&runs).unwrap(), "run\n");
    let said = two.bash(&again);
    has(&said, &["with what you asked for: src/tax.py", "sum 42"]);
    assert!(!said.contains("missing"), "{said}");
    // By whose it is, then all of it.
    let said =
        two.bash("cfork check --with build-shop-page/helper -- 'ls src; python3 src/cart.py'");
    has(&said, &["rate.py", "sum 42"]);
    let said = two.fails(&["check", "--with", "src/nothing.py", "--", "true"]);
    has(&said, &["no uncommitted work in src/nothing.py"]);
    two.fails(&["check", "merged", "--with", "src/tax.py", "--", "true"]);
    p.sound();
}

/// What nobody can tell from the code: the name is put together when it runs.
#[test]
fn what_was_finished_and_not_found_before() {
    let p = Project::new(&[("src/cart.py", "import sys\n")]);
    let main = p.agent("build the shop page");
    let (mut one, mut two) = (main.subagent("general-purpose"), main.subagent("general-purpose"));
    one.write("src/tax.py", "def tax():\n    return 43\n");
    end(&one);
    two.write(
        "src/cart.py",
        "import sys\n\nprint(\"sum\", __import__(\"ta\" + \"x\").tax() - 1)\n",
    );
    let said = two.bash("cfork check --mine -- python3 src/cart.py");
    has(&said, &["`tax`: src/tax.py of build-shop-page/helper, who has finished"]);
    has(&two.bash("cfork check --mine --with src/tax.py -- python3 src/cart.py"), &["sum 42"]);
}

/// As the compilers say it. Of two that have the name it is the one that the place leads to.
#[test]
fn what_compilers_say() {
    let p = Project::new(&[
        ("go.mod", "module example.com/shop\n"),
        ("main.go", "package main\n"),
        ("Cargo.toml", "[package]\nname = \"shop\"\n"),
        ("src/lib.rs", "mod page;\n"),
        ("src/page.rs", "\n"),
        ("web/cart.ts", "export interface Cart {\n  id: number;\n}\n"),
        ("web/page.ts", "export {};\n"),
    ]);
    let main = p.agent("build the shop page");
    let (mut one, mut two) = (main.subagent("general-purpose"), main.subagent("general-purpose"));
    one.write("cash/sum.go", "package cash\n\nconst (\n\tRate = 1\n)\n");
    one.write("old/sum.go", "package old\n\nconst (\n\tRate = 1\n)\n");
    one.write("src/tax.rs", "pub fn tax() {}\n");
    one.write("src/lib.rs", "mod page;\nmod tax;\n");
    one.write("web/cart.ts", "export interface Cart {\n  id: number;\n  sumOf: number;\n}\n");
    one.write("web/parts/list.ts", "export default {};\n");
    two.write("main.go", "package main\n\nimport \"example.com/shop/cash\"\n\nvar a = cash.Rate\n");
    two.write("src/page.rs", "use crate::tax::tax;\n");
    two.write("web/page.ts", "import { Cart } from \"./cart\";\nimport list from \"./parts/list\";\n\nconst a = (b: Cart) => b.sumOf;\n");
    let check = |text: &str| two.bash(&format!("cfork check --mine -- 'echo \"{text}\"; exit 1'"));
    for (text, want) in [
        ("./main.go:5:14: undefined: cash.Rate", "`Rate`: cash/sum.go of"),
        ("main.go:3:8: package example.com/shop/cash is not in std", "`cash`: cash/sum.go of"),
        (
            "error[E0432]: unresolved import \\`crate::tax\\`\n --> src/page.rs:1:12",
            "`tax`: src/tax.rs of",
        ),
        (
            "web/page.ts(4,27): error TS2339: Property \\'sumOf\\' does not exist on type \\'Cart\\'.",
            "`sumOf`: web/cart.ts of",
        ),
        (
            "web/page.ts(2,18): error TS2307: Cannot find module \\'./parts/list\\' or its",
            "`list`: web/parts/list.ts of",
        ),
    ] {
        let said = check(&text.replace("\\'", "'\"'\"'"));
        has(&said, &[want]);
        assert!(!said.contains("old/sum.go"), "{said}");
    }
    let said = check("web/page.ts(4,1): error TS2304: Cannot find name nobody.");
    assert!(!said.contains("missing there"), "{said}");
}
