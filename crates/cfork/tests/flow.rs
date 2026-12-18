//! Drives hooks and command line the way Claude Code does, on temporary repositories.

mod harness;
use harness::{Project, wait_for};
use std::process::Command;
use std::time::Duration;

const PRICE: &str = "def total(items):\n    s = 0\n    for i in items:\n        s += i.price\n    return s\n\n\ndef label(item):\n    return item.name\n";

fn shop() -> Project {
    Project::new(&[
        ("src/price.py", PRICE),
        ("src/cart.py", "from price import total\n\nitems = []\n"),
        (".gitignore", "build/\n"),
    ])
}

#[test]
fn two_agents_in_one_file() {
    let p = shop();
    let (mut a, mut b) = (p.agent("Add quantities to the cart"), p.agent("Round totals"));
    a.read("src/price.py");
    b.read("src/price.py");
    a.edit("src/price.py", "s += i.price\n", "s += i.price * i.qty\n");
    // The text B replaces is still there, so the harness lets it through.
    let seen = b.edit("src/price.py", "    return s\n", "    return round(s, 2)\n");
    let text = p.file("src/price.py");
    assert!(text.contains("i.price * i.qty") && text.contains("round(s, 2)"), "{text}");
    // B is told what changed next to its line instead of having to read the file again.
    assert!(seen.contains("+        s += i.price * i.qty"), "{seen}");
    assert!(seen.contains("add-quantities-cart"), "{seen}");
    assert!(!seen.contains("Read it before edits"), "{seen}");
    // And A about B, with its next call of any kind; about its own edit nobody tells it.
    let seen = a.bash("true");
    assert!(seen.contains("+    return round(s, 2)"), "{seen}");
    assert!(!seen.contains("+        s += i.price * i.qty"), "{seen}");
    assert_eq!(a.bash("true"), "");
    assert!(p.cfork(&["why", "src/price.py:4"]).contains("add-quantities-cart"));
    assert!(p.cfork(&["why", "src/price.py:5"]).contains("round-totals"));
    assert!(p.cfork(&["why", "src/price.py:1"]).contains("base"), "from the commit");
    let diff = p.cfork(&["diff", "round-totals"]);
    assert!(diff.contains("+    return round(s, 2)") && !diff.contains("qty"), "{diff}");
}

#[test]
fn a_refused_edit_is_applied_to_the_copy_that_was_read() {
    let p = shop();
    let (mut a, mut b) = (p.agent("First"), p.agent("Second"));
    a.read("src/price.py");
    b.read("src/price.py");
    a.edit("src/price.py", "    s = 0\n", "    s = Decimal(0)\n");
    // Context that A changed. The harness refuses and says to read again.
    let seen = b.edit(
        "src/price.py",
        "    s = 0\n    for i in items:\n        s += i.price\n",
        "    s = 0\n    for i in items:\n        s += i.price * i.qty\n",
    );
    assert!(seen.contains("tool_use_error") && seen.contains("Ignore the tool's error"), "{seen}");
    assert!(seen.contains("+    s = Decimal(0)"), "{seen}");
    let text = p.file("src/price.py");
    assert!(text.contains("Decimal(0)") && text.contains("i.price * i.qty"), "{text}");
    assert!(p.cfork(&["log"]).contains("recovered"));
    // A mistake of the model stays a mistake.
    let seen = b.edit("src/price.py", "no such text", "x");
    assert!(seen.contains("tool_use_error") && !seen.contains("clusterfork"), "{seen}");
}

#[test]
fn a_stale_write_keeps_what_others_did() {
    let p = shop();
    let (mut a, mut b) = (p.agent("First"), p.agent("Second"));
    a.read("src/price.py");
    b.read("src/price.py");
    a.edit("src/price.py", "    return s\n", "    return round(s, 2)\n");
    b.write("src/price.py", &PRICE.replace("i.price", "i.price * i.qty"));
    let text = p.file("src/price.py");
    assert!(text.contains("round(s, 2)") && text.contains("i.price * i.qty"), "{text}");
}

#[test]
fn a_clash_is_told_to_both_and_settled() {
    let p = shop();
    let (mut a, mut b) = (p.agent("First"), p.agent("Second"));
    a.read("src/price.py");
    b.read("src/price.py");
    a.edit("src/price.py", "i.price\n", "i.price * i.qty\n");
    let seen = b.edit("src/price.py", "s += i.price\n", "s += i.price * i.quantity\n");
    assert!(seen.contains("clash") && seen.contains("i.price * i.qty\n"), "{seen}");
    assert!(seen.contains("i.price * i.quantity"), "{seen}");
    assert!(p.file("src/price.py").contains("i.qty"));
    let seen = a.bash("true");
    assert!(seen.contains("was asked to settle it"), "{seen}");
    let status = p.cfork(&["status"]);
    let id = status.split_whitespace().skip_while(|w| *w != "clash").nth(1).unwrap().to_string();
    assert!(p.fails(&["land", "second"]).contains("unsettled"));
    // Either way out settles it: an edit by someone who saw both ...
    b.edit("src/price.py", "i.price * i.qty\n", "i.price * (i.qty or i.quantity)\n");
    assert!(!p.cfork(&["status"]).contains("clash"), "{}", p.cfork(&["status"]));
    assert!(p.fails(&["yield", &id]).contains("no open clash"));
    // ... or yielding.
    a.read("src/price.py");
    b.read("src/price.py");
    a.edit("src/price.py", "item.name\n", "item.title\n");
    b.edit("src/price.py", "return item.name\n", "return item.label\n");
    let status = p.cfork(&["status"]);
    let id = status.split_whitespace().skip_while(|w| *w != "clash").nth(1).unwrap().to_string();
    b.bash_as_agent(&["yield", &id]);
    assert!(!p.cfork(&["status"]).contains("clash"));
    assert!(p.file("src/price.py").contains("item.title"));
}

#[test]
fn pages_that_only_share_a_name_stay_out_of_each_others_way() {
    let p = Project::new(&[("README.md", "# App\n")]);
    let mut a = p.agent("login page");
    let mut b = p.agent("start page");
    let page = |text: &str| {
        format!(
            "type Props = {{ id: string }}\n\nexport default function Page(props: Props) {{\n  return <p>{text}</p>\n}}\n"
        )
    };
    a.write("app/login/page.tsx", &page("Login"));
    b.write("app/page.tsx", &page("Start"));
    let new = "export default async function Page(props: Props)";
    a.edit("app/login/page.tsx", "export default function Page(props: Props)", new);
    let said = b.bash("true");
    assert!(!said.contains("app/login/page.tsx"), "{said}");
}

#[test]
fn definitions_reach_those_who_use_them() {
    let p = shop();
    let (mut a, mut b) = (p.agent("Change pricing"), p.agent("Build checkout"));
    b.write("src/checkout.py", "from price import total\n\nprint(total([]))\n");
    a.read("src/price.py");
    a.edit("src/price.py", "def total(items):", "def total(items, tax):");
    let seen = b.bash("true");
    assert!(seen.contains("-def total(items):\n+def total(items, tax):"), "{seen}");
    // A change inside the function is none of B's business.
    a.edit("src/price.py", "    s = 0\n", "    s = 0.0\n");
    assert_eq!(b.bash("true"), "");
}

#[test]
fn presence_and_messages() {
    let p = shop();
    let (mut a, mut b) = (p.agent("Change pricing"), p.agent("Build checkout"));
    a.read("src/price.py");
    a.edit("src/price.py", "    s = 0\n", "    s = 0.0\n");
    assert!(!b.read("src/price.py").contains("also changing"), "it only reads");
    let seen = b.edit("src/price.py", "    return item.name\n", "    return item.title\n");
    let note =
        "change-pricing is also changing src/price.py (line 2). Their task: \"Change pricing\"";
    assert!(seen.contains(note), "{seen}");
    assert!(!b.read("src/price.py").contains("also changing"), "once is enough");
    let mut c = p.agent("Round totals");
    c.read("src/price.py");
    c.edit("src/price.py", "    return s\n", "    return round(s)\n");
    let seen = b.edit("src/price.py", "    return item.title\n", "    return item.label\n");
    assert!(!seen.contains("round-totals"), "also for somebody else: {seen}");
    a.bash_as_agent(&["tell", "build-checkout", "total() returns a float now"]);
    let seen = b.bash("true");
    assert!(seen.contains("message from change-pricing: total() returns a float now"), "{seen}");
    // A message that comes after the last step holds the turn once.
    a.bash_as_agent(&["tell", "all", "one more thing"]);
    assert!(b.stop().contains("one more thing"));
    assert_eq!(b.stop(), "");
    assert!(p.fails(&["tell", "nobody", "x"]).contains("there are:"));
}

/// The new one was taken for a change of the old one, and that clashed with the deletion.
#[test]
fn who_deletes_a_file_can_make_it_again() {
    let p = shop();
    let mut a = p.agent("First");
    a.bash("cat > scratch.ts <<'E'\nimport a;\nuse(1);\nend;\nE");
    a.read("scratch.ts");
    a.bash("rm -f scratch.ts");
    let new = "import a;\nuse(2);\nend;\n";
    assert!(!a.bash(&format!("cat > scratch.ts <<'E'\n{new}E")).contains("clash"));
    assert_eq!(p.file("scratch.ts"), new);
    let status = p.cfork(&["status"]);
    assert!(!status.contains("clash"), "{status}");
}

