//! Exercise the daemon's persistence boundaries in a child that dies without
//! running destructors. No scheduling assumptions or failpoints in the binary.

use crate::core::Core;
use crate::model::{Change, agent};
use crate::repo::Repo;
use crate::store::Meta;
use rustix::process::{Signal, getpid, kill_process};
use std::fs;
use std::os::unix::process::ExitStatusExt;
use std::process::Command;

fn project() -> (tempfile::TempDir, Repo) {
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path();
    assert!(Command::new("git").current_dir(root).args(["init", "-q"]).status().unwrap().success());
    let repo = Repo::find(root).unwrap();
    (dir, repo)
}

fn crash(repo: &Repo, point: &str) {
    let status = Command::new(std::env::current_exe().unwrap())
        .args(["--exact", "recovery_tests::child", "--nocapture"])
        .env("CFORK_CRASH_TEST", point)
        .env("XDG_CACHE_HOME", repo.state().join("cache"))
        .current_dir(&repo.root)
        .status()
        .unwrap();
    assert_eq!(status.signal(), Some(9));
}

fn write(core: &mut Core, text: &[u8]) {
    let change = Change::Write { path: "f", bytes: text, exec: None };
    let merged = core.model.merged();
    core.apply(None, &agent("ann", "ann"), change, Some(&merged), Meta::default()).unwrap();
}

pub fn kill_at(point: &str) {
    let which = std::env::var("CFORK_CRASH_TEST");
    if which.as_deref() == Ok(point)
        || (point == "swapped" && which.as_deref() == Ok("private"))
        || (point == "staged" && which.as_deref() == Ok("empty-copy"))
    {
        kill_process(getpid(), Signal::KILL).unwrap();
    }
}

#[test]
fn child() {
    let Ok(point) = std::env::var("CFORK_CRASH_TEST") else { return };
    let repo = Repo::find(".".as_ref()).unwrap();
    let mut core = Core::open(repo, true).unwrap();
    if point == "empty-copy" {
        edit_hook(&mut core, "bob", "base", "changed", None);
        fs::write("f", "").unwrap();
        edit_hook(&mut core, "bob", "base", "changed", Some(""));
        panic!("missed the publication of a recovered Edit");
    }
    if point == "private" {
        core.meet("id", &serde_json::json!({"CFORK_BRANCH": "ann"}), None);
        core.model.hide("ann", cfork_core::Target::Branch("ann".into()), true).unwrap();
        core.save();
        core.open_private("ann").unwrap();
        panic!("missed private swap");
    }
    if point == "check-private" {
        assert_eq!(core.model.pos(), 1);
        let dir = &core.private["ann"].root;
        assert_eq!(fs::read(dir.join("f")).unwrap(), b"first");
        assert_eq!(fs::read(dir.join("g")).unwrap(), b"second");
        kill_process(getpid(), Signal::KILL).unwrap();
    }
    if point == "create" || point == "between" {
        write(&mut core, b"one\n");
    } else {
        write(&mut core, b"agent\nbase\n");
    }
    match point.as_str() {
        "create" => {}
        "between" => {
            fs::write("f", "one\n").unwrap();
            write(&mut core, b"one\ntwo\n");
        }
        "staged" | "swapped" | "recorded" => {
            // The editor saves after the last scan and before cfork's exchange.
            fs::write("f", "base\nperson\n").unwrap();
            core.settle(1, Default::default(), "");
            panic!("missed crash point");
        }
        _ => panic!("unknown crash point"),
    }
    kill_process(getpid(), Signal::KILL).unwrap();
}

/// Saves a file, and waits until nobody has it open for writing. Other tests fork Git at the same
/// time, and a child holds our descriptor until its exec. cfork rightly takes such a file for half
/// written and leaves it for its next look, but these tests look only once.
fn put(at: impl AsRef<std::path::Path>, text: impl AsRef<[u8]>) -> std::io::Result<()> {
    let at = at.as_ref();
    fs::write(at, text)?;
    let start = std::time::Instant::now();
    while crate::tree::settled_read(at)?.is_none() {
        assert!(start.elapsed().as_secs() < 5);
        std::thread::sleep(std::time::Duration::from_millis(1));
    }
    Ok(())
}

#[test]
fn first_create_not_yet_on_disk() {
    let (_dir, repo) = project();
    crash(&repo, "create");
    let core = Core::open(repo.clone(), false).unwrap();
    assert_eq!(core.model.pos(), 1);
    assert_eq!(fs::read(repo.root.join("f")).unwrap(), b"one\n");
}

