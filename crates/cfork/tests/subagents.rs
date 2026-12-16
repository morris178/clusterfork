//! Agents that other agents start: each is an agent of its own.

mod harness;

use harness::{Agent, Project};
use serde_json::json;

const TEXT: &str = "one\ntwo\nthree\nfour\nfive\nsix\nseven\neight\nnine\n";

fn wait_then(command: &str) -> String {
    format!("until [ -e ../go ]; do sleep 0.02; done; {command}")
}

fn go(p: &Project) {
    std::fs::write(p.root.join("../go"), "").unwrap();
}

/// What a person is told, as "who: what".
fn messages(p: &Project) -> Vec<String> {
    let status = p.cfork(&["status"]);
    let all = status.lines().filter_map(|l| l.strip_prefix("message from "));
    let mut all: Vec<String> = all
        .map(|l| {
            let (who, rest) = l.split_once(", ").unwrap();
            format!("{who}: {}", rest.split_once(": ").unwrap().1)
        })
        .collect();
    all.sort();
    all
}

#[test]
fn every_command_knows_its_agent() {
    let p = Project::new(&[("a.txt", TEXT)]);
    let main = p.agent("build the shop page");
    let (one, two) = (main.subagent("general-purpose"), main.subagent("general-purpose"));
    // All four have started before the first one comes to its command.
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
    assert_eq!(
        messages(&p),
        [
            "build-shop-page/helper-2: from two",
            "build-shop-page/helper: from one",
            "build-shop-page: from main"
        ]
    );
}

#[test]
fn the_same_command_of_two_subagents() {
    let p = Project::new(&[("a.txt", TEXT)]);
    let main = p.agent("build the shop page");
    let (one, two) = (main.subagent("general-purpose"), main.subagent("general-purpose"));
    // The text is the same to the letter, and one of them comes from a here document.
    let same = wait_then("cat >/dev/null <<E\nx\nE\ncfork tell human hello");
    let runs = [(&one, one.start(&same)), (&two, two.start(&same))];
    go(&p);
    for (agent, run) in runs {
        agent.finish(run);
    }
    assert_eq!(messages(&p), ["build-shop-page/helper-2: hello", "build-shop-page/helper: hello"]);
}

#[test]
fn a_script_that_calls_cfork() {
    let p = Project::new(&[("say.sh", "cfork tell human \"$1\"\n")]);
    let main = p.agent("build the shop page");
    let (one, two) = (main.subagent("general-purpose"), main.subagent("general-purpose"));
    let runs = [
        (&one, one.start(&wait_then("sh say.sh one"))),
        (&main, main.start(&wait_then("sh say.sh main"))),
        (&two, two.start(&wait_then("sh say.sh two"))),
    ];
    go(&p);
    for (agent, run) in runs {
        agent.finish(run);
    }
    assert_eq!(
        messages(&p),
        ["build-shop-page/helper-2: two", "build-shop-page/helper: one", "build-shop-page: main"]
    );
}

fn stops(agent: &Agent, again: bool) -> String {
    let out = agent.hook("SubagentStop", json!({ "stop_hook_active": again }));
    out["reason"].as_str().unwrap_or_default().to_string()
}

#[test]
fn a_message_for_a_subagent_that_has_finished() {
    let p = Project::new(&[("a.txt", TEXT)]);
    let main = p.agent("build the shop page");
    let other = p.agent("write the release notes");
    let one = main.subagent("general-purpose");
    one.bash("true");
    assert_eq!(stops(&one, false), "");
    let said = other.bash("cfork tell build-shop-page/helper 'the price is in cents'");
    assert!(said.contains("build-shop-page/helper has finished"), "{said}");
    let heard = main.bash("true");
    assert!(
        heard.contains(
            "message from write-release-notes for build-shop-page/helper: the price is in cents"
        ),
        "{heard}"
    );
}

#[test]
fn a_subagent_hears_a_message_before_it_ends() {
    let p = Project::new(&[("a.txt", TEXT)]);
    let main = p.agent("build the shop page");
    let one = main.subagent("general-purpose");
    one.bash("true");
    main.bash("cfork tell build-shop-page/helper 'use cents'");
    let held = stops(&one, false);
    assert!(held.contains("message from build-shop-page: use cents"), "{held}");
    // Whoever started it gets its last message only.
    assert!(held.contains("report"), "{held}");
    assert_eq!(stops(&one, true), "");
    assert_eq!(main.bash("true"), "");
}