/// Agents waited for a build that failed only at somebody else's half-finished lines.
#[test]
fn a_build_that_others_break_need_not_stop_anybody() {
    let p = shop();
    let (mut a, mut b) = (p.agent("First"), p.agent("Second"));
    a.write("src/live.go", "package src\n\nvar x = missing\n");
    b.write("src/mine.go", "package src\n\nvar y = 1\n");
    b.bash("true");
    assert!(!b.bash("grep -n missing src/live.go /dev/null").contains("--mine"), "no build");
    let build = "echo 'src/live.go:3:9: undefined: missing'";
    let said = b.bash(build);
    assert!(said.contains("src/live.go:3") && said.contains("unfinished work of first"), "{said}");
    assert!(said.contains("`cfork check --mine -- <command>`"), "{said}");
    assert!(!b.bash(build).contains("--mine"), "once is enough");
    assert!(!a.bash(build).contains("--mine"), "its own");
    let c = p.agent("Third");
    assert!(c.bash("echo 'src/live.go(3,9): error TS2304: no'").contains("--mine"));
    p.cfork(&["land", "first", "-m", "Live"]);
    assert!(!p.agent("Fourth").bash(build).contains("--mine"), "committed");
}

/// Six subagents of one agent shared its branch, and "mine" was the work of all of them.
#[test]
fn a_subagent_that_others_break_goes_on_with_its_own_work() {
    let p = shop();
    let main = p.agent("Main");
    let (mut a, mut b) = (main.subagent("helper"), main.subagent("helper"));
    a.write("src/live.go", "package src\n\nvar x = missing\n");
    b.write("src/mine.go", "package src\n\nvar y = 1\n");
    let build = "echo 'src/live.go:3:9: undefined: missing'";
    let said = b.bash(build);
    assert!(said.contains("unfinished work of main/helper") && said.contains("--mine"), "{said}");
    assert!(!a.bash(build).contains("--mine"), "its own");
    assert!(main.bash(build).contains("unfinished work of main/helper"));
    let said = b.bash("cfork check --mine -- 'ls src'");
    assert!(said.contains("mine.go") && !said.contains("live.go"), "{said}");
    let said = main.bash("cfork check --mine -- 'ls src'");
    assert!(!said.contains("mine.go") && !said.contains("live.go"), "{said}");
    let said = main.bash("cfork check --mine --with-subagents -- 'ls src'");
    assert!(said.contains("mine.go") && said.contains("live.go"), "{said}");
    let said = main.bash("cfork check --without helper -- 'ls src'");
    assert!(said.contains("mine.go") && !said.contains("live.go"), "{said}");
}

/// A new version pinned all over the project, with `xargs`, while others ran something.
#[test]
fn what_xargs_passes_on_has_an_author() {
    let p = Project::new(&[
        ("go.mod", "module app\n\ngo 1.27.2\n"),
        ("ci/build.yml", "go: 1.27.2\n"),
        ("Dockerfile", "FROM golang:1.27.2\n"),
    ]);
    let (a, b) = (p.agent("Pins"), p.agent("Suite"));
    let other = b.start("./run-suite.sh; go vet ./...; sleep 1");
    let pin = a.start(
        "./renew.sh; grep -rl '1\\.27\\.2' go.mod Dockerfile ci | xargs sed -i 's/1\\.27\\.2/1.27.5/g'; sleep 0.5",
    );
    a.finish(pin);
    b.finish(other);
    assert!(p.file("ci/build.yml").contains("1.27.5"));
    for file in ["go.mod", "ci/build.yml", "Dockerfile"] {
        let log = p.cfork(&["log", file]);
        assert!(log.contains("  pins  ") && !log.contains("inferred"), "{log}");
    }
}

/// "All" left out the subagents, and for one of them it meant only whoever had started it.
#[test]
fn a_message_to_all() {
    let p = shop();
    let (mut a, mut b) = (p.agent("First"), p.agent("Second"));
    let (mut one, mut two) = (a.subagent("Worker"), a.subagent("Worker"));
    for agent in [&mut a, &mut b, &mut one, &mut two] {
        agent.read("src/price.py");
    }
    one.bash_as_agent(&["tell", "all", "I rename total()"]);
    assert!(two.bash("true").contains("I rename total()"));
    assert!(b.bash("true").contains("I rename total()"));
    assert!(!one.bash("true").contains("I rename total()"));
    assert!(!a.bash("true").contains("I rename total()"));
    a.bash_as_agent(&["tell", "all", "Lunch"]);
    assert!(one.bash("true").contains("Lunch") && two.bash("true").contains("Lunch"));
    assert!(b.bash("true").contains("Lunch") && !a.bash("true").contains("Lunch"));
}

#[test]
fn shell_commands() {
    let p = shop();
    let (a, b) = (p.agent("First"), p.agent("Second"));
    a.bash("sed -i 's/i.price/i.price * 2/' src/price.py && mkdir -p build && echo x > build/out");
    assert!(p.cfork(&["why", "src/price.py:4"]).contains("by first"));
    let log = p.cfork(&["log"]);
    assert!(!log.contains("build/out created"), "ignored files are not logged: {log}");
    // Two at once, each naming its file.
    let (x, y) =
        (a.start("sed -i s/items/rows/ src/cart.py"), b.start("sed -i s/name/title/ src/price.py"));
    a.finish(x);
    b.finish(y);
    assert!(p.cfork(&["why", "src/cart.py:3"]).contains("by first"));
    assert!(p.cfork(&["why", "src/price.py:9"]).contains("by second"));
    // Two at once, and nothing to tell whose it is.
    let (x, y) = (a.start("./make.sh things"), b.start("./make.sh more"));
    p.put("src/made.py", "made = 1\n");
    a.finish(x);
    b.finish(y);
    let log = p.cfork(&["log"]);
    assert!(log.contains("unattributed  src/made.py created"), "{log}");
    // Deleting, moving, and the executable bit.
    a.bash("git mv src/cart.py src/basket.py && rm src/made.py && chmod +x src/price.py");
    let log = p.cfork(&["log", "first"]);
    assert!(log.contains("moved to src/basket.py") && log.contains("src/made.py deleted"), "{log}");
    assert!(!p.exists("src/cart.py") && p.exists("src/basket.py"));
}

#[test]
fn a_patch_says_whether_a_new_file_can_be_run() {
    let p = shop();
    let a = p.agent("First");
    a.bash("printf 'echo hi\\n' > run.sh && chmod +x run.sh && echo text > notes.txt");
    let diff = p.cfork(&["diff", "first"]);
    let mode = |path: &str| {
        let head = format!("diff --git a/{path} b/{path}\n");
        diff.split(&head).nth(1).and_then(|d| d.lines().next()).unwrap_or_default().to_string()
    };
    assert_eq!(mode("run.sh"), "new file mode 100755", "{diff}");
    assert_eq!(mode("notes.txt"), "new file mode 100644", "{diff}");
}

#[test]
fn files_written_by_several_shells_at_once() {
    let p = Project::new(&[("README.md", "# App\n")]);
    let (a, b) = (p.agent("tasks page"), p.agent("notes page"));
    let script = |me: &str| {
        format!(
            "mkdir -p lib app\ncat > lib/{me}.ts <<'E'\nexport const {me} = `${{1}}`\nE\n\
             cat > {me}.json <<'E'\n{{ \"include\": [\"**/*.ts\", \"lib\"] }}\nE\n\
             echo '{me} is done' > app/{me}.txt\nsleep 0.3\ncat lib/*.ts > /dev/null"
        )
    };
    let runs = (a.start(&script("tasks")), b.start(&script("notes")));
    a.finish(runs.0);
    b.finish(runs.1);
    for me in ["tasks", "notes"] {
        let log = p.cfork(&["log", &format!("{me}-page")]);
        for file in [format!("lib/{me}.ts"), format!("{me}.json"), format!("app/{me}.txt")] {
            assert!(log.contains(&file), "{file} in {log}");
        }
    }
    assert!(!p.cfork(&["status"]).contains("unattributed"));
    // A formatter that one starts while the other does something else.
    let run = b.start("python -c 'import time; print(\"lib/notes.ts\"); time.sleep(0.4)'");
    a.bash("npx prettier --write .; printf 'export const tasks = `${1}`;\\n' > lib/tasks.ts");
    b.finish(run);
    assert!(p.cfork(&["why", "lib/tasks.ts:1"]).contains("by tasks-page"));
    let report = p.cfork(&["report"]);
    assert!(report.contains("2 agents") && !report.contains("unclear"), "{report}");
}

#[test]
fn a_stale_script_does_not_take_lines_back() {
    let p = shop();
    let (a, mut b) = (p.agent("First"), p.agent("Second"));
    b.read("src/price.py");
    // A's script reads the file, then B changes it, then the script writes its version.
    let run = a.start("python rewrite.py");
    let old = p.file("src/price.py");
    b.edit("src/price.py", "    return s\n", "    return round(s, 2)\n");
    p.put("src/price.py", &old.replace("i.price", "i.price * i.qty"));
    a.finish(run);
    let text = p.file("src/price.py");
    assert!(text.contains("round(s, 2)") && text.contains("i.qty"), "{text}");
}

#[test]
fn a_persons_editor() {
    let p = shop();
    let mut a = p.agent("First");
    a.read("src/price.py");
    a.edit("src/price.py", "    s = 0\n", "    s = 0.0\n");
    p.put("src/price.py", &p.file("src/price.py").replace("return s", "return s or None"));
    // Found without any hook or command.
    wait_for(|| p.log_text().contains("s or None"), Duration::from_secs(60));
    let why = p.cfork(&["why", "src/price.py:5"]);
    assert!(why.contains("(human)"), "{why}");
    let seen = a.bash("true");
    assert!(seen.contains("return s or None") && seen.contains("(human)"), "{seen}");
    // Putting an old version back is meant, not a stale copy.
    p.put("src/price.py", PRICE);
    p.cfork(&["status"]);
    std::thread::sleep(Duration::from_millis(200));
    assert_eq!(p.file("src/price.py"), PRICE);
}

