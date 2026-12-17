//! Agents that other agents start: each is an agent of its own.

mod harness;

use harness::{Agent, CFORK, Project, Run, wait_for, without_proc};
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

/// Each is told of the end of its command when that comes, whatever the others are at.
fn finish(runs: Vec<(&Agent, Run)>) -> Vec<String> {
    std::thread::scope(|s| {
        let all: Vec<_> = runs.into_iter().map(|(a, run)| s.spawn(move || a.finish(run))).collect();
        all.into_iter().map(|t| t.join().unwrap()).collect()
    })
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

/// The main agent and two subagents, which are told apart by what they say.
fn three(p: &Project) -> [Agent<'_>; 3] {
    let main = p.agent("build the shop page");
    let (one, two) = (main.subagent("general-purpose"), main.subagent("general-purpose"));
    // Each is known by its first call, so that the names are those of `NAMES`.
    one.bash("true");
    two.bash("true");
    [main, one, two]
}

const NAMES: [&str; 3] = ["build-shop-page", "build-shop-page/helper", "build-shop-page/helper-2"];

/// Waits until all have started, so that each has the others' commands beside its own.
const SAY: (&str, &str) =
    ("say.sh", "until [ -e ../go ]; do sleep 0.02; done\ncfork tell human \"$1\" 2>>../errors\n");

/// How a script comes to run `say.sh`, which is the same to the letter for everybody.
const WAYS: &[&str] = &[
    "sh say.sh W",
    "make",
    "make -s say",
    "sh outer.sh",
    "sh deep.sh 20",
    "echo W | xargs -n1 env A=1 sh say.sh",
    "nohup sh say.sh W",
    "bash -c 'sh say.sh W; true'",
    "sh say.sh W & wait",
    "cat <<'E' | sh\nsh say.sh W\nE",
    "X=$(sh say.sh W); echo \"it's $X\"",
];
/// The same, but by then the shell has ended.
const LEFT: &[&str] =
    &["nohup sh say.sh W >/dev/null 2>&1 &", "(sh outer.sh >/dev/null 2>&1 &)", "sh leaves.sh"];

fn scripts() -> Project {
    Project::new(&[
        SAY,
        ("outer.sh", "sh say.sh W\n:\n"),
        ("leaves.sh", "nohup sh outer.sh >/dev/null 2>&1 &\n"),
        ("quits.sh", "setsid sh outer.sh >/dev/null 2>&1 &\nsleep 0.05\n"),
        ("deep.sh", "if [ $1 = 0 ]; then sh say.sh W; else sh deep.sh $(($1 - 1)); fi\n:\n"),
        ("Makefile", "say:\n\t@sh say.sh W\n"),
    ])
}

fn all_said(p: &Project, what: &str) -> bool {
    let mut want: Vec<String> = NAMES.iter().map(|n| format!("{n}: {what}")).collect();
    want.sort();
    messages(p) == want
}

#[test]
fn a_script_in_several_agents_at_once() {
    for before in [false, true] {
        for way in WAYS {
            let p = scripts();
            let all = three(&p);
            if before {
                all[0].began_before();
            }
            let runs: Vec<_> = all.iter().map(|a| (a, a.start(way))).collect();
            go(&p);
            let said = finish(runs);
            assert!(all_said(&p, "W"), "{way}, {before}: {said:?} {:?}", messages(&p));
        }
    }
}

#[test]
fn a_script_in_the_background() {
    for before in [false, true] {
        let p = scripts();
        let all = three(&p);
        if before {
            all[0].began_before();
        }
        let mut runs: Vec<_> = all.iter().map(|a| a.background("sh outer.sh")).collect();
        go(&p);
        runs.iter_mut().for_each(|r| r.wait());
        assert!(all_said(&p, "W"), "{before}: {:?}", messages(&p));
    }
}

#[test]
fn a_script_that_outlives_its_shell() {
    for way in LEFT {
        let p = scripts();
        let all = three(&p);
        for agent in &all {
            agent.bash(way);
        }
        go(&p);
        wait_for(|| messages(&p).len() == 3, Duration::from_secs(20));
        assert!(all_said(&p, "W"), "{way}: {:?}", messages(&p));
    }
}

fn errors(p: &Project) -> String {
    std::fs::read_to_string(p.root.join("../errors")).unwrap_or_default()
}

const REFUSED: &str = "which agent of this session";

/// Has these run the same command at the same moment until each has said its word. A shell that
/// was gone before anybody saw it is refused, so there may be more than one try. But in none of
/// them may somebody say what another one has.
fn each_says(p: &Project, all: &[&Agent], names: &[&str], way: &str) {
    let of = |name: &str| messages(p).iter().filter(|m| **m == format!("{name}: W")).count();
    let mut left: Vec<usize> = (0..all.len()).collect();
    for _ in 0..10 {
        let before = NAMES.map(of);
        let many = messages(p).len() + left.len();
        for file in ["../go", "../errors"] {
            std::fs::write(p.root.join(file), "").unwrap();
        }
        std::fs::remove_file(p.root.join("../go")).unwrap();
        finish(left.iter().map(|i| (all[*i], all[*i].start(way))).collect());
        go(p);
        let refused = || errors(p).matches(REFUSED).count();
        let until = std::time::Instant::now() + Duration::from_secs(30);
        while messages(p).len() + refused() < many {
            assert!(std::time::Instant::now() < until, "{way}: {left:?} {}", errors(p));
            std::thread::sleep(Duration::from_millis(20));
        }
        for (name, before) in NAMES.iter().zip(before) {
            let most = usize::from(left.iter().any(|i| names[*i] == *name));
            assert!(of(name) <= before + most, "{way}: {name} {:?}", messages(p));
        }
        left.retain(|i| {
            of(names[*i]) == before[NAMES.iter().position(|n| *n == names[*i]).unwrap()]
        });
        if left.is_empty() {
            return;
        }
    }
    // `setsid` at once: what would show whose it is may be gone in less time than anybody needs to
    // look, again and again. Then it stays refused.
    let is_lost = way.starts_with("setsid");
    assert!(is_lost, "{way}: {left:?} {} {:?}", errors(p), messages(p));
}

/// A session that began before there was anything in front of its commands. The shell of each has
/// ended by the time its script asks who it is.
#[test]
fn a_script_that_outlives_its_shell_in_an_older_session() {
    if without_proc() {
        return;
    }
    let ways = LEFT.iter().copied().chain([
        "setsid sh say.sh W >/dev/null 2>&1 &",
        "setsid -f sh outer.sh >/dev/null 2>&1",
        "sh quits.sh",
        "sh say.sh W >/dev/null 2>&1 & disown; cfork status >/dev/null",
    ]);
    for way in ways {
        for at_once in [false, true] {
            // `cfork status` has only the last few messages, so each has its own project.
            let p = scripts();
            let [main, one, two] = three(&p);
            main.began_before();
            main.bash("sleep 0.2");
            if at_once {
                each_says(&p, &[&main, &one, &two], &NAMES, way);
                continue;
            }
            for (agent, name) in [&main, &one, &two].into_iter().zip(NAMES) {
                each_says(&p, &[agent], &[name], way);
            }
        }
    }
}

/// What was seen is still known to the next daemon.
#[test]
fn what_outlives_its_shell_outlives_the_daemon() {
    if without_proc() {
        return;
    }
    let p = scripts();
    let all = three(&p);
    all[0].began_before();
    // The real one is found by its time, but here that file is in no usual place. The first shell
    // that is seen shows which it is, and the next ones wait there.
    all[0].bash("sleep 0.2");
    for agent in &all {
        agent.bash(LEFT[0]);
    }
    p.restart();
    go(&p);
    let refused = || errors(&p).matches(REFUSED).count();
    wait_for(|| messages(&p).len() + refused() == 3, Duration::from_secs(30));
    let said = messages(&p);
    assert!(NAMES.iter().all(|n| said.iter().filter(|m| **m == format!("{n}: W")).count() <= 1));
    assert!(said.len() >= 2, "{said:?} {}", errors(&p));
}

/// Nobody has seen its shell, as it is where there is no `/proc`. It isn't booked under anybody,
/// and the agent learns what to do instead.
#[test]
fn a_script_of_nobody_known() {
    let p = scripts();
    let [main, _one, two] = three(&p);
    // As the shell of an agent has it, but without that shell.
    let say = |agent: &Agent| {
        let mut c = agent.claude("sh", "agent");
        // SAFETY: one system call.
        unsafe {
            std::os::unix::process::CommandExt::pre_exec(&mut c, || {
                Ok(rustix::process::setsid().map(drop)?)
            });
        }
        let mut child = c.args(["-c", "nohup sh say.sh W >/dev/null 2>&1 &"]).spawn().unwrap();
        child.wait().unwrap();
    };
    go(&p);
    say(&main);
    wait_for(|| errors(&p).contains(REFUSED), Duration::from_secs(20));
    assert!(errors(&p).contains("without `&`, `nohup` or `setsid`"), "{}", errors(&p));
    assert_eq!(messages(&p), [""; 0]);
    two.bash("sh say.sh W");
    assert_eq!(messages(&p), ["build-shop-page/helper-2: W"]);
    // Where there are no subagents there is nothing to mix up.
    let alone = p.agent("write the notes");
    say(&alone);
    wait_for(|| messages(&p).len() == 2, Duration::from_secs(20));
    assert!(messages(&p).contains(&"write-notes: W".into()), "{:?}", messages(&p));
}

/// Claude Code starts hooks and servers itself. They have the variables of the session, whoever
/// they are for.
#[test]
fn a_hook_of_the_persons_that_calls_cfork() {
    let p = scripts();
    let [main, one, two] = three(&p);
    let say = |who: Option<&str>| {
        let mut c = main.claude(CFORK, "harness");
        c.args(["tell", "human", "W"]).envs(who.map(|w| ("CFORK_SESSION", w)));
        let out = c.output().unwrap();
        String::from_utf8_lossy(&out.stderr).into_owned()
    };
    let said = say(None);
    assert!(said.contains(REFUSED) && said.contains("CFORK_SESSION"), "{said}");
    assert_eq!(messages(&p), [""; 0]);
    say(Some(&one.key()));
    assert_eq!(messages(&p), ["build-shop-page/helper: W"]);
    // Nobody else can be meant once they are done.
    for agent in [&one, &two] {
        stops(agent, false);
    }
    assert_eq!(say(None), "");
    assert_eq!(messages(&p).len(), 2);
    assert!(messages(&p).contains(&"build-shop-page: W".into()), "{:?}", messages(&p));
}

/// As it happened with the real one: a subagent was at work when another agent ran `cfork init`.
/// What it had begun before was taken for the main agent's.
#[test]
fn a_command_that_no_hook_has_told_of() {
    let p = scripts();
    go(&p);
    // Nobody knows of its subagents.
    let early = p.without_hooks();
    early.has_had_subagents();
    early.run_untold("sh say.sh W");
    assert!(errors(&p).contains("no hook has told of this command"), "{}", errors(&p));
    // The hooks have come meanwhile.
    let [main, one, _two] = three(&p);
    main.began_before();
    one.run_untold("sh say.sh W");
    assert_eq!(errors(&p).matches(REFUSED).count(), 2, "{}", errors(&p));
    assert_eq!(messages(&p), [""; 0]);
    // With hooks from the start it is the person, who has typed it for the main agent to see.
    let later = p.agent("write the notes");
    later.subagent("general-purpose").bash("true");
    later.run_untold("sh say.sh W");
    assert_eq!(messages(&p), ["write-notes: W"], "{}", errors(&p));
}

/// A tool of our server has the call that it is for. Without that it is as with hooks.
#[test]
fn a_tool_knows_its_call() {
    let p = scripts();
    let [main, one, _two] = three(&p);
    let mut mcp = p.mcp_of(main.claude(CFORK, "harness"));
    let (input, tool) = (json!({ "to": "human", "text": "W" }), "mcp__cfork__tell");
    one.hook(
        "PreToolUse",
        json!({ "tool_name": tool, "tool_input": input, "tool_use_id": "toolu_one" }),
    );
    let said = mcp.call_for("tell", input.clone(), "toolu_one");
    assert_eq!(messages(&p), ["build-shop-page/helper: W"], "{said}");
    let said = mcp.call("tell", input);
    assert!(said.contains(REFUSED), "{said}");
    assert_eq!(messages(&p).len(), 1);
}

/// What an agent looks for is not what it has signed.
#[test]
fn a_signature_that_a_command_is_about() {
    for before in [false, true] {
        let p = scripts();
        let [main, one, two] = three(&p);
        if before {
            main.began_before();
        }
        let id = one.key().split_once('/').unwrap().1.to_string();
        go(&p);
        let about = format!("grep -rn '# cfork agent {id}' Makefile; sh say.sh W");
        main.bash(&about);
        assert_eq!(messages(&p), ["build-shop-page: W"], "{}", errors(&p));
        two.bash(&about);
        assert_eq!(messages(&p), ["build-shop-page/helper-2: W", "build-shop-page: W"]);
        let left = format!("echo '# cfork agent {id}'; nohup sh say.sh W >/dev/null 2>&1 &");
        let refused = || errors(&p).matches(REFUSED).count();
        main.bash(&left);
        wait_for(|| messages(&p).len() + refused() == 3, Duration::from_secs(20));
        assert!(!messages(&p).contains(&"build-shop-page/helper: W".into()), "{:?}", messages(&p));
    }
}

/// A program that an agent has started in a terminal of its own, such as `tmux`, has the
/// variables of that agent for as long as it runs, and later a person uses it. On macOS `script`
/// takes other words, and there is no `setsid`.
#[test]
#[cfg(target_os = "linux")]
fn a_terminal_that_an_agent_has_opened() {
    if Command::new("script").arg("-V").output().is_err() {
        return;
    }
    let p = scripts();
    let main = p.agent("build the shop page");
    let terminal = "setsid -f script -qc 'sh say.sh W' /dev/null >/dev/null 2>&1";
    main.bash(terminal);
    // As long as the shell is there, it would be a part of the command.
    go(&p);
    wait_for(|| errors(&p).contains(REFUSED), Duration::from_secs(20));
    assert!(errors(&p).contains("a person may be typing"), "{}", errors(&p));
    assert_eq!(messages(&p), [""; 0]);
    // So it is here, where the shell waits for it.
    main.bash("script -qc 'sh say.sh W' /dev/null");
    assert_eq!(messages(&p), ["build-shop-page: W"], "{}", errors(&p));
}

/// `env -i`, `tox` and others start programs without the variables of the agent. Those of its
/// shell are in `/proc`.
#[test]
fn a_command_without_variables() {
    if without_proc() {
        return;
    }
    for before in [false, true] {
        let p = scripts();
        let [main, one, two] = three(&p);
        if before {
            main.began_before();
        }
        let way = "env -i HOME=\"$HOME\" PATH=\"$PATH\" XDG_CACHE_HOME=\"$XDG_CACHE_HOME\" \
                   XDG_RUNTIME_DIR=\"$XDG_RUNTIME_DIR\" sh say.sh W";
        let runs = [&main, &one, &two].map(|a| (a, a.start(way)));
        go(&p);
        let said = finish(runs.into());
        assert!(all_said(&p, "W"), "{before}: {said:?} {} {:?}", errors(&p), messages(&p));
    }
}

/// A third command ended while nobody could say which of two the first shell runs. Once the second
/// one has its own shell, that is clear.
#[test]
fn a_shell_that_is_clear_only_later() {
    if without_proc() {
        return;
    }
    let p = scripts();
    let [main, one, two] = three(&p);
    main.began_before();
    let way = "env -i HOME=\"$HOME\" PATH=\"$PATH\" XDG_CACHE_HOME=\"$XDG_CACHE_HOME\" \
               XDG_RUNTIME_DIR=\"$XDG_RUNTIME_DIR\" sh say.sh W";
    let first = main.start(way);
    let second = two.start_after(way, || drop(one.bash("sleep 0.1")));
    std::thread::sleep(Duration::from_millis(300));
    go(&p);
    let said = finish(vec![(&main, first), (&two, second)]);
    assert_eq!(messages(&p).len(), 2, "{said:?} {} {:?}", errors(&p), messages(&p));
    assert!(messages(&p).contains(&"build-shop-page: W".into()), "{:?}", messages(&p));
}

/// One agent in the shell of another one has the variables of both.
#[test]
fn an_agent_in_the_shell_of_another_one() {
    let p = scripts();
    let [main, one, _two] = three(&p);
    go(&p);
    // Another Claude Code replaces the variables, but not `CFORK_AGENT` where it has no hooks.
    let inner = p.agent("write the notes");
    let mut c = inner.claude("bash", "agent");
    c.env("CFORK_AGENT", one.key()).args(["-c", "eval 'sh say.sh W' < /dev/null && true"]);
    c.output().unwrap();
    assert_eq!(messages(&p), ["write-notes: W"], "{}", errors(&p));
    // Codex, which a subagent has started. The name of the program is all that tells.
    std::fs::write(p.root.join("../codex"), "#!/bin/sh\nsh -c 'sh say.sh W; true'\n:\n").unwrap();
    p.cfork(&["status"]);
    let codex = "export CODEX_SESSION_ID=codex-1 CODEX_THREAD_ID=codex-1; sh ../codex exec";
    one.bash(codex);
    let said = messages(&p);
    assert_eq!(said.len(), 2, "{said:?} {}", errors(&p));
    assert!(!said.iter().any(|m| m.starts_with("build-shop-page")), "{said:?}");
    // Those of an outer Codex, in a command of Claude Code.
    let codex = "export CODEX_SESSION_ID=codex-1 CODEX_THREAD_ID=codex-1; sh say.sh W";
    finish(vec![(&one, one.start(codex)), (&main, main.start(codex))]);
    let said = messages(&p);
    let of = |name: &str| said.iter().filter(|m| **m == format!("{name}: W")).count();
    assert_eq!((of(NAMES[0]), of(NAMES[1])), (1, 1), "{said:?} {}", errors(&p));
}

/// Part of what one runs is all that another one runs.
#[test]
fn a_script_inside_of_another_ones() {
    for before in [false, true] {
        let p = scripts();
        let [main, one, two] = three(&p);
        if before {
            main.began_before();
        }
        let runs = [
            (&one, one.start("sh say.sh W")),
            (&main, main.start("sh outer.sh")),
            (&two, two.start("sh deep.sh 3")),
        ];
        go(&p);
        for (agent, run) in runs {
            agent.finish(run);
        }
        assert!(all_said(&p, "W"), "{before}: {:?}", messages(&p));
    }
}

/// `./land.sh` of three agents at the same moment, each with work of its own.
#[test]
fn a_script_that_lands() {
    for before in [false, true] {
        let p = Project::new(&[(
            "land.sh",
            "until [ -e ../go ]; do sleep 0.02; done\ncfork check --mine -- sh -c 'ls *.txt' && cfork land -m Mine\n",
        )]);
        let mut all = three(&p);
        if before {
            all[0].began_before();
        }
        for (agent, name) in all.iter_mut().zip(["main", "one", "two"]) {
            agent.write(&format!("{name}.txt"), name);
        }
        let runs: Vec<_> = all.iter().map(|a| (a, a.start("sh ./land.sh"))).collect();
        go(&p);
        let all_said = finish(runs);
        for (said, (name, file)) in
            all_said.into_iter().zip(NAMES.iter().zip(["main", "one", "two"]))
        {
            assert!(said.contains(&format!("Landed {name} as")), "{said}");
            // With what others have landed by then, which is no secret.
            assert!(said.lines().any(|l| l == format!("{file}.txt")), "{said}");
        }
        let log = p.git(&["log", "--name-only", "--format=%b", "-3"]);
        for (name, file) in NAMES.iter().zip(["main", "one", "two"]) {
            let commit = format!("Clusterfork-Branch: {name}\n\n\n{file}.txt\n");
            assert!(log.contains(&commit), "{commit}: {log}");
        }
        p.sound();
    }
}

/// Of two hooks that change a command only one gets its way. If that is not ours, the subagent's
/// command must not pass for one of the main agent, the first one included.
#[test]
fn a_hook_that_takes_the_signature_off() {
    let (way, other) = ("sh say.sh W", "env sh say.sh W");
    for before in [false, true] {
        let p = scripts();
        let [main, one, two] = three(&p);
        if before {
            main.began_before();
        }
        // Nobody can know yet what that hook does. Both are at the same thing, so neither of
        // them may be taken for the other.
        go(&p);
        let said = finish(vec![(&main, main.start(way)), (&one, one.start_rewritten(way, other))]);
        let named = messages(&p);
        assert!(!named.contains(&"build-shop-page/helper: W".into()), "{named:?} {said:?}");
        assert!(named.len() <= 1 && errors(&p).contains(REFUSED), "{named:?} {said:?}");
        // By now it is known what it makes of a command. Who has it alone gets it.
        let of = |name: &str| messages(&p).iter().filter(|m| **m == format!("{name}: W")).count();
        let n = named.len();
        for (i, agent) in [&main, &one, &two].into_iter().enumerate() {
            agent.finish(agent.start_rewritten(way, other));
            assert_eq!(messages(&p).len(), n + 1 + i, "{}", errors(&p));
            assert_eq!(of(NAMES[i]), 1 + if i == 0 { n } else { 0 }, "{:?}", messages(&p));
        }
        // Also if that hook leaves the text as it is.
        one.finish(one.start_rewritten(way, way));
        assert_eq!(of(NAMES[1]), 2, "{:?}", messages(&p));
        // Others are at something else meanwhile.
        let apart = format!("{other}; true");
        let runs = vec![
            (&main, main.start_rewritten(way, other)),
            (&two, two.start_rewritten(&format!("{way}; true"), &apart)),
        ];
        let said = finish(runs);
        let wrong = of(NAMES[0]) > n + 2 || of(NAMES[1]) > 2 || of(NAMES[2]) > 2;
        assert!(!wrong, "{said:?} {:?}", messages(&p));
    }
}

/// The very first command that such a hook has changed, so that nothing in it is as it was.
#[test]
fn a_hook_that_makes_something_else_of_a_command() {
    for before in [false, true] {
        for other in ["cat say.sh | sh -s W", "eval \"$(echo c2ggc2F5LnNoIFc= | base64 -d)\""] {
            let p = scripts();
            let [main, one, two] = three(&p);
            if before {
                main.began_before();
            }
            go(&p);
            one.finish(one.start_rewritten("sh say.sh W", other));
            assert_eq!(messages(&p), [""; 0], "{other}");
            assert!(errors(&p).contains(REFUSED), "{}", errors(&p));
            // Commands of that kind are left to that hook from then on.
            let out = two.hook(
                "PreToolUse",
                json!({ "tool_name": "Bash", "tool_input": { "command": "sh outer.sh" },
                    "tool_use_id": "toolu_left" }),
            );
            assert!(out.is_null(), "{out}");
            two.hook(
                "PostToolBatch",
                json!({ "tool_calls": [{ "tool_name": "Bash",
                "tool_input": { "command": "sh outer.sh" }, "tool_use_id": "toolu_left",
                "tool_response": "" }] }),
            );
            main.bash("sh say.sh W");
            assert_eq!(messages(&p), ["build-shop-page: W"], "{}", errors(&p));
        }
    }
}

#[test]
fn a_script_of_hidden_agents() {
    for before in [false, true] {
        let p = Project::new(&[("words.sh", "sleep 0.3\ncfork tell human W\n")]);
        let mut all = three(&p);
        for (agent, name) in all.iter_mut().zip(["main", "one", "two"]) {
            agent.write(&format!("{name}.txt"), name);
        }
        all[0].bash("cfork hide mine");
        all[1].bash("cfork hide mine");
        if before {
            all[0].began_before();
        }
        finish(all.iter().map(|a| (a, a.start("sh words.sh"))).collect());
        assert!(all_said(&p, "W"), "{before}: {:?}", messages(&p));
    }
}

/// What is signed, and what stays as the agent wrote it.
#[test]
fn only_what_may_call_cfork_is_signed() {
    let p = scripts();
    let [main, one, _] = three(&p);
    let becomes = |agent: &Agent, command: &str| {
        let out = agent.hook(
            "PreToolUse",
            json!({ "tool_name": "Bash", "tool_input": { "command": command, "timeout": 5 },
                "tool_use_id": format!("toolu_of_{command}") }),
        );
        out["hookSpecificOutput"]["updatedInput"].clone()
    };
    for command in
        ["./land.sh", "make check", "npm run check", "git push", "ls; cat <<E\nx\nE\nfoo"]
    {
        let new = becomes(&one, command);
        let signed = new["command"].as_str().unwrap_or_default();
        assert!(signed.starts_with(&format!("{command}\n# cfork agent sub")), "{command}: {new}");
        assert_eq!(new["timeout"], 5);
        assert_eq!(becomes(&one, command), new, "also if the hook asks again");
        assert!(becomes(&main, command).is_null());
    }
    // Other hooks may want to change these. And with the next ones the line would be part of it.
    for command in
        ["git status", "cd src && ls -la | head -3", "./land.sh \\", "sh <<E\ncfork status"]
    {
        assert!(becomes(&one, command).is_null(), "{command}");
    }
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
            let test =
                format!("test -e {word}.txt && sleep 0.3 && date >> {}/../times", p.root.display());
            (sub, sub.start(&wait_then(&format!("cfork land -m 'Land {word}' --test '{test}'"))))
        })
        .collect();
    go(&p);
    for (sub, run) in runs {
        let said = sub.finish(run);
        assert!(
            (said.contains("Landed build-shop-page/helper") || said.contains("queued to land"))
                && said.contains("2 files"),
            "{said}"
        );
    }
    wait_for(|| p.git(&["rev-list", "--count", "HEAD"]).trim() == "4", Duration::from_secs(30));
    p.sound();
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