#[test]
fn intermediate_version_is_not_a_revert() {
    let (_dir, repo) = project();
    crash(&repo, "between");
    let core = Core::open(repo.clone(), false).unwrap();
    assert_eq!(core.model.pos(), 2);
    assert_eq!(fs::read(repo.root.join("f")).unwrap(), b"one\ntwo\n");
    drop(core);
    // The same bytes saved later really are a revert.
    put(repo.root.join("f"), "one\n").unwrap();
    let core = Core::open(repo, false).unwrap();
    assert_eq!(core.model.pos(), 3);
}

#[test]
fn recover_on_both_sides_of_exchange_and_log_commit() {
    for point in ["staged", "swapped", "recorded"] {
        let (_dir, repo) = project();
        let file = repo.root.join("f");
        put(&file, "base\n").unwrap();
        crash(&repo, point);
        for _ in 0..2 {
            let core = Core::open(repo.clone(), false).unwrap();
            assert_eq!(fs::read_to_string(&file).unwrap(), "agent\nbase\nperson\n", "{point}");
            assert_eq!(core.model.pos(), 3, "{point}");
            assert_eq!(core.model.as_written(3).unwrap(), b"base\nperson\n");
            assert_eq!(fs::read_dir(repo.state().join("tmp")).unwrap().count(), 0);
        }
    }
}

#[test]
#[cfg(target_os = "linux")]
fn editor_finishes_after_restart() {
    if crate::system::like_macos() {
        return; // Only a lease shows that a file is still open.
    }
    for paused_at in [0, 2] {
        finish_save_after_restart(paused_at);
    }
}

#[cfg(target_os = "linux")]
fn finish_save_after_restart(paused_at: usize) {
    use std::io::Write;
    let saved = b"base\nperson\n";
    let (_dir, repo) = project();
    let file = repo.root.join("f");
    put(&file, "base\n").unwrap();
    let mut core = Core::open(repo.clone(), true).unwrap();
    let mut editor = fs::File::create(&file).unwrap();
    core.sync();
    editor.write_all(&saved[..paused_at]).unwrap();
    core.sync();
    assert_eq!(core.model.pos(), 1);
    write(&mut core, b"agent\nbase\n");
    core.settle(1, Default::default(), "");
    assert_eq!(core.model.pos(), 2);
    drop(core);
    let mut core = Core::open(repo.clone(), false).unwrap();
    assert_eq!(core.model.pos(), 2);
    // A later save by the same person reaches the log first (the sweep
    // runs only once a second). Neither it nor the agent's line may go.
    put(&file, "agent\nbase\nlater\n").unwrap();
    core.sync();
    editor.write_all(&saved[paused_at..]).unwrap();
    drop(editor);
    // Other tests fork Git concurrently. The writer they inherit is
    // closed at exec, which can be later than our own close. Wait for
    // the kernel to confirm it is closed, then require a single sync.
    let tmp = fs::read_dir(repo.state().join("tmp")).unwrap().next().unwrap().unwrap().path();
    let start = std::time::Instant::now();
    while crate::tree::settled_read(&tmp.join("file")).unwrap().is_none() {
        assert!(start.elapsed().as_secs() < 5);
        std::thread::sleep(std::time::Duration::from_millis(1));
    }
    core.sync();
    assert_eq!(core.model.pos(), 4);
    assert_eq!(fs::read_to_string(&file).unwrap(), "agent\nbase\nlater\nperson\n");
    core.sync();
    assert_eq!(core.model.pos(), 4);
}

#[test]
fn interrupted_private_checkout_is_not_a_delete() {
    let (_dir, repo) = project();
    put(repo.root.join("f"), "first").unwrap();
    put(repo.root.join("g"), "second").unwrap();
    repo.run(&["add", "f", "g"]).unwrap();
    repo.run(&["-c", "user.name=Test", "-c", "user.email=t@example.org", "commit", "-qm", "base"])
        .unwrap();
    crash(&repo, "private");
    crash(&repo, "check-private");
}