#[test]
fn an_external_save_right_before_an_edit_is_kept() {
    let p = shop();
    let mut a = p.agent("First");
    a.read("src/price.py");
    let call = a.before_edit("src/price.py", "    s = 0\n", "    s = 0.0\n");
    p.put("src/price.py", &p.file("src/price.py").replace("item.name", "item.title"));
    a.after_edit(call);
    let text = p.file("src/price.py");
    assert!(text.contains("s = 0.0") && text.contains("item.title"), "{text}");
    let why = p.cfork(&["why", "src/price.py:9"]);
    assert!(why.contains("(human)"), "{why}");
    assert!(p.cfork(&["why", "src/price.py:2"]).contains("by first"));
}

#[test]
fn hiding_changes_the_folder() {
    let p = shop();
    let (mut a, mut b) = (p.agent("First"), p.agent("Second"));
    a.read("src/price.py");
    a.edit("src/price.py", "    s = 0\n", "    s = 0.0\n");
    a.write("src/new.py", "new = 1\n");
    b.read("src/price.py");
    b.edit("src/price.py", "    return item.name\n", "    return item.title\n");
    p.cfork(&["hide", "first"]);
    let text = p.file("src/price.py");
    assert!(text.contains("s = 0\n") && text.contains("item.title"), "{text}");
    assert!(!p.exists("src/new.py"));
    // Its agent is told and goes on in a copy of its own.
    let seen = a.bash("echo 'more = 2' >> src/new.py");
    assert!(seen.contains("took your branch out"), "{seen}");
    a.edit("src/price.py", "s = 0.0\n", "s = 1.0\n");
    assert!(!p.exists("src/new.py"));
    assert!(p.file("src/price.py").contains("s = 0\n"));
    p.cfork(&["unhide", "first"]);
    assert_eq!(p.file("src/new.py"), "new = 1\nmore = 2\n");
    let text = p.file("src/price.py");
    assert!(text.contains("s = 1.0\n") && text.contains("item.title"), "{text}");
    // Work that others built on takes theirs along, after asking.
    b.read("src/new.py");
    b.edit("src/new.py", "new = 1\n", "new = 1\nbelow = 3\n");
    assert!(p.fails(&["hide", "first"]).contains("second"));
    p.cfork(&["hide", "first", "--yes"]);
    assert!(!p.exists("src/new.py"));
    p.cfork(&["unhide", "first"]);
    assert!(p.file("src/new.py").contains("below = 3"));
}

#[test]
fn a_private_attempt() {
    let p = shop();
    let (mut a, mut b) = (p.agent("First"), p.agent("Second"));
    let said = a.bash_as_agent(&["try", "--hidden", "bold idea"]);
    assert!(said.contains("bold-idea"), "{said}");
    a.read("src/price.py");
    a.edit("src/price.py", "    s = 0\n", "    s = 42\n");
    assert_eq!(p.file("src/price.py"), PRICE);
    b.read("src/price.py");
    assert_eq!(b.edit("src/price.py", "item.name", "item.title").matches("42").count(), 0);
    p.cfork(&["unhide", "bold-idea"]);
    let text = p.file("src/price.py");
    assert!(text.contains("s = 42") && text.contains("item.title"), "{text}");
}

#[test]
fn landing() {
    let p = shop();
    let (mut a, mut b) = (p.agent("First"), p.agent("Second"));
    a.read("src/price.py");
    b.read("src/price.py");
    a.edit("src/price.py", "    s = 0\n", "    s = 0.0\n");
    a.write("src/new.py", "new = 1\n");
    b.edit("src/price.py", "    return item.name\n", "    return item.title\n");
    // Something staged by the user, which is nobody's business.
    p.put("notes.txt", "mine\n");
    p.git(&["add", "notes.txt"]);
    let before = p.tree();
    let failed = p.fails(&["land", "first", "--test", "grep -q title src/price.py"]);
    assert!(failed.contains("not landed"), "B's line is not in A's tree: {failed}");
    let said =
        p.cfork(&["land", "first", "-m", "Use floats", "--test", "grep -q 0.0 src/price.py"]);
    assert!(said.contains("Landed first"), "{said}");
    assert_eq!(p.tree(), before, "the folder is as it was");
    let show = p.git(&["show", "--format=%s", "HEAD"]);
    assert!(show.starts_with("Use floats") && show.contains("+    s = 0.0"), "{show}");
    assert!(!show.contains("title") && !show.contains("notes.txt"), "{show}");
    assert_eq!(p.git(&["diff", "--cached", "--name-only"]), "notes.txt\n");
    assert_eq!(p.git(&["diff", "--name-only"]), "src/price.py\n");
    // The other branch builds on it and lands next; a third edit goes on from there.
    a.edit("src/price.py", "    s = 0.0\n", "    s = 0.5\n");
    p.cfork(&["land", "second"]);
    let show = p.git(&["show", "HEAD"]);
    assert!(show.contains("+    return item.title") && !show.contains("0.5"), "{show}");
    p.cfork(&["land", "first"]);
    assert_eq!(p.git(&["diff", "HEAD", "--", "src"]), "");
    assert!(p.fails(&["land", "first"]).contains("nothing"));
    p.restart();
    assert_eq!(p.tree(), before.replace("s = 0.0", "s = 0.5"));
    p.sound();
}

#[test]
fn a_tree_to_test_has_its_own_modules() {
    let p = shop();
    p.put("node_modules/.pnpm/lib/index.js", "1\n");
    p.put("node_modules/.modules.yaml", "one\n");
    p.command("ln").args(["-s", ".pnpm/lib", "node_modules/lib"]).status().unwrap();
    let mut a = p.agent("First");
    a.write("src/new.py", "new = 1\n");
    // As Turbopack wants it: nothing in there leads out of the folder.
    // Somebody ran `ln -s` once too often. In the copy that would lead back to the original.
    let link = p.root.join("node_modules");
    std::os::unix::fs::symlink(&link, link.join("node_modules")).unwrap();
    let real = "test ! -L node_modules && test ! -e node_modules/node_modules && realpath node_modules/lib/index.js | grep -q \"^$PWD/\"";
    let grep = |what: &str| format!("{real} && grep -q {what} node_modules/lib/index.js");
    p.cfork(&["check", "--", &format!("{} && echo 2 > node_modules/lib/index.js", grep("1"))]);
    assert_eq!(p.file("node_modules/lib/index.js"), "1\n", "nobody else's business");
    p.cfork(&["check", "--", &grep("2")]);
    // After an install there is a new copy.
    p.put("node_modules/.modules.yaml", "two\n");
    p.put("node_modules/lib/index.js", "3\n");
    p.cfork(&["check", "--", &grep("3")]);
    p.cfork(&["land", "first", "--test", &grep("3")]);
}

#[test]
fn landing_takes_what_it_builds_on() {
    let p = shop();
    let (mut a, mut b) = (p.agent("First"), p.agent("Second"));
    a.write("src/new.py", "one = 1\n");
    b.read("src/new.py");
    b.edit("src/new.py", "one = 1\n", "one = 1\ntwo = 2\n");
    let said = p.cfork(&["land", "second"]);
    assert!(said.contains("by first"), "{said}");
    assert_eq!(p.git(&["show", "HEAD:src/new.py"]), "one = 1\ntwo = 2\n");
    assert!(a.bash("true").contains("includes edits of yours"));
}

/// Two long scripts at once that both name the file. The new lines stand in one of them.
#[test]
fn new_lines_in_a_command_say_whose_they_are() {
    let p = shop();
    let (a, b) = (p.agent("First"), p.agent("Second"));
    let script = |wait: &str, text: &str| {
        format!(
            "sleep {wait}; python3 - <<'E'\np='src/price.py'; s=open(p).read()\n\
             s+=\"\"\"\n{text}\n\"\"\"\nopen(p,'w').write(s)\nE\nsleep 0.8"
        )
    };
    let tax = "    return round(item.price * 1.19, 2)";
    let name = "    return item.name.strip().title()";
    let (x, y) = (a.start(&script("0", tax)), b.start(&script("0.4", name)));
    a.finish(x);
    b.finish(y);
    let log = p.cfork(&["log"]);
    assert!(!log.contains("unattributed"), "{log}");
    let file = p.file("src/price.py");
    for (line, who) in [(tax, "first"), (name, "second")] {
        let at = file.lines().position(|l| l == line).expect(&file) + 1;
        let why = p.cfork(&["why", &format!("src/price.py:{at}")]);
        assert!(why.contains(&format!("by {who}")), "{why}");
    }
    p.sound();
}

