//! Exercise the real socket, CLI, hooks, gate and subprocess lifetime.
mod harness;
use harness::{Project, wait_for};
use std::io::{BufRead, BufReader};
use std::os::unix::fs::MetadataExt;
use std::path::PathBuf;
use std::process::{Child, Stdio};
use std::time::Duration;

struct Preview {
    child: Child,
    root: PathBuf,
    port: u16,
}

impl Preview {
    fn new(p: &Project, args: &[&str]) -> Self {
        let mut child = p
            .command("cfork")
            .arg("dev")
            .args(args)
            .args([
                "--",
                "sh",
                "-c",
                r#"echo "$PORT $PWD"; while ! test -f quit; do sleep .02; done"#,
            ])
            .stdout(Stdio::piped())
            .spawn()
            .unwrap();
        let mut line = String::new();
        BufReader::new(child.stdout.take().unwrap()).read_line(&mut line).unwrap();
        let (port, path) = line.trim_end().split_once(' ').expect("server didn't start");
        Self { child, root: PathBuf::from(path), port: port.parse().unwrap() }
    }
    fn expect(&self, path: &str, content: &str) {
        wait_for(
            || std::fs::read_to_string(self.root.join(path)).is_ok_and(|s| s == content),
            Duration::from_secs(5),
        )
    }
    fn inode(&self, path: &str) -> u64 {
        self.root.join(path).metadata().unwrap().ino()
    }
}

impl Drop for Preview {
    fn drop(&mut self) {
        let _ = std::fs::write(self.root.join("quit"), "");
        let _ = self.child.wait();
        if !std::thread::panicking() {
            assert!(!self.root.exists());
        }
    }
}

#[test]
fn separate_servers_atomic_edits_hides_landing_and_snapshot() {
    let p = Project::new(&[("a", "base"), ("b", "base"), (".gitignore", "*.db\n")]);
    let (mut a, mut b) = (p.agent("First"), p.agent("Second"));
    p.put(".env", "KEY=val");
    p.put("data/local.db", "data");
    let merged = Preview::new(&p, &["merged"]);
    let first = Preview::new(&p, &["first"]);
    assert_ne!(merged.port, first.port);
    assert!(!merged.root.starts_with(&p.root));
    merged.expect(".env", "KEY=val");
    first.expect("data/local.db", "data");
    assert!(merged.root.join("a").metadata().unwrap().permissions().readonly());
    let old = merged.inode("a");
    let other = merged.inode("b");
    a.write("a", "ann");
    merged.expect("a", "ann");
    first.expect("a", "ann");
    assert_ne!(old, merged.inode("a"));
    assert_eq!(other, merged.inode("b"));
    let fixed = Preview::new(&p, &["snap-e1"]);
    fixed.expect("a", "ann");
    b.write("b", "bob");
    merged.expect("b", "bob");
    first.expect("b", "base");
    p.cfork(&["hide", "first"]);
    merged.expect("a", "base");
    first.expect("a", "ann");
    fixed.expect("a", "ann");
    p.cfork(&["unhide", "first"]);
    merged.expect("a", "ann");
    let old = merged.inode("b");
    p.cfork(&["land", "second", "-m", "land"]);
    first.expect("b", "bob");
    fixed.expect("b", "base");
    assert_eq!(merged.inode("b"), old);
    let list = p.cfork(&["dev", "--list"]);
    assert_eq!(list.lines().count(), 3, "{list}");
    drop((first, merged, fixed));
    assert!(p.cfork(&["dev", "--list"]).is_empty());
}

#[test]
fn last_good_holds_only_the_failing_branch_even_in_one_file() {
    let p = Project::new(&[("f", "top\nmiddle\nbottom")]);
    let (mut a, mut b) = (p.agent("First"), p.agent("Second"));
    let merged = Preview::new(&p, &["merged"]);
    let good = Preview::new(&p, &["last-good", "--gate", "! grep -q BROKEN f"]);
    a.read("f");
    b.read("f");
    let post = a.edit("f", "top", "BROKEN");
    merged.expect("f", "BROKEN\nmiddle\nbottom");
    b.edit("f", "bottom", "ok");
    good.expect("f", "top\nmiddle\nok");
    // A fast gate can deliver this at the end of the triggering call.
    let notes = post + &a.read("f");
    assert_eq!(notes.matches("last-good held first").count(), 1, "{notes}");
    a.edit("f", "BROKEN", "fixed");
    good.expect("f", "fixed\nmiddle\nok");
    merged.expect("f", "fixed\nmiddle\nok");
    p.cfork(&["hide", "first"]);
    good.expect("f", "top\nmiddle\nok");
    p.cfork(&["unhide", "first"]);
    good.expect("f", "fixed\nmiddle\nok");
}

