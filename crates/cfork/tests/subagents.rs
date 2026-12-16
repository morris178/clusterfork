//! Agents that other agents start: each is an agent of its own.

mod harness;

use harness::{Agent, Project, wait_for};
use serde_json::json;
use std::process::Command;
use std::time::Duration;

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

/// The end of a subagent, and what keeps it from that.
fn stops(agent: &Agent, again: bool) -> String {
    let out = agent.hook("SubagentStop", json!({ "stop_hook_active": again }));
    out["reason"].as_str().unwrap_or_default().to_string()
}

fn last(p: &Project, format: &str) -> String {
    p.git(&["log", "-1", &format!("--format={format}")]).trim().into()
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

/// As few words as possible, and only if it has changed something.
#[test]
fn a_subagent_learns_how_to_commit() {
    let p = Project::new(&[("a.txt", TEXT)]);
    let main = p.agent("build the shop page");
    let (mut one, mut two) = (main.subagent("general-purpose"), main.subagent("Explore"));
    assert_eq!(two.read("a.txt"), "");
    one.read("a.txt");
    let said = one.edit("a.txt", "one\n", "ONE\n");
    assert!(said.contains("branch `build-shop-page/helper`"), "{said}");
    assert!(said.contains("`cfork land -m"), "{said}");
    assert!(!one.edit("a.txt", "two\n", "TWO\n").contains("cfork land"), "once is enough");
    assert_eq!(main.bash("true"), "", "whoever started it hears nothing of that");
    let said = one.bash("git commit -am x");
    assert!(said.contains("cfork land build-shop-page/helper"), "{said}");
    let said = one.bash("cfork land -m 'Both numbers'");
    assert!(said.contains("Landed build-shop-page/helper as"), "{said}");
    assert_eq!(last(&p, "%s%n%b"), "Both numbers\nClusterfork-Branch: build-shop-page/helper");
    assert!(p.git(&["status", "--short"]).is_empty());
    p.sound();
}

/// Each commits its own file and its own line of one that they share, all at the same moment,
/// and each with a test that has to see its own work and nobody else's.
#[test]
fn siblings_land_at_the_same_time() {
    let p = Project::new(&[("shared.txt", TEXT)]);
    let main = p.agent("build the shop page");
    let words = ["one", "five", "nine"];
    let mut subs: Vec<Agent> = words.iter().map(|_| main.subagent("general-purpose")).collect();
    for (sub, word) in subs.iter_mut().zip(words) {
        sub.write(&format!("{word}.txt"), word);
        sub.read("shared.txt");
        sub.edit("shared.txt", &format!("{word}\n"), &format!("{word} by {word}\n"));
    }
    let runs: Vec<_> = subs
        .iter()
        .zip(words)
        .map(|(sub, word)| {
            let test = format!(
                "test -e {word}.txt && sleep 0.3 && date +%s%N >> {}/../times",
                p.root.display()
            );
            (sub, sub.start(&wait_then(&format!("cfork land -m 'Land {word}' --test '{test}'"))))
        })
        .collect();
    go(&p);
    for (sub, run) in runs {
        let said = sub.finish(run);
        assert!(
            said.contains("Landed build-shop-page/helper") && said.contains("2 files"),
            "{said}"
        );
    }
    let log = p.git(&["log", "--format=%s %b"]);
    for (word, n) in words.iter().zip(["", "-2", "-3"]) {
        let want = format!("Land {word} Clusterfork-Branch: build-shop-page/helper{n}\n");
        assert!(log.contains(&want), "{want}: {log}");
    }
    assert_eq!(p.file("../times").lines().count(), 3, "nothing is tested a second time");
    assert!(p.git(&["status", "--short"]).is_empty());
    p.sound();
}

#[test]
fn a_group_is_asked_for() {
    let p = Project::new(&[("a.txt", TEXT)]);
    let mut main = p.agent("build the shop page");
    let (mut one, mut two) = (main.subagent("general-purpose"), main.subagent("general-purpose"));
    main.write("main.txt", "main\n");
    one.write("one.txt", "one\n");
    two.write("two.txt", "two\n");
    let said = main.bash("cfork diff");
    assert!(said.contains("main.txt") && !said.contains("one.txt"), "{said}");
    assert!(main.bash("cfork diff --with-subagents").contains("one.txt"));
    assert_eq!(stops(&one, false), "");
    let said = main.bash("cfork land --with-subagents -m All");
    assert!(said.contains("build-shop-page/helper-2: two.txt"), "{said}");
    assert!(!said.contains("helper: one.txt"), "only that one is still at it: {said}");
    assert_eq!(stops(&two, false), "");
    let said = main.bash("cfork land --dry-run");
    assert!(said.contains("would commit 1 file"), "{said}");
    assert!(said.contains("build-shop-page/helper, build-shop-page/helper-2"), "{said}");
    let said = main.bash("cfork land --with-subagents -m All");
    assert!(
        said.contains("3 files, with build-shop-page/helper, build-shop-page/helper-2"),
        "{said}"
    );
    assert_eq!(
        last(&p, "%b"),
        "Clusterfork-Branch: build-shop-page\nClusterfork-Branch: build-shop-page/helper\n\
         Clusterfork-Branch: build-shop-page/helper-2"
    );
    assert!(p.git(&["status", "--short"]).is_empty());
    let said = main.fails(&["land", "-m", "More"]);
    assert!(said.contains("nothing that is not committed"), "{said}");
    p.sound();
}

#[test]
fn one_subagent_can_be_hidden() {
    let p = Project::new(&[("a.txt", TEXT), ("b.txt", TEXT)]);
    let mut main = p.agent("build the shop page");
    let (mut one, mut two) = (main.subagent("general-purpose"), main.subagent("general-purpose"));
    main.write("main.txt", "main\n");
    for (sub, word) in [(&mut one, "one"), (&mut two, "two")] {
        sub.write(&format!("{word}.txt"), word);
        sub.read("a.txt");
        sub.edit("a.txt", &format!("{word}\n"), &format!("{word} changed\n"));
    }
    let said = main.bash("cfork hide helper");
    assert!(said.contains("Hid build-shop-page/helper;"), "{said}");
    assert!(!p.exists("one.txt") && p.exists("two.txt") && p.exists("main.txt"));
    assert_eq!(p.file("a.txt"), TEXT.replace("two\n", "two changed\n"));
    // It goes on in a copy, which has its own work only, and others don't see that.
    let said = one.bash("cat one.txt a.txt; ls");
    assert!(said.contains("one changed") && !said.contains("two changed"), "{said}");
    assert!(!said.contains("two.txt") && !said.contains("main.txt"), "{said}");
    one.bash("echo more > more.txt");
    assert!(!p.exists("more.txt"));
    // Its commands know whose they are there, too, and so does one that hides itself.
    assert!(
        one.bash("cfork status").contains("build-shop-page/helper    3 edits"),
        "{}",
        one.bash("cfork status")
    );
    let said = two.bash("cfork hide mine");
    assert!(said.contains("Hid build-shop-page/helper-2;"), "{said}");
    assert!(!two.bash("ls").contains("one.txt"));
    assert_eq!(p.file("a.txt"), TEXT);
    main.bash("cfork unhide helper && cfork unhide helper-2");
    assert!(p.exists("one.txt") && p.exists("more.txt") && p.exists("two.txt"));
    assert_eq!(
        p.file("a.txt"),
        TEXT.replace("one\n", "one changed\n").replace("two\n", "two changed\n")
    );
    let said = main.bash("cfork hide mine --with-subagents");
    assert!(said.contains("Hid build-shop-page and build-shop-page/helper and"), "{said}");
    assert_eq!(p.file("a.txt"), TEXT);
    assert!(!p.exists("main.txt") && !p.exists("one.txt") && !p.exists("two.txt"));
    main.bash("cfork unhide mine --with-subagents");
    assert!(p.exists("main.txt") && p.exists("one.txt") && p.exists("two.txt"));
    p.sound();
}

/// In a private attempt, whoever started a subagent wants it to go on with that.
#[test]
fn a_subagent_of_a_hidden_agent_works_beside_it() {
    let p = Project::new(&[("a.txt", TEXT)]);
    let mut main = p.agent("build the shop page");
    main.bash("cfork try --hidden");
    main.write("main.txt", "main\n");
    let mut one = main.subagent("general-purpose");
    assert!(one.bash("ls").contains("main.txt"));
    one.write("one.txt", "one\n");
    assert!(main.bash("ls").contains("one.txt") && !p.exists("one.txt"));
    p.sound();
}

/// What it leaves uncommitted is neither lost nor overlooked.
#[test]
fn a_subagent_ends_without_a_commit() {
    let p = Project::new(&[("a.txt", TEXT)]);
    let main = p.agent("build the shop page");
    let (mut one, mut two) = (main.subagent("general-purpose"), main.subagent("general-purpose"));
    one.write("one.txt", "one\n");
    two.write("two.txt", "two\n");
    assert_eq!(stops(&one, false), "", "it is not kept for that");
    let said = main.bash("true");
    assert!(said.contains("No action needed"), "{said}");
    assert!(
        said.contains("build-shop-page/helper finished with uncommitted edits in one.txt"),
        "{said}"
    );
    assert!(said.contains("`cfork land build-shop-page/helper`"), "{said}");
    assert!(said.contains("`cfork land --with-subagents`"), "{said}");
    assert_eq!(main.bash("true"), "", "once is enough");
    let status = p.cfork(&["status"]);
    assert!(status.contains("build-shop-page/helper    1 edit in one.txt  (finished"), "{status}");
    two.bash("cfork land -m Two");
    assert_eq!(stops(&two, false), "");
    assert_eq!(main.bash("true"), "", "that one has nothing left");
    let said = main.bash("cfork land build-shop-page/helper -m 'One, too'");
    assert!(said.contains("Landed build-shop-page/helper as"), "{said}");
    assert!(p.git(&["status", "--short"]).is_empty());
}

#[test]
fn a_subagent_comes_back() {
    let p = Project::new(&[("a.txt", TEXT)]);
    let mut main = p.agent("build the shop page");
    let mut one = main.subagent("general-purpose");
    one.read("a.txt");
    one.edit("a.txt", "one\n", "one changed\n");
    stops(&one, false);
    assert!(main.bash("true").contains("finished with uncommitted"));
    main.read("a.txt");
    main.edit("a.txt", "two\n", "two by main\n");
    // Whoever started it has something more for it. It is on the same branch, and hears what has
    // changed since in what it knows.
    let said = one.bash("true");
    assert!(said.contains("two by main"), "{said}");
    one.edit("a.txt", "nine\n", "nine changed\n");
    let said = p.cfork(&["status"]);
    assert!(said.contains("build-shop-page/helper  2 edits") && said.contains("working"), "{said}");
    assert!(!said.contains("helper-2"), "{said}");
    main.bash("cfork tell helper 'thank you'");
    assert!(one.bash("true").contains("thank you"));
    stops(&one, false);
    assert!(main.bash("true").contains("finished with uncommitted"), "there is something new");
    one.bash("true");
    stops(&one, false);
    assert_eq!(main.bash("true"), "", "and now there is not");
}

/// Two subagents change the same line. One of them has to settle that, and if it is gone,
/// whoever started it.
#[test]
fn siblings_clash() {
    for gone in [false, true] {
        let p = Project::new(&[("a.txt", TEXT)]);
        let main = p.agent("build the shop page");
        let (mut one, mut two) =
            (main.subagent("general-purpose"), main.subagent("general-purpose"));
        one.read("a.txt");
        two.read("a.txt");
        one.edit("a.txt", "five\n", "five by one\n");
        let said = two.edit("a.txt", "five\n", "five by two\n");
        assert!(
            said.contains("clash c") && said.contains("build-shop-page/helper changed"),
            "{said}"
        );
        let id = said.split("clash ").nth(1).unwrap().split(' ').next().unwrap().to_string();
        assert!(p.file("a.txt").contains("five by one"));
        let said = one.fails(&["yield", &id]);
        assert!(said.contains("for build-shop-page/helper-2 to settle"), "{said}");
        if gone {
            // It does not listen.
            stops(&two, true);
            let again = p.agent("look around");
            assert!(again.fails(&["yield", &id]).contains("to settle"));
            main.bash(&format!("cfork yield {id}"));
        } else {
            two.bash(&format!("cfork yield {id}"));
        }
        assert!(!p.cfork(&["status"]).contains("clash"));
        p.sound();
    }
}

#[test]
fn a_subagent_ends_with_a_clash() {
    let p = Project::new(&[("a.txt", TEXT)]);
    let mut main = p.agent("build the shop page");
    let mut other = p.agent("write the notes");
    let mut one = main.subagent("general-purpose");
    other.read("a.txt");
    one.read("a.txt");
    other.edit("a.txt", "five\n", "five by other\n");
    // Its last edit, made in a shell that it does not look at again.
    let call = one.before_edit("a.txt", "five by other\n", "x\n");
    drop(call);
    one.bash("printf 'one\\ntwo\\nthree\\nfour\\nfive by one\\nsix\\nseven\\neight\\nnine\\n' > /dev/null");
    let stale = json!({ "file_path": p.root.join("a.txt"), "old_string": "five\n", "new_string": "five by one\n" });
    let refused = "<tool_use_error>File has been modified since read, either by the user or by a linter. Read it again before attempting to write it.</tool_use_error>";
    let said = one.hook("PostToolBatch", json!({ "tool_calls": [
        { "tool_name": "Edit", "tool_input": stale, "tool_use_id": "toolu_last", "tool_response": refused }
    ]}));
    assert!(said.to_string().contains("clash c"), "{said}");
    stops(&one, false);
    // The other one goes on with the same line, so there is another clash to settle.
    other.bash("cfork tell build-shop-page/helper 'see my five'");
    let said = main.bash("true");
    assert!(said.contains("for build-shop-page/helper: see my five"), "{said}");
    assert!(p.cfork(&["status"]).contains("build-shop-page/helper lost to write-notes"));
    // Whoever started it may settle it with an edit.
    main.read("a.txt");
    main.edit("a.txt", "five by other\n", "five by other and one\n");
    p.sound();
}

/// A name that comes late comes for the whole group.
#[test]
fn a_group_is_renamed_together() {
    let p = Project::new(&[("a.txt", TEXT)]);
    let cli = p.root.join("../t3");
    std::fs::write(&cli, "#!/bin/sh\nsleep 0.5\necho '{\"title\":\"Checkout\",\"thread\":{\"title\":\"Checkout\"}}'\n").unwrap();
    std::fs::set_permissions(&cli, std::os::unix::fs::PermissionsExt::from_mode(0o755)).unwrap();
    let main = p.agent_in_t3("build the shop page", "thread-1", cli.to_str().unwrap());
    let one = main.subagent("general-purpose");
    one.bash("true");
    let renamed = || p.cfork(&["status"]).contains("checkout");
    wait_for(
        || {
            main.bash("true");
            renamed()
        },
        Duration::from_secs(30),
    );
    let status = p.cfork(&["status"]);
    assert!(status.contains("checkout/helper") && !status.contains("build-shop-page"), "{status}");
}

/// A log as 0.1.3 left it, with three agents' work in the middle: subagents were on the branch of
/// the agent that had started them.
fn old(name: &str) -> Project {
    let p = Project::empty();
    let base = p.root.parent().unwrap();
    std::fs::remove_dir_all(&p.root).unwrap();
    let tar = format!("{}/tests/old/{name}.tar.gz", env!("CARGO_MANIFEST_DIR"));
    assert!(
        Command::new("tar").arg("-C").arg(base).args(["-xzf", &tar]).status().unwrap().success()
    );
    // Its hooks call the program that wrote it, which is not here any more.
    let hooks = ".claude/settings.local.json";
    let program = env!("CARGO_BIN_EXE_cfork");
    let text = p.file(hooks).replace("/tmp/cfork-0.1.3/home/bin/cfork", program);
    std::fs::write(p.root.join(hooks), text).unwrap();
    p
}

fn files(p: &Project) -> Vec<(String, String)> {
    let names = p.git(&["ls-files", "--cached", "--others", "--exclude-standard"]);
    names.lines().filter(|n| p.exists(n)).map(|n| (n.into(), p.file(n))).collect()
}

#[test]
fn a_log_of_an_older_version() {
    let p = old("0.1.3");
    let before = files(&p);
    let status = p.cfork(&["status"]);
    assert_eq!(files(&p), before, "nothing in the folder changes");
    let rows: Vec<&str> = status.lines().filter(|l| l.contains(" edit")).map(str::trim).collect();
    let row = |name: &str| {
        let of = |r: &&&str| r.split("  ").next() == Some(name);
        rows.iter().find(of).unwrap_or_else(|| panic!("{name}: {status}")).to_string()
    };
    // Its own edit, and one that either of its subagents may have made.
    assert!(row("build-shop-page").contains("2 edits in a.txt, c.txt"), "{status}");
    assert!(
        row("build-shop-page/helper").contains("3 edits in a.txt, b.txt and 1 more"),
        "{status}"
    );
    assert!(row("build-shop-page/helper-2").contains("2 edits in a.txt, one.txt"), "{status}");
    assert!(row("hana").contains("1 edit in mine.txt"), "{status}");
    assert!(row("write-release-notes").contains("2 edits in b.txt, d.txt"), "{status}");
    assert!(
        status.contains("clash c10  b.txt:5: build-shop-page/helper lost to write-release"),
        "{status}"
    );
    p.sound();
    // The same after another start, and with new edits behind the old ones.
    p.put("mine.txt", "new\n");
    p.restart();
    assert!(p.cfork(&["status"]).contains("build-shop-page/helper-2  2 edits"));
    // Everything can be committed, by whose it is.
    p.cfork(&["yield", "c10"]);
    let said = p.fails(&["land", "build-shop-page/helper-2", "-m", "One"]);
    assert!(said.contains("unclear who made") && said.contains("c.txt"), "{said}");
    let said = p.cfork(&["land", "build-shop-page/helper-2", "--leave", "-m", "One"]);
    assert!(said.contains("2 files"), "{said}");
    let said = p.cfork(&["land", "build-shop-page", "--with-subagents", "-m", "Shop"]);
    assert!(said.contains("Landed build-shop-page as"), "{said}");
    p.cfork(&["land", "write-release-notes", "-m", "Notes"]);
    p.cfork(&["land", "hana", "-m", "Mine"]);
    assert_eq!(p.git(&["status", "--short"]), "");
    assert_eq!(p.file("a.txt"), before.iter().find(|f| f.0 == "a.txt").unwrap().1);
    p.sound();
}

/// The whole group was hidden with its one branch. With branches of their own the subagents'
/// work would be in the folder all at once, so there it stays as it was.
#[test]
fn an_older_log_with_a_hidden_group() {
    let p = old("0.1.3-hidden");
    let before = files(&p);
    let status = p.cfork(&["status"]);
    assert_eq!(files(&p), before, "nothing in the folder changes");
    assert!(
        status.contains("build-shop-page      7 edits") && status.contains("hidden"),
        "{status}"
    );
    p.sound();
    p.restart();
    assert_eq!(files(&p), before);
    p.cfork(&["unhide", "build-shop-page"]);
    assert!(p.file("one.txt").contains("made by one") && p.file("two.txt").contains("made by two"));
    assert!(p.file("a.txt").contains("ten by one and two"));
    p.restart();
    let status = p.cfork(&["status"]);
    assert!(status.contains("7 edits in a.txt, b.txt and 3 more"), "{status}");
    p.sound();
}

/// Claude Code tells the main agent in the form of a prompt that a subagent has ended. The report
/// in it was taken for its task, and would have been the title of its next commit.
#[test]
fn the_report_of_a_subagent_is_not_the_task_of_its_main_agent() {
    let p = Project::new(&[("a.txt", TEXT)]);
    let mut main = p.agent("build the shop page");
    let prompt = "<task-notification>\n<status>completed</status>\n<result>I changed it.\n\n\
                  **Files in the commit**\n- a.txt</result>\n</task-notification>";
    main.hook("UserPromptSubmit", json!({ "prompt": prompt }));
    main.edit("a.txt", "one\n", "ONE\n");
    main.bash("cfork land");
    assert_eq!(p.git(&["log", "-1", "--format=%s"]).trim(), "build the shop page");
}