/// An agent's commit once lacked eight of its files and said nothing.
#[test]
fn landing_names_what_it_leaves_out() {
    let p = shop();
    let (mut a, mut b) = (p.agent("First"), p.agent("Second"));
    a.write("src/new.py", "one = 1\n");
    b.write("src/other.py", "two = 2\n");
    let (x, y) = (a.start("./make.sh things"), b.start("./make.sh more"));
    p.put("src/made.py", "made = 1\n");
    p.cfork(&["status"]);
    a.finish(x);
    b.finish(y);
    p.put("docs/note.md", "by hand\n");
    p.cfork(&["status"]);
    let failed = p.fails(&["land", "first"]);
    assert!(failed.contains("not landed") && failed.contains("src/made.py (e"), "{failed}");
    assert!(!failed.contains("note.md"), "{failed}");
    // Not the agent's. It is said, and nothing is taken along.
    let said = p.cfork(&["land", "first", "--leave"]);
    assert!(said.contains("src/made.py (e") && said.contains("docs/note.md (e"), "{said}");
    assert_eq!(p.git(&["show", "--format=", "--name-only", "HEAD"]), "src/new.py\n");
    // Another agent's edit cannot be taken that way.
    let failed = p.fails(&["land", "first", "--with", "src/other.py"]);
    assert!(failed.contains("src/other.py has no unlanded edit"), "{failed}");
    let failed = p.fails(&["land", "first", "--with", "e2"]);
    assert!(failed.contains("e2 of second is not first's to commit yet"), "{failed}");
    let said = p.cfork(&["land", "second", "--with", "src/made.py"]);
    assert!(said.contains("2 files") && said.contains("docs/note.md"), "{said}");
    let show = p.git(&["show", "--format=", "--name-only", "HEAD"]);
    assert_eq!(show, "src/made.py\nsrc/other.py\n");
    // A script's edit that went to the person, after everything else is in.
    let said = p.cfork(&["land", "first", "--with", "docs/note.md"]);
    assert!(said.contains("1 file") && !said.contains("Left out"), "{said}");
    assert_eq!(p.git(&["status", "--porcelain", "src", "docs"]), "");
    p.sound();
}

#[test]
fn commits_made_by_hand() {
    let p = shop();
    let mut a = p.agent("First");
    a.read("src/price.py");
    a.edit("src/price.py", "    s = 0\n", "    s = 0.0\n");
    a.write("src/new.py", "new = 1\n");
    p.git(&["add", "src/price.py"]);
    p.git(&["commit", "-qm", "by hand"]);
    let status = p.cfork(&["status"]);
    assert!(status.contains("1 edit in src/new.py"), "{status}");
    p.cfork(&["land", "first"]);
    assert_eq!(p.git(&["show", "--format=", "--name-only", "HEAD"]), "src/new.py\n");
    // A pull, seen as Git's work and not as somebody's.
    p.git(&["commit", "-q", "--allow-empty", "-m", "mark"]);
    p.cfork(&["status"]);
    let old = p.file("src/price.py");
    p.git(&["reset", "-q", "--hard", "HEAD~2"]);
    let log = p.cfork(&["log"]);
    assert!(!p.exists("src/new.py") && log.contains("git  src/new.py deleted"), "{log}");
    assert_eq!(p.file("src/price.py"), old);
    p.sound();
}

/// Git writes files first and moves HEAD last. Here it takes its time in between.
#[test]
fn a_slow_git_is_not_taken_for_a_person() {
    let p = shop();
    let mut a = p.agent("First");
    a.read("src/price.py");
    a.edit("src/price.py", "    s = 0\n", "    s = 0.0\n");
    a.write("src/new.py", "new = 1\n");
    p.cfork(&["land", "first"]);
    p.put(".git/info/attributes", "price.py filter=slow\n");
    p.git(&["config", "filter.slow.smudge", "sleep 0.5; cat"]);
    p.put(
        ".git/hooks/reference-transaction",
        "#!/bin/sh\n[ \"$1\" = prepared ] && sleep 0.7\ntrue\n",
    );
    p.command("chmod").args(["+x", ".git/hooks/reference-transaction"]).status().unwrap();
    std::thread::scope(|s| {
        let git = s.spawn(|| p.git(&["reset", "-q", "--hard", "HEAD~1"]));
        // Others go on meanwhile, and so does the person in the editor.
        for i in 0..14 {
            a.write(&format!("src/more{i}.py"), &format!("more = {i}\n"));
            a.bash(&format!("echo 'x = {i}' > src/shell{i}.py"));
            p.put(&format!("docs/{i}.md"), "by hand\n");
            std::thread::sleep(std::time::Duration::from_millis(80));
        }
        git.join().unwrap();
    });
    let log = p.cfork(&["log", "-n", "100"]);
    assert!(log.contains("git  src/new.py deleted"), "{log}");
    assert!(log.contains("git  src/price.py +1 -1"), "{log}");
    assert!(!p.exists("src/new.py") && p.file("src/price.py").contains("    s = 0\n"));
    // Files, not events: one that was still empty when it was found is recorded twice.
    let of = |who: &str, path: &str| {
        let mark = format!("  {who}  {path}");
        let files = log.lines().filter_map(|l| l.split_once(&mark)?.1.split(' ').next());
        files.collect::<std::collections::BTreeSet<_>>().len()
    };
    assert_eq!((of("first", "src/more"), of("first", "src/shell")), (14, 14), "{log}");
    assert_eq!((of("hana", "docs/"), of("hana", "src/")), (14, 0), "{log}");
    p.sound();
}

#[test]
fn a_dirty_start_loses_nothing() {
    let p = Project::bare(&[
        ("a.txt", "one\ntwo\n"),
        ("b.txt", "b\n"),
        ("gone.txt", "x\n"),
        ("run.sh", "#!/bin/sh\n"),
    ]);
    p.put("a.txt", "one\nTWO\n");
    p.put("new.txt", "new\n");
    p.put("pic.bin", "\0\u{1}binary\0");
    p.put(".env.local", "secret\n");
    p.put(".gitignore", ".env.local\n");
    std::fs::remove_file(p.root.join("gone.txt")).unwrap();
    p.git(&["add", "new.txt"]);
    let (before, staged) = (p.tree(), p.git(&["diff", "--cached"]));
    p.cfork(&["init", "--no-instructions", "--no-codex"]);
    let settings = p.file(".claude/settings.local.json");
    std::fs::remove_dir_all(p.root.join(".claude")).unwrap();
    assert_eq!(p.tree(), before);
    p.put(".claude/settings.local.json", &settings);
    assert_eq!(p.git(&["diff", "--cached"]), staged);
    let log = p.cfork(&["log"]);
    for what in ["a.txt +1 -1", "new.txt created", "gone.txt deleted", "pic.bin"] {
        // What was there before is the start, not somebody's later work.
        let line = log.lines().find(|l| l.contains(what));
        assert!(line.is_some_and(|l| l.ends_with("(init)")), "{what}: {log}");
    }
    assert!(!log.contains(".env.local"), "{log}");
    p.cfork(&["land", "human", "-m", "wip"]);
    assert_eq!(p.git(&["show", "HEAD:a.txt"]), "one\nTWO\n");
    assert_eq!(p.git(&["status", "--short"]), "");
    p.sound();
}

#[test]
fn remove_and_eject() {
    let p = Project::bare(&[("a.txt", "one\n"), ("CLAUDE.md", "Be kind.\n")]);
    p.put(".claude/settings.local.json", "{\"model\":\"x\",\"hooks\":{\"Stop\":[{\"hooks\":[{\"type\":\"command\",\"command\":\"beep\"}]}]}}");
    p.put("t3.json", "{\n  \"iconPath\": \"i.svg\"\n}\n");
    let before = p.tree();
    p.cfork(&["init", "--t3", "--mcp"]);
    assert!(p.file("CLAUDE.md").starts_with("Be kind.\n\n<!-- clusterfork"));
    assert!(p.file("t3.json").contains("\"defaultThreadEnvMode\": \"local\""));
    assert!(p.file(".mcp.json").contains("cfork"));
    let settings = p.file(".claude/settings.local.json");
    assert!(
        settings.contains("beep")
            && settings.contains("cfork hook")
            && settings.contains("\"model\": \"x\"")
    );
    p.cfork(&["init", "--t3", "--mcp"]);
    assert_eq!(p.file(".claude/settings.local.json"), settings, "twice is once");
    p.cfork(&["init", "--remove"]);
    assert_eq!(p.tree(), before);
    // Changed in between: only ours goes.
    p.cfork(&["init"]);
    p.put("CLAUDE.md", &(p.file("CLAUDE.md") + "Be brief.\n"));
    let settings =
        p.file(".claude/settings.local.json").replace("\"model\": \"x\"", "\"model\": \"y\"");
    p.put(".claude/settings.local.json", &settings);
    let mut a = p.agent("First");
    a.read("a.txt");
    a.edit("a.txt", "one\n", "two\n");
    p.cfork(&["hide", "first"]);
    let said = p.cfork(&["eject"]);
    assert!(said.contains("hidden branch first"), "{said}");
    assert_eq!(p.file("CLAUDE.md"), "Be kind.\nBe brief.\n");
    let settings = p.file(".claude/settings.local.json");
    assert!(
        settings.contains("beep") && settings.contains("\"y\"") && !settings.contains("cfork"),
        "{settings}"
    );
    assert_eq!(p.file("a.txt"), "one\n");
    assert!(p.fails(&["status"]).contains("not set up"));
    let patch = said
        .lines()
        .find_map(|l| l.split_once(".patch").map(|l| format!("{}.patch", l.0)))
        .unwrap();
    p.git(&["apply", &patch]);
    assert_eq!(p.file("a.txt"), "two\n");
}