#[test]
fn gate_timeout_does_not_block_merged_or_the_daemon() {
    let p = Project::new(&[("f", "ok")]);
    let mut a = p.agent("First");
    let good = Preview::new(
        &p,
        &[
            "last-good",
            "--gate",
            r#"if grep -q bad f; then touch "$HOME/gating"; sleep 30; fi"#,
            "--timeout",
            "2",
        ],
    );
    let strict = Preview::new(&p, &["merged"]);
    a.write("f", "bad");
    let started = p.root.parent().unwrap().join("home/gating");
    wait_for(|| started.exists(), Duration::from_secs(5));
    let now = std::time::Instant::now();
    strict.expect("f", "bad");
    a.write("f", "repair");
    strict.expect("f", "repair");
    assert!(now.elapsed() < Duration::from_secs(2));
    good.expect("f", "ok");
    good.expect("f", "repair");
    // Repaired before the check had failed, so there is nothing left to tell.
    assert!(!a.read("f").contains("timed out"));
}

#[test]
fn errors_reach_batch_and_line_authors_once_and_output_is_forwarded() {
    let p = Project::new(&[("a", "base"), ("b", "base")]);
    let (mut a, mut b) = (p.agent("First"), p.agent("Second"));
    a.write("a", "ann");
    let mut child = p
        .command("cfork")
        .args([
            "dev",
            "merged",
            "--",
            "sh",
            "-c",
            r#"
            echo hello
            until grep -q bob b; do sleep .02; done
            echo 'Error at ./a:1:3'
            echo '[browser] ./a'
            echo 'Error at ./a:1:3'
            echo 'Error at ./a:1:3' >&2
            echo 'Compiled'
            exit 7
        "#,
        ])
        .stderr(Stdio::piped())
        .stdout(Stdio::piped())
        .spawn()
        .unwrap();
    let mut stdout = BufReader::new(child.stdout.take().unwrap());
    let mut line = String::new();
    stdout.read_line(&mut line).unwrap();
    assert_eq!(line, "hello\n");
    let post = b.write("b", "bob");
    let out = child.wait_with_output().unwrap();
    assert_eq!(out.status.code(), Some(7));
    let err = String::from_utf8_lossy(&out.stderr);
    assert!(err.contains("written_ms") && err.contains("rebuild_ms"), "{err}");
    for note in [a.read("a"), post + &b.read("b")] {
        assert_eq!(note.matches("The app is broken at a:1").count(), 1, "{note}");
    }
}

#[test]
fn rapid_reversions_and_yield_do_not_replace_unchanged_files() {
    let p = Project::new(&[("a", "base"), ("b", "base")]);
    let (mut a, mut b) = (p.agent("First"), p.agent("Second"));
    let view = Preview::new(&p, &["merged", "--interval", "800"]);
    a.read("a");
    b.read("a");
    a.edit("a", "base", "ann");
    view.expect("a", "ann");
    let old = std::fs::File::open(view.root.join("a")).unwrap();
    // Two changes that cancel, followed by a clash and a yield to its winner.
    p.cfork(&["hide", "first"]);
    p.cfork(&["unhide", "first"]);
    b.edit("a", "base", "bob");
    let status = p.cfork(&["status"]);
    let id = status.split_whitespace().skip_while(|w| *w != "clash").nth(1).unwrap();
    b.bash_as_agent(&["yield", id]);
    a.write("b", "done");
    view.expect("b", "done");
    view.expect("a", "ann");
    assert_eq!(view.inode("a"), old.metadata().unwrap().ino());
    std::fs::rename(p.root.join("b"), p.root.join("moved")).unwrap();
    p.cfork(&["status"]);
    view.expect("moved", "done");
    assert!(!view.root.join("b").exists());
    std::fs::remove_file(p.root.join("moved")).unwrap();
    p.cfork(&["status"]);
    wait_for(|| !view.root.join("moved").exists(), Duration::from_secs(5));
}

#[test]
fn starting_red_recovers_the_previous_good_edit_and_other_branches() {
    let p = Project::new(&[("a", "base"), ("b", "base")]);
    let (mut a, mut b) = (p.agent("First"), p.agent("Second"));
    a.write("a", "good");
    a.write("a", "bad");
    b.write("b", "bob");
    p.git(&["config", "cfork.gate", "! grep -q bad a"]);
    let view = Preview::new(&p, &["last-good"]);
    view.expect("a", "good");
    view.expect("b", "bob");
    assert!(a.read("a").contains("last-good held first"));
    a.write("a", "fixed");
    view.expect("a", "fixed");
}

