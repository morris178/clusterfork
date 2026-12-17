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

/// Somebody has written 250 files, and somebody else 60 that use them.
#[test]
#[ignore = "a measurement"]
fn needs_of_a_lot_of_work() {
    for count in [100, 4000] {
        let name = |f: usize| format!("src/dir{}/file{f}", f % 50);
        let text = |f: usize| -> String {
            let more: String =
                (0..40).map(|l| format!("export const old_{f}_{l} = () => {l};\n")).collect();
            format!("import {{ old_{0}_1 }} from \"../dir{1}/file{0}\";\n{more}", f / 2, f / 2 % 50)
        };
        let files: Vec<(String, String)> =
            (0..count).map(|f| (format!("{}.ts", name(f)), text(f))).collect();
        let files: Vec<(&str, &str)> = files.iter().map(|(a, b)| (&a[..], &b[..])).collect();
        println!("\n{count} files");
        let p = Project::new(&files);
        let main = p.agent("First");
        let (mut one, mut two) =
            (main.subagent("general-purpose"), main.subagent("general-purpose"));
        let body = |f: usize| -> String {
            let one = |l| {
                format!(
                    "export function new_{f}_{l}(a: number) {{\n  const b = old_{f}_1(a);\n  return b.total_{f} + {l};\n}}\n"
                )
            };
            (0..20).map(one).collect()
        };
        for f in 0..250 {
            // Each uses another one of them.
            let next = (f + 1) % 250;
            let text = format!(
                "import {{ old_{0}_1 }} from \"../{1}\";\nimport {{ new_{next}_1 }} from \"./file{next}\";\nnew_{next}_1(1);\n{2}",
                f % count,
                &name(f % count)[4..],
                body(f)
            );
            one.write(&format!("src/new/file{f}.ts"), &text);
        }
        one.hook("SubagentStop", json!({ "stop_hook_active": false }));
        for f in 0..60 {
            let uses: String = (0..5)
                .map(|n| format!("import {{ new_{0}_{n} }} from \"../new/file{0}\";\nnew_{0}_{n}(1).left_{n}();\n", (f * 4 + n) % 250))
                .collect();
            two.write(&format!("src/app/page{f}.ts"), &format!("{uses}{}", body(f + 1000)));
        }
        time("cfork check -- true", 5, |_| drop(two.bash("cfork check -- true")));
        time("cfork check --mine -- true", 5, |_| drop(two.bash("cfork check --mine -- true")));
        time("cfork land --dry-run", 5, |_| drop(two.bash("cfork land --dry-run")));
        println!(
            "{}",
            two.bash("cfork check --mine -- true").lines().take(3).collect::<Vec<_>>().join("\n")
        );
    }
}

/// Six agents with 120 files that all use each other, and one of them is hidden. The daemon does
/// nothing else while it finds out what a commit would lack.
#[test]
#[ignore = "a measurement"]
fn refused_landings() {
    for count in [100, 4000] {
        let text = |f: usize| -> String {
            (0..40).map(|l| format!("export const old_{f}_{l} = () => {l};\n")).collect()
        };
        let name = |f: usize| format!("src/dir{}/file{f}.ts", f % 50);
        let files: Vec<(String, String)> = (0..count).map(|f| (name(f), text(f))).collect();
        let files: Vec<(&str, &str)> = files.iter().map(|(a, b)| (&a[..], &b[..])).collect();
        println!("\n{count} files");
        let p = Project::new(&files);
        let mut all: Vec<_> = (0..6).map(|n| p.agent(&format!("Agent number{n}"))).collect();
        for f in 0..120 {
            let uses: String = (1..6)
                .map(|n| (f + n * 7) % 120)
                .map(|o| {
                    format!(
                        "import {{ new_{o}_1 }} from \"./file{o}\";\nnew_{o}_1(1).part_{o}();\n"
                    )
                })
                .collect();
            let own: String = (0..20)
                .map(|l| {
                    format!("export function new_{f}_{l}(a: number) {{\n  return a + {l};\n}}\n")
                })
                .collect();
            all[f % 6].write(&format!("src/new/file{f}.ts"), &format!("{uses}{own}"));
        }
        spent(&p, "cfork status", 10, |_| drop(p.cfork(&["status"])));
        spent(&p, "refused, all shown", 10, |_| drop(all[0].fails(&["land"])));
        p.cfork(&["hide", "agent-number1"]);
        spent(&p, "refused, a branch hidden", 10, |_| drop(all[0].fails(&["land"])));
        spent(&p, "everybody's, a branch hidden", 10, |_| {
            drop(p.cfork(&["land", "--all", "--unfinished", "--dry-run"]))
        });
        p.cfork(&["hide", "agent-number2"]);
        p.cfork(&["hide", "agent-number3"]);
        spent(&p, "refused, three hidden", 10, |_| drop(all[0].fails(&["land"])));
        for n in 1..4 {
            p.cfork(&["unhide", &format!("agent-number{n}")]);
        }
        p.cfork(&["hide", "e8"]);
        spent(&p, "refused, an edit hidden", 10, |_| drop(all[0].fails(&["land"])));
        println!("{}", p.fails(&["land", "agent-number0"]));
    }
}