#[test]
fn killed_at_any_moment() {
    let p = shop();
    let mut a = p.agent("First");
    let mut b = p.agent("Second");
    for round in 0..12u64 {
        a.read("src/price.py");
        b.read("src/price.py");
        let old = p.file("src/price.py");
        let line = old.lines().nth(1).unwrap().to_string();
        let kill = {
            let pid = p.pid();
            std::thread::spawn(move || {
                std::thread::sleep(Duration::from_micros(round * 400));
                harness::kill(pid);
            })
        };
        a.edit("src/price.py", &format!("{line}\n"), &format!("    s = {round}\n"));
        b.edit("src/price.py", "    return item", &format!("    # {round}\n    return item"));
        kill.join().unwrap();
        let text = p.file("src/price.py");
        assert!(text.contains(&format!("    s = {round}\n")), "{text}");
        assert!(text.contains(&format!("    # {round}\n")), "{text}");
    }
    let text = p.file("src/price.py");
    let why = p.cfork(&["why", "src/price.py:2"]);
    assert_eq!(why.matches("by first").count(), 1, "{why}{}", p.cfork(&["log"]));
    p.restart();
    assert_eq!(p.file("src/price.py"), text);
    p.sound();
    // Files that changed while nobody was looking.
    p.cfork(&["stop"]);
    p.put("src/cart.py", "offline = True\n");
    let why = p.cfork(&["why", "src/cart.py:1"]);
    assert!(why.contains("(human)"), "{why}");
}

#[test]
fn a_subagent_has_a_branch_of_its_own() {
    let p = shop();
    let a = p.agent("First");
    let mut s = a.subagent("Explore");
    s.read("src/price.py");
    s.edit("src/price.py", "    s = 0\n", "    s = 0.0\n");
    assert!(p.cfork(&["why", "src/price.py:2"]).contains("by first/explore"));
    assert_eq!(a.bash("true"), "", "a main agent is not told of its own helpers");
    let status = p.cfork(&["status"]);
    assert!(status.contains("  first          0 edits"), "{status}");
    assert!(status.contains("  first/explore  1 edit in src/price.py"), "{status}");
}

#[test]
fn whole_folder_git_commands_are_turned_away() {
    let p = shop();
    let a = p.agent("First");
    let seen = a.bash("git add -A && git commit -m x");
    assert!(seen.contains("cfork land first"), "{seen}");
}

#[test]
fn mcp_tools() {
    let p = shop();
    let mut a = p.agent("First");
    let mut m = p.mcp("mcp-session");
    let text = m.call("read", serde_json::json!({ "path": "src/price.py" }));
    assert!(text.contains("2\t    s = 0"), "{text}");
    a.read("src/price.py");
    a.edit("src/price.py", "    s = 0\n", "    s = 0.0\n");
    let text = m.call(
        "edit",
        serde_json::json!({
            "path": "src/price.py",
            "old_string": "    s = 0\n    for i in items:\n        s += i.price\n",
            "new_string": "    s = 0\n    for i in items:\n        s += i.price * i.qty\n",
        }),
    );
    assert!(text.contains("edited") && text.contains("+    s = 0.0"), "{text}");
    let text = p.file("src/price.py");
    assert!(text.contains("s = 0.0") && text.contains("i.qty"), "{text}");
    assert!(m.call("status", serde_json::json!({})).contains("first"));
    assert!(
        m.call(
            "edit",
            serde_json::json!({ "path": "src/price.py", "old_string": "zzz", "new_string": "" })
        )
        .contains("not found")
    );
}

#[test]
fn a_person_can_empty_a_file() {
    let p = Project::new(&[("f", "base\n")]);
    let merged = p.watch("merged");
    let start = std::time::Instant::now();
    p.put("f", "");
    let batch = merged.next();
    assert!(start.elapsed() < Duration::from_secs(3));
    assert_eq!(batch["by"], "hana");
    assert_eq!(batch["files"][0]["path"], "f");
    assert_eq!(batch["files"][0]["removed"], false);
    p.restart();
    assert_eq!(p.file("f"), "");
}

/// It has read that somebody took it back, and writes it again all the same.
#[test]
fn an_older_version_written_again() {
    let p = shop();
    let mut a = p.agent("First");
    let old = p.file("src/price.py");
    let new = format!("{old}\nmore = 1\n");
    a.read("src/price.py");
    a.write("src/price.py", &new);
    p.put("src/price.py", &old);
    a.read("src/price.py");
    a.write("src/price.py", &new);
    assert_eq!(p.file("src/price.py"), new, "{}", p.cfork(&["log"]));
    p.sound();
}

/// A session keeps its server of these tools until it ends.
#[test]
fn the_tools_go_on_when_cfork_is_updated() {
    let p = shop();
    let program = p.root.parent().unwrap().join("home/bin/cfork-copy");
    let install = || {
        let new = program.with_extension("new");
        let mut copy = Command::new("cp");
        copy.args([env!("CARGO_BIN_EXE_cfork").as_ref(), new.as_os_str()]);
        assert!(copy.status().unwrap().success());
        std::fs::rename(&new, &program).unwrap();
    };
    install();
    let mut command = p.command(program.to_str().unwrap());
    command.env("CLAUDE_CODE_SESSION_ID", "some-session");
    let mut m = p.mcp_of(command);
    let mut edit = |old: &str, new: &str| {
        let args =
            serde_json::json!({ "path": "src/price.py", "old_string": old, "new_string": new });
        m.call("edit", args)
    };
    let said = edit("s = 0", "s = 1");
    assert!(p.file("src/price.py").contains("s = 1"), "{said}");
    for n in 2..4 {
        install();
        let said = edit(&format!("s = {}", n - 1), &format!("s = {n}"));
        assert!(p.file("src/price.py").contains(&format!("s = {n}")), "{said}");
    }
    let log = p.cfork(&["log"]);
    let by = |l: &str| l.split_whitespace().any(|w| w == "hana");
    assert!(log.lines().filter(|l| l.contains("src/price.py")).count() == 3, "{log}");
    assert!(!log.lines().any(by), "{log}");
    p.sound();
}

#[test]
fn watching_a_view() {
    let p = shop();
    let (mut a, b) = (p.agent("First"), p.agent("Second"));
    a.write("src/x.py", "x = 1\n");
    let merged = p.watch("merged");
    let first = p.watch("first");
    b.bash("echo y > src/y.py; echo z > src/z.py");
    // Usually one batch, unless the shell is held up between the two.
    let mut files: Vec<String> = Vec::new();
    while files.len() < 2 {
        let batch = merged.next();
        let paths = batch["files"].as_array().unwrap().iter().map(|f| f["path"].as_str().unwrap());
        files.extend(paths.map(String::from));
    }
    assert_eq!(files, ["src/y.py", "src/z.py"]);
    a.write("src/x.py", "x = 2\n");
    // B's files never were in this view.
    assert_eq!(first.next()["files"][0]["path"], "src/x.py");
    p.cfork(&["hide", "first"]);
    assert_eq!(merged.next()["files"][0]["path"], "src/x.py");
    let batch = merged.next();
    assert_eq!(batch["files"][0]["removed"], true);
}

#[test]
fn a_folder_made_anew() {
    let p = shop();
    p.cfork(&["status"]);
    let old = p.pid();
    std::fs::remove_dir_all(&p.root).unwrap();
    p.put("a.txt", "one\n");
    p.git(&["init", "-q", "-b", "main"]);
    p.cfork(&["init", "--no-instructions"]);
    assert!(p.cfork(&["log"]).contains("a.txt created"));
    wait_for(|| !harness::runs(&old), Duration::from_secs(60));
    assert!(p.cfork(&["log"]).contains("a.txt created"));
    p.sound();
}

/// Four agents start at once in a folder without a single commit.
#[test]
fn an_empty_repository() {
    let p = Project::empty();
    p.cfork(&["init", "--no-instructions"]);
    let (mut a, mut b) = (p.agent("Set up the app"), p.agent("Write the parser"));
    a.write("package.json", "{\n  \"name\": \"app\"\n}\n");
    b.write("lib/parse.ts", "export const parse = 1\n");
    let status = p.cfork(&["status"]);
    assert!(status.contains("no commit yet"), "{status}");
    let said = p.cfork(&["land", "parser"]);
    assert!(said.contains("1 file"), "{said}");
    assert_eq!(p.git(&["ls-tree", "-r", "--name-only", "HEAD"]), "lib/parse.ts\n");
    let said = p.cfork(&["land", "--all", "--unfinished", "-m", "Everything"]);
    assert!(said.contains("with the work of set-up-app"), "{said}");
    assert_eq!(p.git(&["status", "--short"]), "");
    assert!(p.git(&["log", "-1", "--format=%B"]).contains("Clusterfork-Branch: set-up-app"));
    p.restart();
    p.sound();
}

#[test]
fn the_same_new_file_twice() {
    let p = shop();
    let (mut a, mut b) = (p.agent("Add login"), p.agent("Add checkout"));
    a.write("lib/utils.ts", "export const cn = 1\n");
    let seen = b.write("lib/utils.ts", "export const money = 2\n");
    assert!(seen.contains("add-login created lib/utils.ts before you did"), "{seen}");
    assert!(seen.contains("   1  export const cn = 1"), "{seen}");
    assert_eq!(p.file("lib/utils.ts"), "export const cn = 1\n");
    // Told of it, B writes a file with both.
    let seen = b.write("lib/utils.ts", "export const cn = 1\nexport const money = 2\n");
    assert_eq!(p.file("lib/utils.ts"), "export const cn = 1\nexport const money = 2\n");
    assert!(!seen.contains("clash"), "{seen}");
    assert!(!p.cfork(&["status"]).contains("clash"), "{}", p.cfork(&["status"]));
    // The same content twice is no clash, and neither is an overwrite of what one has read.
    a.write("lib/a.ts", "1\n");
    assert!(!b.write("lib/a.ts", "1\n").contains("clash"));
    b.read("lib/a.ts");
    assert!(!b.write("lib/a.ts", "2\n").contains("clash"));
    assert_eq!(p.file("lib/a.ts"), "2\n");
    // An edit of one's own version before noticing.
    a.write("lib/b.ts", "export const a = 1\n");
    b.write("lib/b.ts", "export const b = 1\n");
    let seen =
        b.edit("lib/b.ts", "export const a = 1\n", "export const a = 1\nexport const b = 1\n");
    assert!(!seen.contains("clash"), "{seen}");
    assert!(!p.cfork(&["status"]).contains("clash"));
    p.sound();
}