#[test]
fn an_unrelated_hook_observes_head_before_the_full_scan() {
    let (_dir, repo) = project();
    for text in ["before", "after"] {
        put(repo.root.join("f"), text).unwrap();
        repo.run(&["add", "f"]).unwrap();
        repo.run(&[
            "-c",
            "user.name=Test",
            "-c",
            "user.email=t@example.org",
            "commit",
            "-qm",
            text,
        ])
        .unwrap();
    }
    let mut core = Core::open(repo.clone(), true).unwrap();
    repo.run(&["reset", "-q", "--hard", "HEAD~1"]).unwrap();
    core.sync_paths(&["another".into()].into());
    core.sync();
    assert_eq!(core.model.pos(), 1);
    assert_eq!(core.model.edit(1).unwrap().1.how, "git");
}

#[test]
fn retried_mcp_edit_applies_once_even_after_a_large_batch() {
    let (_dir, repo) = project();
    put(repo.root.join("f"), "base\n").unwrap();
    let mut core = Core::open(repo, true).unwrap();
    let env = serde_json::json!({"CFORK_SESSION": "test"});
    let args = serde_json::json!({"path": "f", "old_string": "base", "new_string": "base!", "call": "one"});
    core.command("edit", &args, &env).unwrap();
    for i in 0..501 {
        core.model.hide("other", cfork_core::Target::Branch("other".into()), i % 2 == 0).unwrap();
    }
    core.command("edit", &args, &env).unwrap();
    assert_eq!(fs::read_to_string(core.repo.root.join("f")).unwrap(), "base!\n");
}

#[test]
fn a_subagents_mcp_edit_keeps_its_author_after_restart() {
    let (_dir, repo) = project();
    put(repo.root.join("f"), "base\n").unwrap();
    let mut core = Core::open(repo.clone(), true).unwrap();
    let env = serde_json::json!({"CFORK_SESSION": "parent"});
    let input = serde_json::json!({
        "session_id": "parent", "agent_id": "sub", "agent_type": "Worker",
        "hook_event_name": "PreToolUse", "tool_name": "mcp__cfork__edit",
        "tool_use_id": "tool-id", "tool_input": {"path": "f"}
    });
    core.hook(&input, &env);
    let name = core.agents["parent/sub"].name.clone();
    core.save();
    drop(core);
    let mut core = Core::open(repo, false).unwrap();
    let args = serde_json::json!({"path": "f", "old_string": "base", "new_string": "edited", "call": "tool-id"});
    core.command("edit", &args, &env).unwrap();
    assert_eq!(core.model.edit(core.model.pos()).unwrap().0.by.author, name);
}

#[test]
#[cfg_attr(feature = "relay", ignore = "the relay build refuses native edits")]
fn an_unrelated_write_in_the_same_scan_does_not_silence_formatter_notes() {
    let (_dir, repo) = project();
    put(repo.root.join("f"), "foo(a)\n").unwrap();
    let mut core = Core::open(repo.clone(), true).unwrap();
    let env = serde_json::json!({"CFORK_SESSION": "pages", "CFORK_BRANCH": "pages"});
    let args =
        serde_json::json!({"path": "f", "old_string": "foo", "new_string": "bar", "call": "one"});
    core.command("edit", &args, &env).unwrap();
    core.deliver("pages");
    for (agent, tool, input) in [
        ("tidy", "Bash", serde_json::json!({"command": "pnpm exec prettier --write ."})),
        (
            "pages",
            "Write",
            serde_json::json!({"file_path": repo.root.join("g"), "content": "other\n"}),
        ),
    ] {
        core.hook(
            &serde_json::json!({
                "session_id": agent, "hook_event_name": "PreToolUse",
                "tool_name": tool, "tool_input": input, "tool_use_id": agent
            }),
            &serde_json::json!({"CFORK_BRANCH": agent}),
        );
    }
    put(repo.root.join("f"), "bar(a);\n").unwrap();
    put(repo.root.join("g"), "other\n").unwrap();
    core.sync();
    let note = core.deliver("pages").unwrap_or_default();
    assert!(note.contains("only reformatted by tidy"), "{note}");
}

#[test]
fn retry_the_first_prompt_after_saving_but_before_the_reply() {
    let (_dir, repo) = project();
    let mut core = Core::open(repo.clone(), true).unwrap();
    let input = serde_json::json!({"session_id":"a", "hook_event_name":"UserPromptSubmit", "prompt":"write tests"});
    let env = serde_json::json!({"CFORK_PROMPT_ID":"one"});
    let first = core.hook(&input, &env);
    assert!(!first.is_null());
    core.save();
    drop(core);
    let mut core = Core::open(repo, false).unwrap();
    assert_eq!(core.hook(&input, &env), first);
    assert!(core.hook(&input, &serde_json::json!({"CFORK_PROMPT_ID":"two"})).is_null());
}