#[test]
fn held_work_is_told_once_per_cause_and_taken_back_when_somebody_fixes_it() {
    let p = Project::new(&[("f", "ok"), ("g", "0")]);
    let (mut a, mut b) = (p.agent("First"), p.agent("Second"));
    let good = Preview::new(&p, &["last-good", "--gate", "! grep -n BROKEN f"]);
    let mut said = a.write("f", "BROKEN");
    wait_for(|| p.cfork(&["status"]).contains("last-good held first"), Duration::from_secs(5));
    said += &a.read("g");
    for n in ["1", "2", "3"] {
        said += &a.write("g", n);
        std::thread::sleep(Duration::from_millis(400));
        said += &a.read("g");
    }
    assert_eq!(said.matches("last-good held first").count(), 1, "{said}");
    assert!(said.contains("To do:") && said.contains("1:BROKEN"), "{said}");
    b.read("f");
    b.edit("f", "BROKEN", "mended");
    good.expect("f", "mended");
    good.expect("g", "3");
    wait_for(|| !p.cfork(&["status"]).contains("last-good held"), Duration::from_secs(5));
    let said = a.read("g");
    assert!(said.contains("No action needed:\nlast-good has your work again"), "{said}");
    // Over before the agent took its next step: not a word.
    b.write("f", "BROKEN");
    wait_for(|| p.cfork(&["status"]).contains("last-good held"), Duration::from_secs(5));
    p.put("f", "mended by hand");
    good.expect("f", "mended by hand");
    wait_for(|| !p.cfork(&["status"]).contains("last-good held"), Duration::from_secs(5));
    let said = b.read("g");
    assert!(!said.contains("last-good"), "{said}");
}

#[test]
fn work_that_lacks_somebody_elses_held_work_is_not_called_broken() {
    let p = Project::new(&[("src/a.ts", "export const a = 1;\n")]);
    let (mut a, mut b) = (p.agent("First"), p.agent("Second"));
    let good = Preview::new(&p, &["last-good"]);
    a.write("src/a.ts", "export const a = (\n");
    a.write("src/new.ts", "export const n = 1;\n");
    wait_for(|| p.cfork(&["status"]).contains("last-good held first"), Duration::from_secs(5));
    let page = "import { n } from './new';\nexport const p = n;\n";
    let mut said = b.write("src/page.ts", page);
    std::thread::sleep(Duration::from_millis(1000));
    said += &b.read("src/page.ts");
    assert!(!good.root.join("src/page.ts").exists());
    assert!(!said.contains("last-good"), "{said}");
    a.write("src/a.ts", "export const a = 2;\n");
    good.expect("src/page.ts", page);
    good.expect("src/a.ts", "export const a = 2;\n");
}

#[test]
fn each_lock_gets_its_own_modules_and_a_bad_lock_can_be_repaired() {
    let p = Project::new(&[("package.json", "{}"), ("pnpm-lock.yaml", "v1")]);
    let home = p.root.parent().unwrap().join("home");
    std::fs::write(
        home.join("bin/pnpm"),
        r#"#!/bin/sh
set -e
test "$*" = "install --frozen-lockfile --ignore-scripts"
if grep -q bad pnpm-lock.yaml; then echo 'bad lock'; exit 1; fi
echo install >> "$HOME/installs"
mkdir node_modules
cp pnpm-lock.yaml node_modules/version
"#,
    )
    .unwrap();
    let mut a = p.agent("First");
    p.put("node_modules/version", "repo");
    let view = Preview::new(&p, &["merged"]);
    view.expect("node_modules/version", "v1");
    std::fs::write(view.root.join("node_modules/version"), "cache local to this app").unwrap();
    a.write("pnpm-lock.yaml", "bad");
    view.expect("pnpm-lock.yaml", "bad");
    assert!(!view.root.join("node_modules/version").exists());
    a.write("pnpm-lock.yaml", "v2");
    view.expect("pnpm-lock.yaml", "v2");
    view.expect("node_modules/version", "v2");
    let branch = Preview::new(&p, &["first"]);
    p.cfork(&["hide", "first"]);
    view.expect("pnpm-lock.yaml", "v1");
    view.expect("node_modules/version", "v1");
    branch.expect("node_modules/version", "v2");
    assert_eq!(p.file("node_modules/version"), "repo");
    assert_eq!(std::fs::read_to_string(home.join("installs")).unwrap().lines().count(), 2);
}