#[test]
fn package_managers() {
    let p = Project::new(&[
        (
            "package.json",
            "{\n  \"dependencies\": {\n    \"next\": \"16\",\n    \"react\": \"19\"\n  }\n}\n",
        ),
        ("pnpm-lock.yaml", "next: 16\nreact: 19\n"),
        ("app/page.tsx", "export default 1\n"),
    ]);
    let (mut a, mut b) = (p.agent("Add login"), p.agent("Add charts"));
    a.read("package.json");
    b.read("package.json");
    // Two installs at once: the second started from the package.json of before the first.
    let (x, y) = (a.start("pnpm add jose"), b.start("pnpm add @visx/axis && pnpm install"));
    let old = p.file("package.json");
    p.put("package.json", &old.replace("    \"next\"", "    \"jose\": \"6\",\n    \"next\""));
    p.put("pnpm-lock.yaml", "jose: 6\nnext: 16\nreact: 19\n");
    let said = a.finish(x);
    assert!(!said.contains("pnpm-lock"), "{said}");
    p.put("package.json", &old.replace("    \"next\"", "    \"@visx/axis\": \"3\",\n    \"next\""));
    p.put("pnpm-lock.yaml", "visx: 3\nnext: 16\nreact: 19\n");
    // While that runs, a person saves a source file.
    p.put("app/page.tsx", "export default 2\n");
    let said = b.finish(y);
    assert!(said.contains("Run the install once more"), "{said}");
    let text = p.file("package.json");
    assert!(text.contains("jose") && text.contains("visx"), "{text}");
    assert_eq!(p.file("pnpm-lock.yaml"), "visx: 3\nnext: 16\nreact: 19\n", "as it was written");
    assert!(!p.cfork(&["status"]).contains("clash"));
    assert!(p.cfork(&["why", "app/page.tsx:1"]).contains("(human)"));
    assert!(p.cfork(&["why", "package.json:3"]).contains("by add-"));
}

/// As seen in a trial: both installs read the file before the other wrote it, everything was on
/// one line, and one of them had a formatter in the same command.
#[test]
fn two_installs_and_a_formatter() {
    let base = "{\"name\":\"desk\",\"dependencies\":{\"next\":\"16\",\"zod\":\"4\"}}\n";
    let with = |dev: &str| base.replace("}}", &format!("}},\"devDependencies\":{{{dev}}}}}"));
    let p = Project::new(&[("package.json", base), ("pnpm-lock.yaml", "next: 16\nzod: 4\n")]);
    let (a, b) = (p.agent("Set up"), p.agent("Build settings"));
    let x = a.start("pnpm add next zod\npnpm add -D typescript @types/node | tail -3");
    let y = b.start("pnpm add -D prettier; pnpm pkg set x=1; pnpm exec prettier --write .");
    p.put("package.json", &with("\"@types/node\":\"26\",\"typescript\":\"7\""));
    p.put("pnpm-lock.yaml", "next: 16\nzod: 4\n@types/node: 26\ntypescript: 7\n");
    p.cfork(&["status"]);
    p.put("package.json", &with("\"prettier\":\"3\""));
    p.put("pnpm-lock.yaml", "next: 16\nzod: 4\nprettier: 3\n");
    p.cfork(&["status"]);
    let both = with("\"@types/node\":\"26\",\"prettier\":\"3\",\"typescript\":\"7\"");
    assert_eq!(p.file("package.json"), both, "{}", p.cfork(&["log"]));
    a.finish(x);
    let said = b.finish(y);
    assert!(said.contains("Run the install once more"), "{said}");
    let log = p.cfork(&["log"]);
    for line in ["set-up  package.json", "set-up  pnpm-lock", "build-settings  package.json"] {
        assert!(log.contains(line), "{line} in {log}");
    }
    assert!(!log.contains("unattributed"), "{log}");
    // Two agents with the edit tool and an outdated view of it.
    let p = Project::new(&[("messages.json", "{\n  \"hi\": \"Hi\"\n}\n")]);
    let (mut a, mut b) = (p.agent("Login"), p.agent("Charts"));
    a.read("messages.json");
    b.read("messages.json");
    a.edit("messages.json", "\"Hi\"\n", "\"Hi\",\n  \"login\": \"Log in\"\n");
    b.edit("messages.json", "\"Hi\"\n", "\"Hi\",\n  \"chart\": \"Chart\"\n");
    let text = p.file("messages.json");
    let json: serde_json::Value = serde_json::from_str(&text).expect(&text);
    assert_eq!(json, serde_json::json!({ "hi": "Hi", "login": "Log in", "chart": "Chart" }));
    assert!(!p.cfork(&["status"]).contains("clash"));
    p.sound();
}

#[test]
fn changes_recorded_together_reach_each_others_authors() {
    let p = shop();
    let (mut a, mut b) = (p.agent("First"), p.agent("Second"));
    for i in 0..6 {
        a.read("src/price.py");
        b.edit("src/price.py", "    return item.name\n", "    x = 1\n    return item.name\n");
        // Both are found when B's hook looks, so they go into the log in one go.
        let run = a.start("python3 fix.py src/price.py");
        p.put("src/price.py", &p.file("src/price.py").replace("x = 1", &format!("y{i} = 2")));
        let mut seen = b.write(&format!("src/new{i}.py"), "new = 1\n");
        a.finish(run);
        seen.push_str(&b.bash("true"));
        assert!(seen.contains(&format!("+    y{i} = 2")), "{i}: {seen}");
    }
}

#[test]
fn a_formatter_over_everything() {
    let files: Vec<(String, String)> =
        (0..30).map(|i| (format!("src/f{i}.ts"), format!("const a = '{i}'\nfoo(a)\n"))).collect();
    let files: Vec<(&str, &str)> = files.iter().map(|(a, b)| (&a[..], &b[..])).collect();
    let p = Project::new(&files);
    let (a, mut b) = (p.agent("Tidy up"), p.agent("Port the pages"));
    for i in 0..30 {
        b.read(&format!("src/f{i}.ts"));
        b.edit(&format!("src/f{i}.ts"), "foo(a)", "bar(a)");
    }
    // B writes one file by its tool while A's formatter is at work.
    let run = a.start("pnpm exec prettier --write .");
    for i in 0..30 {
        let path = format!("src/f{i}.ts");
        p.put(&path, &p.file(&path).replace('\'', "\"").replace(")\n", ");\n"));
    }
    let mut seen = b.write("src/new.ts", "export {}\n");
    a.finish(run);
    seen.push_str(&b.bash("true"));
    let log = p.cfork(&["log", "-n", "100"]);
    assert!(seen.contains("only reformatted by tidy-up") && seen.len() < 600, "{seen}\n{log}");
    assert!(p.cfork(&["why", "src/new.ts:1"]).contains("by port-pages"));
    // B still has the old format in mind. The tool refuses; the edit arrives.
    let seen = b.edit("src/f3.ts", "const a = '3'\nbar(a)", "const a = '3'\nbar(a, 1)");
    assert!(seen.contains("tool_use_error"), "{seen}");
    assert!(p.file("src/f3.ts").contains("bar(a, 1)"), "{}\n{seen}", p.file("src/f3.ts"));
    p.sound();
}

#[test]
fn a_report() {
    let p = shop();
    let (mut a, mut b) = (p.agent("First"), p.agent("Second"));
    a.read("src/price.py");
    b.read("src/price.py");
    b.read("src/price.py");
    a.edit("src/price.py", "i.price\n", "i.price * i.qty\n");
    b.edit("src/price.py", "s += i.price\n", "s += i.price * i.quantity\n");
    a.bash_as_agent(&["tell", "second", "use qty"]);
    b.edit("src/price.py", "i.price * i.qty\n", "i.price * (i.qty or i.quantity)\n");
    let text = p.cfork(&["report"]);
    for want in [
        "3: 2 by edit tools, 1 recovered",
        "1 opened, 1 settled after",
        "1 message,",
        "1 edits by the tool, 0 of them",
        "3, 0 of a file read before that had changed, 1 where",
    ] {
        assert!(text.contains(want), "{want}: {text}");
    }
    let json: serde_json::Value = serde_json::from_str(&p.cfork(&["report", "--json"])).unwrap();
    assert!(json["clashes"][0]["settled"].as_i64() > json["clashes"][0]["opened"].as_i64());
    let hook = json["measures"].as_array().unwrap().iter().find(|m| m["kind"] == "hook").unwrap();
    assert!(hook["micros"].as_i64() >= hook["size"].as_i64(), "{hook}");
}

#[test]
fn a_private_attempt_survives_restart_before_its_first_edit() {
    let p = shop();
    let mut a = p.agent("First");
    a.bash_as_agent(&["try", "--hidden", "experiment"]);
    p.restart();
    a.write("private.py", "mine\n");
    assert!(!p.exists("private.py"));
    p.restart();
    p.cfork(&["unhide", "experiment"]);
    assert_eq!(p.file("private.py"), "mine\n");
}