fn edit_hook(core: &mut Core, id: &str, old: &str, new: &str, before: Option<&str>) {
    let event = if before.is_none() { "PreToolUse" } else { "PostToolUse" };
    let input = serde_json::json!({
        "session_id": id, "tool_use_id": id, "tool_name": "Edit", "hook_event_name": event,
        "tool_input": {"file_path": core.repo.root.join("f"), "old_string": old, "new_string": new},
        "tool_response": {"originalFile": before},
    });
    core.hook(&input, &serde_json::json!({"CFORK_BRANCH": id}));
    core.save();
}

#[test]
#[cfg(target_os = "linux")]
#[cfg_attr(feature = "relay", ignore = "the relay build refuses native edits")]
fn a_second_edit_copies_the_truncate_before_its_hook_arrives() {
    if crate::system::like_macos() {
        return; // Only a lease shows that a file is still open.
    }
    use std::io::Write;
    for restart in [false, true] {
        let (_dir, repo) = project();
        let file = repo.root.join("f");
        let base = "a\nmiddle\nb\nend\n";
        put(&file, base).unwrap();
        let mut core = Core::open(repo.clone(), true).unwrap();
        let first = |c: &mut Core, before| edit_hook(c, "ann", "a\n", "ann\n", before);
        let second = |c: &mut Core, before| edit_hook(c, "bob", "b\n", "bob\n", before);
        first(&mut core, None);
        second(&mut core, None);
        put(&file, "ann\nmiddle\nb\nend\n").unwrap();
        // The editor stops after truncating. Bob's Edit already validated
        // against base. It reads again and replaces the file with a closed
        // empty copy, as in the crowd harness.
        let mut editor = fs::File::create(&file).unwrap();
        assert!(crate::tree::settled_read(&file).unwrap().is_none());
        let before = fs::read_to_string(&file).unwrap();
        assert_eq!(before, "");
        let copy = repo.state().join("tool");
        put(&copy, before.replacen("b\n", "bob\n", 1)).unwrap();
        fs::rename(copy, &file).unwrap();
        assert_eq!(crate::tree::settled_read(&file).unwrap(), Some(vec![]));
        // Ann reports first. Publishing her edit displaces Bob's copy.
        first(&mut core, Some(base));
        assert_eq!(core.model.pos(), 2, "recorded the empty tool copy");
        assert_eq!(fs::read_to_string(&file).unwrap(), "ann\nmiddle\nb\nend\n");
        if restart {
            drop(core);
            core = Core::open(repo.clone(), false).unwrap();
            assert_eq!(core.model.pos(), 2);
        }
        // The original inode was overwritten by the tool, outside cfork.
        editor.write_all(b"personal save\n").unwrap();
        drop(editor);
        second(&mut core, Some(&before));
        core.sync();
        assert_eq!(core.model.pos(), 3);
        assert!(core.model.clashes().is_empty());
        assert_eq!(fs::read_to_string(&file).unwrap(), "ann\nmiddle\nbob\nend\n");
        assert_eq!(fs::read_dir(repo.state().join("tmp")).unwrap().count(), 0);
        drop(core);
        let core = Core::open(repo, false).unwrap();
        assert_eq!(core.model.pos(), 3);
    }
}

#[test]
fn killed_after_recovering_an_edit_before_replacing_its_empty_copy() {
    let (_dir, repo) = project();
    let file = repo.root.join("f");
    put(&file, "base\n").unwrap();
    crash(&repo, "empty-copy");
    let core = Core::open(repo, false).unwrap();
    assert_eq!(core.model.pos(), 2);
    assert_eq!(fs::read_to_string(&file).unwrap(), "changed\n");
}