/// Twelve agents with 30 files each in a large project, and somebody changes what many of them
/// use: how long the edit takes, and telling the others.
#[test]
#[ignore = "a measurement"]
fn who_uses_a_name() {
    for count in [100, 5000] {
        let name = |f: usize| format!("src/dir{}/file{f}", f % 50);
        let imports = |f: usize, up: &str| -> String {
            (1..6)
                .map(|n| (f + n * 7) % count)
                .map(|o| format!("import {{ old_{o}_1 }} from \"{up}{}\";\n", &name(o)[4..]))
                .collect()
        };
        let text = |f: usize| -> String {
            let own: String =
                (0..40).map(|l| format!("export const old_{f}_{l} = () => {l};\n")).collect();
            format!("{}{own}", imports(f, "../"))
        };
        let files: Vec<(String, String)> =
            (0..count).map(|f| (format!("{}.ts", name(f)), text(f))).collect();
        let files: Vec<(&str, &str)> = files.iter().map(|(a, b)| (&a[..], &b[..])).collect();
        println!("\n{count} files");
        let p = Project::new(&files);
        let mut all: Vec<_> = (0..12).map(|n| p.agent(&format!("Agent number{n}"))).collect();
        for f in 0..360 {
            let own: String = (0..20)
                .map(|l| format!("export function new_{f}_{l}(each: number) {{\n  return old_0_1() + each;\n}}\n"))
                .collect();
            // All of them mention it, and at least one in three has it from there.
            let more = if f % 3 == 0 { "import { old_0_1 } from \"../dir0/file0\";\n" } else { "" };
            all[f % 12].write(
                &format!("src/new/file{f}.ts"),
                &format!("{}{more}{own}", imports(f % count + 1, "../")),
            );
        }
        let mut other = p.agent("Change the library");
        let mut last = "old_0_1 = ()".to_string();
        let mut told = Vec::new();
        spent(&p, "an edit that changes a definition", 20, |i| {
            let next = format!("old_0_1 = (a{i}?: number)");
            other.edit("src/dir0/file0.ts", &last, &next);
            last = next;
        });
        for (i, agent) in all.iter().enumerate() {
            let start = Instant::now();
            let seen = agent.bash("true");
            told.push(start.elapsed());
            assert!(i % 3 != 0 || seen.contains("check your use of `old_0_1`"), "{seen}");
        }
        print("a command that brings the note", &mut told);
        spent(&p, "a new file", 20, |i| {
            other.write(&format!("src/more/file{i}.ts"), &format!("export const each{i} = {i};\n"));
        });
    }
}

/// Also how long the daemon had a processor for it. On a busy machine that says more.
fn spent(p: &Project, name: &str, n: usize, what: impl FnMut(usize)) {
    // In hundredths of a second, of all its threads.
    let used = || -> Option<u64> {
        let text = std::fs::read_to_string(format!("/proc/{}/stat", p.pid().trim())).ok()?;
        let all: Vec<&str> = text.rsplit_once(')')?.1.split_whitespace().collect();
        Some(all.get(11)?.parse::<u64>().ok()? + all.get(12)?.parse::<u64>().ok()?)
    };
    let before = used();
    time(name, n, what);
    // A daemon that was started anew counts from nothing.
    if let (Some(before), Some(after)) = (before, used())
        && after >= before
    {
        println!("  of that the daemon {:.1} ms", (after - before) as f64 * 10.0 / n as f64);
    }
}