#[test]
fn a_late_hook_keeps_the_write_and_the_later_deletion() {
    let p = shop();
    let a = p.agent("First");
    let file = p.root.join("gone.txt");
    let call = serde_json::json!({
        "tool_use_id": "late", "tool_name": "Write",
        "tool_input": {"file_path": file, "content": "short lived text\n"}
    });
    a.hook("PreToolUse", call.clone());
    p.put("gone.txt", "short lived text\n");
    std::fs::remove_file(file).unwrap();
    a.hook("PostToolUse", call);
    assert!(!p.exists("gone.txt"));
    let log = p.cfork(&["log"]);
    assert!(log.contains("first  gone.txt created"), "{log}");
    assert!(log.contains("hana  gone.txt deleted"), "{log}");
    assert!(p.log_text().contains("short lived text"));
}

#[test]
fn a_later_crlf_save_is_not_the_agents_write() {
    let p = Project::new(&[("f", "base\r\n")]);
    let a = p.agent("First");
    let call = serde_json::json!({
        "tool_use_id": "late", "tool_name": "Write",
        "tool_input": {"file_path": p.root.join("f"), "content": "agent\r\nbase\r\n"}
    });
    a.hook("PreToolUse", call.clone());
    p.put("f", "agent\r\nbase\r\nperson\r\n");
    a.hook("PostToolUse", call);
    assert_eq!(p.file("f"), "agent\r\nbase\r\nperson\r\n");
    assert!(p.cfork(&["why", "f:1"]).contains("by first"));
    assert!(p.cfork(&["why", "f:3"]).contains("(human)"));
}

#[test]
fn retrying_a_pre_hook_does_not_leave_a_second_pending_edit() {
    let p = shop();
    let a = p.agent("First");
    let call = serde_json::json!({
        "tool_use_id": "retry", "tool_name": "Write",
        "tool_input": {"file_path": p.root.join("f"), "content": "first\n"}
    });
    a.hook("PreToolUse", call.clone());
    p.restart();
    a.hook("PreToolUse", call.clone());
    p.put("f", "first\n");
    a.hook("PostToolUse", call);
    p.put("f", "later\n");
    assert!(p.cfork(&["why", "f:1"]).contains("(human)"));
}

#[test]
fn a_person_saves_between_two_overlapping_edits() {
    let p = Project::new(&[("f", "a\nb\nc\n")]);
    let a = p.agent("First");
    let b = p.agent("Second");
    let edit = |id: &str, old: &str, new: &str| {
        serde_json::json!({
            "tool_use_id": id, "tool_name": "Edit",
            "tool_input": {"file_path": p.root.join("f"), "old_string": old, "new_string": new}
        })
    };
    let mut first = edit("one", "a\n", "a\nfirst\n");
    let mut second = edit("two", "b\n", "b\nsecond\n");
    a.hook("PreToolUse", first.clone());
    b.hook("PreToolUse", second.clone());
    // The second tool reads the first's output before a person saves.
    // The watcher sees the combined file before either tool reports back.
    p.put("f", "a\nfirst\nb\nc\nperson\n");
    p.cfork(&["status"]);
    first["tool_response"]["originalFile"] = "a\nb\nc\n".into();
    a.hook("PostToolUse", first);
    p.put("f", "a\nfirst\nb\nsecond\nc\n");
    second["tool_response"]["originalFile"] = "a\nfirst\nb\nc\n".into();
    b.hook("PostToolUse", second);
    assert_eq!(p.file("f"), "a\nfirst\nb\nsecond\nc\nperson\n");
    assert!(p.cfork(&["why", "f:6"]).contains("(human)"));
}

#[test]
fn a_stopped_daemon_cannot_block_a_large_hook_write() {
    let p = shop();
    let a = p.agent("First");
    let text = "x".repeat(2 << 20);
    let call = serde_json::json!({
        "tool_use_id": "large", "tool_name": "Write",
        "tool_input": {"file_path": p.root.join("large"), "content": text}
    });
    let pid = p.pid();
    assert!(p.command("kill").args(["-STOP", &pid]).status().unwrap().success());
    p.put("large", &text);
    let start = std::time::Instant::now();
    a.hook("PostToolUse", call);
    harness::kill(pid);
    assert!(start.elapsed() < Duration::from_secs(10));
    // kill returns before the stopped process has necessarily closed its socket.
    let lock = std::fs::File::open(p.root.join(".git/cfork/lock")).unwrap();
    wait_for(
        || rustix::fs::flock(&lock, rustix::fs::FlockOperation::NonBlockingLockExclusive).is_ok(),
        Duration::from_secs(5),
    );
    drop(lock);
    assert!(p.cfork(&["log"]).contains("first  large created"));
    assert_eq!(p.file("large"), text);
}

#[test]
fn edit_rereads_during_truncate_and_reports_success_on_an_empty_file() {
    let p = Project::new(&[("f", "base\n")]);
    let mut a = p.agent("First");
    let edit = a.before_edit("f", "base", "changed");
    // Between validation and replacement an editor truncates the file.
    // The tool saves an unchanged empty string and reports success.
    let editor = std::fs::File::create(p.root.join("f")).unwrap();
    let said = a.after_edit(edit);
    drop(editor);
    assert!(!said.contains("clash"), "{said}");
    assert_eq!(p.file("f"), "changed\n");
    assert!(p.cfork(&["why", "f:1"]).contains("by first"));
}

#[test]
fn a_content_edit_can_undo_an_earlier_chmod_across_restarts() {
    use std::os::unix::fs::PermissionsExt;
    let p = shop();
    let file = p.root.join("src/price.py");
    std::fs::set_permissions(&file, std::fs::Permissions::from_mode(0o755)).unwrap();
    p.cfork(&["status"]);
    p.put("src/price.py.tmp.1", "updated\n");
    std::fs::rename(p.root.join("src/price.py.tmp.1"), &file).unwrap();
    p.cfork(&["status"]);
    p.restart();
    assert_eq!(std::fs::metadata(file).unwrap().permissions().mode() & 0o111, 0);
}

#[test]
fn deleting_the_last_file_in_a_hidden_checkout_while_offline() {
    let p = Project::new(&[("f", "base\n")]);
    let a = p.agent("First");
    a.bash_as_agent(&["try", "--hidden", "experiment"]);
    let args = serde_json::json!({
        "tool_use_id": "read", "tool_name": "Read",
        "tool_input": {"file_path": p.root.join("f")}
    });
    let pre = a.hook("PreToolUse", args);
    let at = pre["hookSpecificOutput"]["updatedInput"]["file_path"].as_str().unwrap();
    p.cfork(&["stop"]);
    std::fs::remove_file(at).unwrap();
    p.cfork(&["unhide", "experiment"]);
    assert!(!p.exists("f"));
}

#[test]
fn competing_shell_loops_keep_their_own_files() {
    let p = shop();
    let a = p.agent("Alpha");
    let c = p.agent("Charlie");
    let commands = [
        r#"P=src/app/a; cat > "$P/readme" <<'E'
alpha
E
for name in ui charts shell; do cat > "$P/sections/${name}.tsx" <<E
alpha $name
E
done
sed -i s/old/new/ src/app/a/page.tsx; rm -rf src/app/a/old; pnpm install; ./build"#,
        r#"P=src/app/x; mkdir -p $P/sections; for s in ui charts shell; do cat > $P/sections/$s.tsx <<E
charlie $s
E
done"#,
    ];
    // Keep both pre-hooks open while the watcher sees both sets of files.
    for (agent, id, command) in [(&a, "a", commands[0]), (&c, "c", commands[1])] {
        agent.hook(
            "PreToolUse",
            serde_json::json!({
                "tool_name": "Bash", "tool_use_id": id, "tool_input": {"command": command}
            }),
        );
    }
    for (dir, author) in [("x", "charlie"), ("a", "alpha")] {
        for name in ["ui", "charts", "shell"] {
            let path = format!("src/app/{dir}/sections/{name}.tsx");
            p.put(&path, &format!("{author} {name}\n"));
            let why = p.cfork(&["why", &format!("{path}:1")]);
            assert!(why.contains(&format!("by {author}")), "{path}: {why}");
        }
    }
}

#[test]
fn init_keeps_committed_instruction_blocks_through_eject() {
    let agents = "Before\n<!-- clusterfork:start -->\nTeam rules\n<!-- clusterfork:end -->\nAfter";
    let claude = "<!-- clusterfork:start -->\r\nAgent instructions\r\n<!-- clusterfork:end -->\r\n";
    let p = Project::bare(&[("AGENTS.md", agents), ("CLAUDE.md", claude)]);
    for _ in 0..2 {
        p.cfork(&["init"]);
        assert_eq!(p.file("AGENTS.md"), agents);
        assert_eq!(p.file("CLAUDE.md"), claude);
    }
    p.cfork(&["eject"]);
    assert_eq!(p.file("AGENTS.md"), agents);
    assert_eq!(p.file("CLAUDE.md"), claude);
    p.cfork(&["init"]);
    p.put("AGENTS.md", &format!("{agents}\nlocal note\n"));
    p.cfork(&["init", "--remove"]);
    assert_eq!(p.file("AGENTS.md"), format!("{agents}\nlocal note\n"));
}