#[test]
#[cfg_attr(feature = "relay", ignore = "the relay build refuses native edits")]
fn a_real_empty_save_displaced_while_an_edit_is_pending_is_kept() {
    let (_dir, repo) = project();
    let file = repo.root.join("f");
    put(&file, "base\n").unwrap();
    let mut core = Core::open(repo.clone(), true).unwrap();
    edit_hook(&mut core, "bob", "base", "changed", None);
    put(&file, "").unwrap();
    write(&mut core, b"agent\nbase\n");
    core.settle(1, Default::default(), "");
    drop(core);
    let mut core = Core::open(repo.clone(), false).unwrap();
    assert_eq!(core.model.pos(), 2);
    // A failure gives no evidence that the tool made this empty file.
    core.hook(
        &serde_json::json!({
            "session_id": "bob", "tool_use_id": "bob", "tool_name": "Edit",
            "hook_event_name": "PostToolUseFailure", "tool_input": {"file_path": file},
        }),
        &serde_json::json!({}),
    );
    core.sync();
    let (edit, meta) = core.model.edit(core.model.pos()).unwrap();
    assert_eq!(edit.by.role, cfork_core::Role::Human);
    assert_eq!(meta.how, "disk");
    assert_eq!(core.model.as_written(3).unwrap(), b"");
    // The person emptied the base they saw. The independent prefix survives.
    assert_eq!(fs::read(&file).unwrap(), b"agent\n");
    assert_eq!(fs::read_dir(repo.state().join("tmp")).unwrap().count(), 0);
}

// Validation order is Delta, Bravo. The writes run in reverse, and the
// watcher misses the brief moment when only Bravo's change is on disk.
const BASE: &str = "bravo\n1\n2\ncarol\n3\n4\ndelta\n";
const BRAVO: &str = "bravo\nbravo7\n1\n2\ncarol\n3\n4\ndelta\n";
const BOTH: &str = "bravo\nbravo7\n1\n2\ncarol\n3\n4\ndelta\ndelta7\n";

fn delta(core: &mut Core, before: Option<&str>) {
    edit_hook(core, "delta", "delta\n", "delta\ndelta7\n", before);
}

fn bravo(core: &mut Core, before: Option<&str>) {
    edit_hook(core, "bravo", "bravo\n", "bravo\nbravo7\n", before);
}

fn write_in_reverse_order(third: bool) -> (tempfile::TempDir, Core) {
    let (dir, repo) = project();
    let file = repo.root.join("f");
    put(&file, BASE).unwrap();
    let mut core = Core::open(repo, true).unwrap();
    delta(&mut core, None);
    bravo(&mut core, None);
    if third {
        edit_hook(&mut core, "carol", "carol\n", "carol\ncarol7\n", None);
    }
    put(&file, BRAVO).unwrap();
    // A third writer reads here, before Delta writes.
    put(&file, BOTH).unwrap();
    (dir, core)
}

fn report_in_order(core: &mut Core, reverse_posts: bool) {
    if reverse_posts {
        delta(core, Some(BRAVO));
        bravo(core, Some(BASE));
    } else {
        bravo(core, Some(BASE));
        delta(core, Some(BRAVO));
    }
}

fn overlapping_edits(third: bool, reverse_posts: bool) -> (tempfile::TempDir, Core) {
    let (dir, mut core) = write_in_reverse_order(third);
    let file = core.repo.root.join("f");
    core.sync();
    report_in_order(&mut core, reverse_posts);
    assert_eq!(fs::read_to_string(&file).unwrap(), BOTH);
    (dir, core)
}

#[test]
#[cfg_attr(feature = "relay", ignore = "the relay build refuses native edits")]
fn three_tools_in_reverse_order_do_not_invent_a_human_undo() {
    for reverse_posts in [false, true] {
        let (_dir, mut core) = overlapping_edits(true, reverse_posts);
        let file = core.repo.root.join("f");
        let add = |s: &str| s.replace("carol\n", "carol\ncarol7\n");
        put(&file, add(BRAVO)).unwrap();
        edit_hook(&mut core, "carol", "carol\n", "carol\ncarol7\n", Some(BRAVO));
        core.sync();
        assert_eq!(fs::read_to_string(&file).unwrap(), add(BOTH));
        assert_eq!(core.model.pos(), 4);
        for id in 2..=4 {
            assert_eq!(core.model.edit(id).unwrap().0.by.role, cfork_core::Role::Agent);
        }
    }
}

#[test]
#[cfg_attr(feature = "relay", ignore = "the relay build refuses native edits")]
fn a_person_saves_the_real_intermediate_version_with_an_extra_line() {
    for reverse_posts in [false, true] {
        let (_dir, mut core) = overlapping_edits(false, reverse_posts);
        let file = core.repo.root.join("f");
        let add = |s: &str| s.replace("1\n", "1\nhana6\n");
        put(&file, add(BRAVO)).unwrap();
        core.sync();
        assert_eq!(fs::read_to_string(&file).unwrap(), add(BOTH));
        let (edit, _) = core.model.edit(4).unwrap();
        assert_eq!(edit.by.role, cfork_core::Role::Human);
        assert!(edit.ops.iter().all(|op| op.delete.is_empty()));
    }
}