/// Stands in for pnpm. Takes until there is a file called "go" if the lock says slow.
fn slow_pnpm(p: &Project) -> PathBuf {
    let home = p.root.parent().unwrap().join("home");
    let script = r#"#!/bin/sh
echo install >> "$HOME/installs"
mkdir node_modules
cp pnpm-lock.yaml node_modules/version
if grep -q slow pnpm-lock.yaml; then until test -e "$HOME/go"; do sleep .02; done; fi
"#;
    std::fs::write(home.join("bin/pnpm"), script).unwrap();
    home
}

/// A new line in "scripts" held up everybody's saves for two minutes.
#[test]
fn only_dependencies_make_it_install() {
    let package = |scripts: &str, more: &str| {
        format!(
            "{{\n  \"scripts\": {{{scripts}}},\n  \"dependencies\": {{\"a\": \"1\"{more}}}\n}}\n"
        )
    };
    let p = Project::new(&[("package.json", &package("", "")), ("pnpm-lock.yaml", "v1")]);
    let home = slow_pnpm(&p);
    let installs = || std::fs::read_to_string(home.join("installs")).unwrap().lines().count();
    let mut a = p.agent("First");
    let views = [Preview::new(&p, &["merged"]), Preview::new(&p, &["last-good"])];
    let before = installs();
    a.read("package.json");
    let text = package("\"test\": \"true\"", "");
    let said = a.write("package.json", &text);
    views.iter().for_each(|v| v.expect("package.json", &text));
    assert_eq!(installs(), before);
    let said = said + &a.read("pnpm-lock.yaml");
    assert!(!said.contains("may need a restart"), "{said}");
    let text = package("\"test\": \"true\"", ", \"b\": \"1\"");
    a.write("package.json", &text);
    views.iter().for_each(|v| v.expect("package.json", &text));
    assert!(installs() > before);
}