#[test]
fn warn_about_a_session_using_the_cli_without_hooks() {
    let p = shop();
    let run = |session: &str, args: &[&str]| {
        let out = p
            .command("cfork")
            .args(args)
            .env("CLAUDE_CODE_SESSION_ID", session)
            .env("CFORK_BRANCH", session)
            .output()
            .unwrap();
        assert!(out.status.success(), "{out:?}");
        (String::from_utf8(out.stdout).unwrap(), String::from_utf8(out.stderr).unwrap())
    };
    let warning = "no hook events";
    for _ in 0..2 {
        assert!(!p.cfork(&["status"]).contains(warning));
        assert!(!p.cfork(&["doctor"]).contains(warning));
    }
    let (out, err) = run("outside", &["status"]);
    assert!(!out.contains(warning) && !err.contains(warning));
    assert!(!p.cfork(&["doctor"]).contains(warning));
    p.restart();
    let (_, err) = run("outside", &["tell", "human", "testing"]);
    assert!(err.contains(warning) && err.contains("outside"), "{err}");
    for command in ["status", "doctor"] {
        let out = p.cfork(&[command]);
        assert!(out.contains(warning) && out.contains("outside"), "{out}");
    }
    let (json, _) = run("outside", &["status", "--json"]);
    let status: serde_json::Value = serde_json::from_str(&json).unwrap();
    assert!(status["warnings"][0].as_str().unwrap().contains(warning));
    // A hook of any kind clears the warning even without the first prompt.
    use std::io::Write;
    let mut hook =
        p.command("cfork").arg("hook").stdin(std::process::Stdio::piped()).spawn().unwrap();
    let event =
        serde_json::json!({"hook_event_name":"SessionStart", "session_id":"outside", "cwd":p.root});
    writeln!(hook.stdin.take().unwrap(), "{event}").unwrap();
    assert!(hook.wait().unwrap().success());
    p.restart();
    assert!(!p.cfork(&["status"]).contains(warning));
    assert!(!p.cfork(&["doctor"]).contains(warning));
    assert!(!run("outside", &["log"]).1.contains(warning));
}

#[test]
fn an_opaque_shell_script_can_explain_some_saves_but_not_others() {
    let p = shop();
    let a = p.agent("First");
    // Simulate an active command whose writes our parser cannot see.
    let cmd = "echo $(opaque\ncat > $P/new.py <<E\nmade by script\nE";
    a.hook(
        "PreToolUse",
        serde_json::json!({
            "tool_name": "Bash", "tool_use_id": "opaque", "tool_input": {"command": cmd}
        }),
    );
    for (path, text, author) in [
        ("src/new.py", "computed\n", "by first"),
        ("src/generated.py", "made by script\n", "by first"),
        ("src/renew.py", "personal\n", "(human)"),
    ] {
        p.put(path, text);
        let why = p.cfork(&["why", &format!("{path}:1")]);
        assert!(why.contains(author), "{path}: {why}");
    }
}

#[test]
fn telling_someone_about_files_does_not_make_them_yours() {
    let p = shop();
    let (a, b) = (p.agent("Ann"), p.agent("Bob"));
    let tell = include_str!("fixtures/case4-A-tell.sh");
    let python = include_str!("fixtures/case4-B-python.sh");
    let run = |id: &str, command: &str| {
        serde_json::json!({
            "tool_name": "Bash", "tool_use_id": id, "tool_input": {"command": command}
        })
    };
    a.hook("PreToolUse", run("tell", tell));
    b.hook("PreToolUse", run("write", python));
    for name in ["users-view", "user-dialogs"] {
        let path = format!("src/app/dashboard/users/{name}.tsx");
        p.put(&path, "from the script\n");
        let why = p.cfork(&["why", &format!("{path}:1")]);
        assert!(why.contains("by bob"), "{path}: {why}");
    }
    p.put("docs/hand.md", "an unrelated note\n");
    let why = p.cfork(&["why", "docs/hand.md:1"]);
    assert!(why.contains("(human)"), "{why}");
    b.hook("PostToolUse", run("write", python));
    let path = "src/app/dashboard/users/users-view.tsx";
    p.put(path, "by hand\n");
    let why = p.cfork(&["why", &format!("{path}:1")]);
    assert!(why.contains("(human)"), "{why}");
}

#[test]
fn a_script_written_and_run_by_the_same_command() {
    let p = Project::new(&[("src/page.tsx", "<Panel/>"), ("docs/PORT.md", "Panel")]);
    let a = p.agent("Rename");
    let script = include_str!("fixtures/case3-rename-script.sh");
    a.hook(
        "PreToolUse",
        serde_json::json!({
            "tool_name": "Bash", "tool_use_id": "rename", "tool_input": {"command": script}
        }),
    );
    for (path, text, author) in [
        ("src/page.tsx", "<Surface/>", "by rename"),
        ("docs/PORT.md", "Surface", "by rename"),
        ("docs/personal.md", "my own notes", "(human)"),
    ] {
        p.put(path, text);
        let why = p.cfork(&["why", &format!("{path}:1")]);
        assert!(why.contains(author), "{path}: {why}");
    }
}

#[test]
fn a_line_an_agent_wrote_and_took_out_again_stays_out() {
    let p = Project::new(&[("u", "one\ntwo")]);
    let mut a = p.agent("First");
    a.write("u", "one\nthree");
    a.write("u", "zero\none\nthree");
    // Fewer lines away from what it wrote first than from what it wrote last.
    a.write("u", "other");
    assert_eq!(p.file("u"), "other");
}

/// A script that named some files in full and put the paths of others together: those counted as
/// the person's.
#[test]
fn every_file_of_one_script_is_its_agents() {
    let p = Project::new(&[
        ("lib/a.ts", "a\n"),
        ("src/ui/shell/menu.tsx", "menu\n"),
        ("src/ui/bar.tsx", "bar\n"),
        ("src/ui/page.tsx", "page\n"),
    ]);
    let (a, b) = (p.agent("First"), p.agent("Second"));
    let other = b.start("sleep 1; cat lib/a.ts");
    a.bash(
        "python3 - <<'E'\ndef put(p, t): open(p, 'w').write(t)\nC = 'src/ui/'\n\
         put('lib/a.ts', 'A\\n')\nput(C + 'shell/menu.tsx', 'MENU\\n')\n\
         for n in ['bar', 'page']: put(C + n + '.tsx', n * 2 + '\\n')\nE",
    );
    b.finish(other);
    let log = p.cfork(&["log", "first"]);
    for file in ["lib/a.ts", "shell/menu.tsx", "ui/bar.tsx", "ui/page.tsx"] {
        assert!(log.contains(file), "{file} in {}", p.cfork(&["log"]));
    }
    p.sound();
}

/// Whichever subagent it was, the edit belongs to the agent that started them.
#[test]
fn what_one_of_two_subagents_made() {
    let p = shop();
    let main = p.agent("First");
    let (a, b) = (main.subagent("Worker"), main.subagent("Worker"));
    let (x, y) = (a.start("./make.sh things"), b.start("./make.sh more"));
    p.put("src/made.py", "made = 1\n");
    a.finish(x);
    b.finish(y);
    assert!(p.cfork(&["log", "first"]).contains("unattributed  src/made.py created"));
    assert!(!p.cfork(&["status"]).contains("  unattributed"), "{}", p.cfork(&["status"]));
    let said = p.fails(&["land", "first/worker"]);
    assert!(said.contains("nothing that is not committed"), "{said}");
    // For one of another group it is somebody else's all the same.
    p.agent("Third");
    let said = p.fails(&["land", "third", "--with", "e1"]);
    assert!(said.contains("e1 of first is not third's to commit yet"), "{said}");
    let said = p.cfork(&["land", "first/worker", "--with", "src/made.py"]);
    assert!(said.contains("1 file"), "{said}");
    p.sound();
}

/// It had written the README at its start and was still busy with other things.
#[test]
fn a_command_that_is_done_with_a_file_is_not_its_author_again() {
    let p = Project::new(&[("README.md", "a\nb\nc\n")]);
    let (a, b) = (p.agent("First"), p.agent("Second"));
    let long = a.start("python3 -c \"open('README.md','a').write('first\\n')\"; sleep 3; true");
    harness::wait_for(
        || p.cfork(&["log", "README.md"]).contains("first  README.md +1"),
        Duration::from_secs(2),
    );
    // Lines that only change their places tell nothing.
    b.bash(
        "python3 - <<'E'\np='README.md'; L=open(p).read().split('\\n')\nL[0],L[1]=L[1],L[0]\n\
         open(p,'w').write('\\n'.join(L))\nE",
    );
    a.finish(long);
    let log = p.cfork(&["log", "README.md"]);
    assert!(log.lines().next().unwrap().contains("second  README.md"), "{log}");
    p.sound();
}

#[test]
fn a_file_moved_by_git_and_rewritten_is_gone_under_its_old_name() {
    let old = "test('old', () => {\n  one()\n  two()\n})\n";
    let p = Project::new(&[("tests/old.ts", old), ("README.md", "# App\n")]);
    let a = p.agent("first");
    a.bash("git mv tests/old.ts tests/new.ts && cat > tests/new.ts <<'E'\nexport const all = 1\nexport const other = 2\nE");
    let log = p.cfork(&["log", "first"]);
    // Clusterfork may look just between the two commands.
    let gone = ["tests/old.ts deleted", "moved to tests/new.ts"];
    assert!(gone.iter().any(|g| log.contains(g)), "{log}");
    p.cfork(&["land", "first", "-m", "new tests"]);
    assert_eq!(p.git(&["ls-tree", "-r", "--name-only", "HEAD"]).trim(), "README.md\ntests/new.ts");
    assert_eq!(p.git(&["status", "--short"]).trim(), "");
}