#[test]
fn a_person_can_undo_one_of_two_overlapping_edits() {
    for undo in [BASE, BRAVO] {
        let (_dir, mut core) = overlapping_edits(false, false);
        let file = core.repo.root.join("f");
        put(&file, undo).unwrap();
        core.sync();
        assert_eq!(fs::read_to_string(&file).unwrap(), undo);
        assert_eq!(core.model.edit(4).unwrap().0.by.role, cfork_core::Role::Human);
    }
}

#[test]
#[cfg_attr(feature = "relay", ignore = "the relay build refuses native edits")]
fn the_combined_file_was_displaced_before_the_tools_reported() {
    for late in [false, true] {
        let (_dir, mut core) = write_in_reverse_order(true);
        let file = core.repo.root.join("f");
        // An independent edit forces a publication. The swap is the only
        // place cfork has seen the result of Bravo and Delta so far.
        write(&mut core, format!("prefix\n{BASE}").as_bytes());
        core.settle(1, Default::default(), "");
        if !late {
            report_in_order(&mut core, false);
        }
        let add = |s: &str| s.replace("carol\n", "carol\ncarol7\n");
        put(&file, add(BRAVO)).unwrap();
        edit_hook(&mut core, "carol", "carol\n", "carol\ncarol7\n", Some(BRAVO));
        if late {
            report_in_order(&mut core, true);
        }
        core.sync();
        assert_eq!(fs::read_to_string(&file).unwrap(), format!("prefix\n{}", add(BOTH)));
        assert_eq!(core.model.pos(), 5);
    }
}

#[test]
#[cfg_attr(feature = "relay", ignore = "the relay build refuses native edits")]
fn five_tools_and_a_restart_before_the_first_response() {
    let (dir, repo) = project();
    let file = dir.path().join("f");
    let base = "a\n0\nb\n1\nc\n2\nd\n3\ne\n";
    put(&file, base).unwrap();
    let mut core = Core::open(repo.clone(), true).unwrap();
    let hook = |c: &mut Core, name: &str, before: Option<&str>| {
        edit_hook(c, name, &format!("{name}\n"), &format!("{name}\n{name}7\n"), before);
    };
    for name in ["d", "c", "b", "a", "e"] {
        hook(&mut core, name, None);
    }
    let add = |s: &str, name: &str| s.replace(&format!("{name}\n"), &format!("{name}\n{name}7\n"));
    let a = add(base, "a");
    let ab = add(&a, "b");
    let abc = add(&ab, "c");
    let abcd = add(&abc, "d");
    put(&file, &abcd).unwrap();
    write(&mut core, format!("prefix\n{base}").as_bytes());
    core.settle(1, Default::default(), "");
    drop(core);
    let mut core = Core::open(repo, false).unwrap();
    // E read after A and B. Neither the individual calls nor the
    // prefixes of the inferred D, C, B, A order have this input.
    put(&file, add(&ab, "e")).unwrap();
    hook(&mut core, "e", Some(&ab));
    for (name, before) in [("d", &abc[..]), ("a", base), ("c", &ab), ("b", &a)] {
        hook(&mut core, name, Some(before));
    }
    core.sync();
    assert_eq!(fs::read_to_string(&file).unwrap(), format!("prefix\n{}", add(&abcd, "e")));
    assert_eq!(core.model.pos(), 7);
}

#[test]
fn a_person_can_remove_a_line_from_an_agents_addition() {
    let (_dir, repo) = project();
    let file = repo.root.join("f");
    put(&file, "base\n").unwrap();
    let mut core = Core::open(repo, true).unwrap();
    edit_hook(&mut core, "ann", "base", "base\none\ntwo", None);
    put(&file, "base\none\ntwo\n").unwrap();
    edit_hook(&mut core, "ann", "base", "base\none\ntwo", Some("base\n"));
    put(&file, "base\ntwo\n").unwrap();
    core.sync();
    let (edit, meta) = core.model.edit(3).unwrap();
    assert_eq!(edit.by.role, cfork_core::Role::Human);
    assert_eq!(meta.how, "disk");
    assert_eq!(fs::read_to_string(&file).unwrap(), "base\ntwo\n");
}