#[test]
fn others_need_not_wait_for_an_install() {
    let p = Project::new(&[
        ("package.json", r#"{"dependencies": {"a": "1"}}"#),
        ("pnpm-lock.yaml", "v1"),
        ("src/page.ts", "export const page = 1;\n"),
        ("src/b.ts", "export const b = 1;\n"),
    ]);
    let home = slow_pnpm(&p);
    let (mut a, mut b) = (p.agent("First"), p.agent("Second"));
    let views = [Preview::new(&p, &["merged"]), Preview::new(&p, &["last-good"])];
    let all = |path: &str, text: &str| views.iter().for_each(|v| v.expect(path, text));
    a.bash(
        "printf '{\"dependencies\": {\"a\": \"1\", \"chart\": \"1\"}}' > package.json; \
         printf 'slow' > pnpm-lock.yaml",
    );
    wait_for(|| p.exists("pnpm-lock.yaml"), Duration::from_secs(5));
    // What needs the new package waits with it, and so does what needs that.
    let chart = "import { c } from 'chart';\nexport const sales = c;\n";
    let page = "import { sales } from './sales';\nexport const page = sales;\n";
    a.write("src/sales.ts", chart);
    a.write("src/page.ts", page);
    b.write("src/b.ts", "export const b = 2;\n");
    all("src/b.ts", "export const b = 2;\n");
    b.write("src/b.ts", "export const b = 3;\n");
    all("src/b.ts", "export const b = 3;\n");
    for v in &views {
        v.expect("node_modules/version", "v1");
        v.expect("pnpm-lock.yaml", "v1");
        v.expect("src/page.ts", "export const page = 1;\n");
        assert!(!v.root.join("src/sales.ts").exists());
    }
    std::fs::write(home.join("go"), "").unwrap();
    all("src/page.ts", page);
    all("src/sales.ts", chart);
    all("node_modules/version", "slow");
    all("pnpm-lock.yaml", "slow");
    assert!(!a.read("src/b.ts").contains("held"));
}

#[test]
fn replacing_a_read_only_source_by_rename_is_detected_and_repaired() {
    let p = Project::new(&[("src/a", "base")]);
    let view = Preview::new(&p, &["merged"]);
    let generated = view.root.join("generated");
    std::fs::write(&generated, "overwritten").unwrap();
    std::fs::rename(generated, view.root.join("src/a")).unwrap();
    view.expect("src/a", "base");
    assert!(view.root.join("src/a").metadata().unwrap().permissions().readonly());
    assert_eq!(p.file("src/a"), "base");
}

#[test]
fn dependent_batches_wait_for_their_parent_then_get_their_own_gate() {
    let p = Project::new(&[("a", "base"), ("b", "base")]);
    let (mut a, mut b) = (p.agent("First"), p.agent("Second"));
    let view = Preview::new(
        &p,
        &["last-good", "--gate", "! grep -q broken a && (! grep -q parent a || grep -q ready b)"],
    );
    if !a.write("a", "parent").contains("last-good held first") {
        wait_for(|| a.read("a").contains("last-good held first"), Duration::from_secs(5));
    }
    b.read("a");
    b.edit("a", "parent", "broken");
    a.write("b", "ready");
    view.expect("b", "ready");
    view.expect("a", "parent");
    assert!(b.read("a").contains("last-good held second"));
    b.write("a", "fixed");
    view.expect("a", "fixed");
}

#[test]
fn default_json_gate_leaves_binary_updates_live_and_sigterm_cleans_up() {
    let p = Project::new(&[("src/data.json", "{}"), ("icon", "old\0image")]);
    let (mut a, mut b) = (p.agent("First"), p.agent("Second"));
    let mut good = Preview::new(&p, &["last-good"]);
    good.expect("icon", "old\0image");
    a.write("src/data.json", "{");
    b.write("icon", "new\0image");
    good.expect("icon", "new\0image");
    good.expect("src/data.json", "{}");
    a.write("src/data.json", "[]");
    good.expect("src/data.json", "[]");
    let pid = good.child.id().to_string();
    assert!(p.command("kill").args(["-TERM", &pid]).status().unwrap().success());
    assert_eq!(good.child.wait().unwrap().code(), Some(130));
    assert!(!good.root.exists());
    assert!(p.cfork(&["dev", "--list"]).is_empty());
}

#[test]
fn a_preview_repairs_a_read_only_replacement_with_the_wrong_mode() {
    use std::os::unix::fs::PermissionsExt;
    let p = Project::new(&[("a", "base")]);
    let view = Preview::new(&p, &["merged"]);
    let file = view.root.join("a");
    std::fs::set_permissions(&file, std::fs::Permissions::from_mode(0o555)).unwrap();
    wait_for(|| file.metadata().is_ok_and(|m| m.mode() & 0o777 == 0o444), Duration::from_secs(3));
}

#[test]
fn a_new_save_can_make_a_preview_file_nonexecutable_again() {
    use std::os::unix::fs::PermissionsExt;
    let p = Project::new(&[("a", "base")]);
    let view = Preview::new(&p, &["last-good"]);
    let save = |text, mode| {
        let tmp = p.root.join("a.tmp.1");
        std::fs::write(&tmp, text).unwrap();
        std::fs::set_permissions(&tmp, std::fs::Permissions::from_mode(mode)).unwrap();
        std::fs::rename(tmp, p.root.join("a")).unwrap();
        p.cfork(&["status"]);
        view.expect("a", text);
        assert_eq!(view.root.join("a").metadata().unwrap().mode() & 0o777, mode & 0o555);
    };
    save("script", 0o755);
    save("data", 0o644);
}

#[test]
fn default_gate_holds_missing_imports_and_removal_of_their_targets() {
    let base =
        "import 'uninstalled-package';\n// import './ghost'\nconst text = \"import './ghost'\";\n";
    let p = Project::new(&[
        ("src/page.ts", base),
        ("src/views/index.ts", "export const View = 1;"),
        (
            "tsconfig.json",
            r#"{
            // A generated path can fall back to source.
            "compilerOptions": {"baseUrl": ".", "paths": {"@/*": ["gen/*", "src/*"],}},
        }"#,
        ),
    ]);
    let mut a = p.agent("First");
    let mut b = p.agent("Second");
    let good = Preview::new(&p, &["last-good"]);
    let page = "import { UsersView } from './users-view';\nexport { View } from '@/views';";
    a.write("src/page.ts", page);
    b.write("marker", "one");
    good.expect("marker", "one");
    good.expect("src/page.ts", base);
    let users = "export const UsersView = 1;";
    a.write("src/users-view.tsx", users);
    good.expect("src/page.ts", page);
    good.expect("src/users-view.tsx", users);

    let alias = "export * from '@/widgets';\nimport './users-view.js';";
    a.write("src/page.ts", alias);
    b.write("marker", "two");
    good.expect("marker", "two");
    good.expect("src/page.ts", page);
    a.write("src/widgets/index.ts", "export const Widget = 1;");
    good.expect("src/page.ts", alias);

    a.bash("rm src/widgets/index.ts");
    assert!(!p.exists("src/widgets/index.ts"));
    b.write("marker", "three");
    good.expect("marker", "three");
    good.expect("src/widgets/index.ts", "export const Widget = 1;");
    a.write("src/page.ts", base);
    good.expect("src/page.ts", base);
    wait_for(|| !good.root.join("src/widgets/index.ts").exists(), Duration::from_secs(5));
}
