//! Four agents at full speed in one folder, with a person and crashes. `load.sh` runs this on a
//! machine that has too much to do.

mod harness;

use harness::*;
use std::time::Duration;

const WHO: [&str; 4] = ["alfa", "bravo", "carol", "delta"];

const PERSON: &str = "hana";

fn shared() -> String {
    let section = |w: &str| format!("// {w}\nexport const {w} = [\n  '{w}',\n]\n\n");
    WHO.iter().copied().chain([PERSON]).map(section).collect()
}

/// Saves whole files, as an editor does: what others changed since it read them is overwritten.
fn person(p: &Project, rounds: usize) {
    for i in 0..rounds {
        p.put(&format!("docs/{i}.md"), &format!("# Page {i}\n"));
        if i % 3 == 0 {
            let text = p.file("lib/nav.ts");
            std::thread::sleep(Duration::from_millis(5));
            let old = "export const hana = [\n";
            assert!(text.contains(old), "{text}");
            p.put("lib/nav.ts", &text.replacen(old, &format!("{old}  'hana{i}',\n"), 1));
        }
        std::thread::sleep(Duration::from_millis(120));
    }
}

fn work(p: &Project, me: &str, rounds: usize) {
    let mut a = p.agent(&format!("{me} builds pages"));
    for i in 0..rounds {
        match i % 6 {
            // New files in bursts, some in new directories.
            0 => {
                for k in 0..4 {
                    let path = format!("app/{me}/{i}/part{k}.tsx");
                    a.write(&path, &format!("export const {me}{i}_{k} = {k}\n"));
                }
            }
            // Each in their own section of a file all of them change.
            1 | 4 => {
                if i % 2 == 0 {
                    a.read("lib/nav.ts");
                }
                let old = format!("export const {me} = [\n");
                let said = a.edit("lib/nav.ts", &old, &format!("{old}  '{me}{i}',\n"));
                assert!(!said.contains("clash"), "{said}");
            }
            2 => {
                a.bash(&format!("echo 'export const z{i} = 1' >> app/{me}/0/part1.tsx"));
            }
            3 => {
                a.read(&format!("app/{me}/0/part0.tsx"));
                let path = format!("app/{me}/0/part0.tsx");
                a.edit(&path, "export const", &format!("// {i}\nexport const"));
            }
            _ => {
                a.bash("mkdir -p node_modules/x .next/cache && date > .next/cache/a && ls app");
            }
        }
    }
}

/// A copy of a project that went wrong, to look into.
fn keep(p: &Project) -> String {
    let to = format!("{}/crowd-{}", env!("CARGO_TARGET_TMPDIR"), std::process::id());
    p.command("cp").args(["-r", p.root.to_str().unwrap(), &to]).status().unwrap();
    format!("kept in {to}")
}

fn run(rounds: usize, with_person: bool, crashes: usize) -> Project {
    let p = Project::new(&[("lib/nav.ts", &shared()), ("README.md", "# App\n")]);
    let watch = p.watch("merged");
    std::thread::scope(|s| {
        for me in WHO {
            let p = &p;
            s.spawn(move || work(p, me, rounds));
        }
        if with_person {
            s.spawn(|| person(&p, rounds));
        }
        // The stream belongs to this daemon. Under load it may take more
        // than 150 ms for the first edit to reach it.
        assert!(watch.next()["number"].as_i64() > Some(0));
        for _ in 0..crashes {
            std::thread::sleep(Duration::from_millis(150));
            kill(p.pid());
        }
    });
    p.cfork(&["status"]);
    let nav = p.file("lib/nav.ts");
    for me in WHO {
        for i in (0..rounds).filter(|i| matches!(i % 6, 1 | 4)) {
            let found = nav.matches(&format!("'{me}{i}',")).count();
            assert_eq!(found, 1, "{me}{i} in {nav}\n{}", keep(&p));
        }
        for i in (0..rounds).filter(|i| i % 6 == 0) {
            assert!(p.file(&format!("app/{me}/{i}/part3.tsx")).contains(&format!("{me}{i}_3")));
        }
    }
    let log = p.cfork(&["log", "-n", "100000"]);
    assert!(!log.contains("unattributed"), "{log}");
    // Every path and every entry in the shared file belongs to whoever wrote it.
    for line in log.lines() {
        for me in WHO {
            let theirs = line.contains(&format!(" app/{me}/"));
            assert!(!theirs || line.contains(&format!("  {me}-builds-pages  ")), "{line}");
        }
        assert!(!line.contains(" docs/") || line.contains("  hana  "), "{line}");
        assert!(with_person || !line.contains("  hana  ") || line.contains("CLAUDE.md"), "{line}");
    }
    let lines = |text: &str| text.lines().map(String::from).collect::<Vec<_>>();
    for (i, line) in lines(&nav).iter().enumerate() {
        let name = line.trim().trim_matches(['\'', ',']);
        let who = name.trim_end_matches(|c: char| c.is_ascii_digit());
        if line.starts_with("  '") && who != name {
            let why = p.cfork(&["why", &format!("lib/nav.ts:{}", i + 1)]);
            let by =
                if who == PERSON { "by hana".into() } else { format!("by {who}-builds-pages") };
            assert!(why.contains(&by), "{why}");
        }
    }
    if with_person {
        let lost = p.overwritten();
        for i in (0..rounds).step_by(3) {
            let entry = format!("'hana{i}',");
            let found = nav.matches(&entry).count();
            if found == 0 && lost.iter().any(|text| text.contains(&entry)) {
                println!("{entry} was overwritten by a tool that had not seen it");
                continue;
            }
            assert_eq!(found, 1, "hana{i} in {nav}\n{}", keep(&p));
        }
    }
    let report = p.cfork(&["report"]);
    assert!(!report.contains("NOT recorded"), "{report}");
    p.sound();
    let tree = p.tree();
    p.restart();
    assert_eq!(p.tree(), tree);
    p
}

#[test]
fn a_crowd() {
    run(18, false, 0);
}

#[test]
fn a_crowd_and_a_person() {
    run(18, true, 0);
}

#[test]
fn a_crowd_and_crashes() {
    run(18, true, 8);
}

#[test]
#[ignore = "a measurement"]
fn a_long_day() {
    let start = std::time::Instant::now();
    let p = run(240, false, 0);
    println!("{:?}\n{}", start.elapsed(), p.cfork(&["report"]));
    p.cfork(&["stop"]);
    let start = std::time::Instant::now();
    p.cfork(&["status"]);
    println!("start: {:?}", start.elapsed());
}
