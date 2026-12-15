//! How long agents wait for Clusterfork. Not a check; run it with
//! `cargo test --release -p cfork --test latency -- --ignored --nocapture`.

mod harness;

use harness::*;
use serde_json::json;
use std::io::Write;
use std::process::Stdio;
use std::time::{Duration, Instant};

fn time(name: &str, n: usize, mut what: impl FnMut(usize)) {
    let mut all: Vec<Duration> = (0..n)
        .map(|i| {
            let start = Instant::now();
            what(i);
            start.elapsed()
        })
        .collect();
    print(name, &mut all);
}

fn print(name: &str, all: &mut [Duration]) {
    all.sort();
    let ms = |share: usize| all[all.len() * share / 100].as_secs_f64() * 1000.0;
    let most = all[all.len() - 1].as_secs_f64() * 1000.0;
    println!("{name:<40} median {:6.1} ms  95% {:6.1} ms  longest {most:6.1} ms", ms(50), ms(95));
}

#[test]
#[ignore = "a measurement"]
fn latency() {
    for (count, lines) in [(50, 100), (5000, 200)] {
        let text = |f: usize| -> String {
            (0..lines).map(|l| format!("def function_{f}_{l}(): return {l}\n")).collect()
        };
        let files: Vec<(String, String)> =
            (0..count).map(|f| (format!("src/dir{}/file{f}.py", f % 100), text(f))).collect();
        let files: Vec<(&str, &str)> = files.iter().map(|(a, b)| (&a[..], &b[..])).collect();
        println!("\n{count} files of {lines} lines");
        let p = Project::bare(&files);
        time("cfork init", 1, |_| drop(p.cfork(&["init", "--no-instructions"])));
        let a = p.agent("First");
        let b = p.agent("Second");
        let at = |f: usize| p.root.join(files[f].0).display().to_string();
        let input = |f: usize| json!({ "file_path": at(f) });
        time("a process that does nothing", 50, |_| drop(p.command("true").status()));
        time("PreToolUse, Read", 50, |i| {
            a.hook(
                "PreToolUse",
                json!({ "tool_name": "Read", "tool_input": input(i), "tool_use_id": "r" }),
            );
        });
        time("PostToolUse, Read", 50, |i| {
            a.hook(
                "PostToolUse",
                json!({ "tool_name": "Read", "tool_input": input(i), "tool_use_id": "r",
                "tool_response": { "type": "text", "file": { "content": files[i].1, "startLine": 1,
                    "numLines": lines + 1, "totalLines": lines + 1 } } }),
            );
        });
        let mut pre = Vec::new();
        let mut post = Vec::new();
        for i in 0..100 {
            let (who, line) = (if i % 2 == 0 { &a } else { &b }, i / 2 + 10);
            let (old, new) =
                (format!("_{line}(): return {line}\n"), format!("_{line}(): return 0\n"));
            let before = p.file(files[i % 5].0);
            let after = before.replacen(&old, &new, 1);
            let id = format!("edit{i}");
            let call = json!({ "file_path": at(i % 5), "old_string": old, "new_string": new });
            let start = Instant::now();
            who.hook(
                "PreToolUse",
                json!({ "tool_name": "Edit", "tool_input": call, "tool_use_id": id }),
            );
            pre.push(start.elapsed());
            p.put(files[i % 5].0, &after);
            let start = Instant::now();
            who.hook(
                "PostToolUse",
                json!({ "tool_name": "Edit", "tool_input": call, "tool_use_id": id,
                "tool_response": { "filePath": at(i % 5), "originalFile": before } }),
            );
            post.push(start.elapsed());
        }
        print("PreToolUse, Edit", &mut pre);
        print("PostToolUse, Edit", &mut post);
        let codex = |event: &str, i: usize, path: &str, old: &str, new: &str| {
            let patch = format!(
                "*** Begin Patch\n*** Update File: {path}\n@@\n-{old}\n+{new}\n*** End Patch"
            );
            let input = json!({ "session_id": "codex", "cwd": p.root, "hook_event_name": event,
                "tool_name": "apply_patch", "tool_use_id": format!("patch{i}"),
                "tool_input": { "command": patch }, "tool_response": "Exit code: 0\nSuccess" });
            let mut child = p
                .command(CFORK)
                .args(["hook", "codex"])
                .stdin(Stdio::piped())
                .stdout(Stdio::null())
                .spawn()
                .unwrap();
            child.stdin.take().unwrap().write_all(input.to_string().as_bytes()).unwrap();
            assert!(child.wait().unwrap().success());
        };
        let (mut pre, mut post) = (Vec::new(), Vec::new());
        for (i, (path, _)) in files.iter().enumerate().take(50) {
            let old = format!("def function_{i}_3(): return 3");
            let new = format!("def function_{i}_3(): return 0");
            let start = Instant::now();
            codex("PreToolUse", i, path, &old, &new);
            pre.push(start.elapsed());
            p.put(path, &p.file(path).replacen(&old, &new, 1));
            let start = Instant::now();
            codex("PostToolUse", i, path, &old, &new);
            post.push(start.elapsed());
        }
        print("Codex: PreToolUse, apply_patch", &mut pre);
        print("Codex: PostToolUse, apply_patch", &mut post);
        time("PostToolBatch", 50, |_| drop(a.hook("PostToolBatch", json!({ "tool_calls": [] }))));
        time("Bash, all three hooks and `true`", 50, |_| drop(a.bash("true")));
        time("cfork status", 20, |_| drop(p.cfork(&["status"])));
        time("cfork why", 20, |_| drop(p.cfork(&["why", &format!("{}:20", files[0].0)])));
        p.cfork(&["stop"]);
        time("first command after a stop", 1, |_| drop(p.cfork(&["status"])));
    }
}
