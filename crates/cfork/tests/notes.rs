//! What agents are told: to whom, how much, and whether there is something to do.
mod harness;
use harness::{Project, wait_for};
use serde_json::json;
use std::time::Duration;

fn shop() -> Project {
    Project::new(&[
        (
            "src/price.py",
            "def total(items):\n    s = 0\n    for i in items:\n        s += i.price\n    return s\n\n\ndef label(item):\n    return item.name\n",
        ),
        ("src/cart.py", "from price import total\n\nprint(total([]))\n"),
    ])
}

#[test]
fn notes_say_whether_there_is_something_to_do() {
    let p = shop();
    let (mut a, mut b) = (p.agent("Change pricing"), p.agent("Build checkout"));
    a.read("src/price.py");
    b.read("src/price.py");
    a.edit("src/price.py", "    s = 0\n", "    s = 0.0\n");
    let seen = b.edit("src/price.py", "    s = 0\n", "    s = 1\n");
    assert!(seen.contains("[clusterfork] To do: clash"), "{seen}");
    let seen = a.bash("true");
    assert!(seen.starts_with("[clusterfork] No action needed: clash"), "{seen}");
    b.bash_as_agent(&["yield", "src/price.py"]);
    b.bash_as_agent(&["tell", "change-pricing", "done"]);
    b.edit("src/price.py", "    return s\n", "    return round(s)\n");
    let seen = a.bash("true");
    let message = seen.find("[clusterfork] message from build-checkout: done").expect(&seen);
    assert!(seen.find("[clusterfork] No action needed: src/price.py").expect(&seen) > message);
}

#[test]
fn a_changed_definition_is_something_to_do_for_those_who_use_it() {
    let p = shop();
    let (mut a, mut b) = (p.agent("Change pricing"), p.agent("Build checkout"));
    b.write("src/checkout.py", "from price import total\n\nprint(total([]))\n");
    a.edit("src/price.py", "def total(items):", "def total(items, tax):");
    let seen = b.bash("true");
    assert!(seen.contains("To do: check your use of `total`"), "{seen}");
    assert!(seen.contains("+def total(items, tax):"), "{seen}");
}

/// It read the file when nothing of its own used it yet, and goes on from that old copy.
#[test]
fn who_begins_to_use_what_has_changed_since_it_was_read_hears_of_it() {
    let p = shop();
    let (mut a, mut b) = (p.agent("Change pricing"), p.agent("Build checkout"));
    let mut c = p.agent("Print receipts");
    b.read("src/price.py");
    c.read("src/price.py");
    a.edit("src/price.py", "def total(items):", "def total(items, tax):");
    // Until then it is none of its business, however often there could have been a note.
    let seen = b.bash("true") + &b.write("src/other.py", "x = 1\n") + &b.bash("true");
    assert!(!seen.contains("price.py"), "{seen}");
    let uses = "from price import total\n\nprint(total([]))\n";
    let seen = b.write("src/checkout.py", uses);
    assert!(seen.contains("To do: check your use of `total`"), "{seen}");
    assert!(seen.contains("-def total(items):\n+def total(items, tax):"), "{seen}");
    assert!(!b.bash("true").contains("price.py"), "once is enough");
    // This one has looked again before.
    c.read("src/price.py");
    let seen = c.write("src/receipt.py", uses) + &c.bash("true");
    assert!(!seen.contains("price.py"), "{seen}");
}

#[test]
fn of_a_file_it_edits_an_agent_hears_what_is_near() {
    for refused in [false, true] {
        let p = shop();
        let (mut a, mut b) = (p.agent("Change pricing"), p.agent("Build checkout"));
        b.read("src/price.py");
        b.edit("src/price.py", "    return item.name\n", "    return item.title\n");
        let mine = p.file("src/price.py");
        a.read("src/price.py");
        a.edit("src/price.py", "    s = 0\n", "    s = 0.0\n");
        let seen = b.bash("true");
        assert!(!seen.contains("price.py"), "that is far from its line: {seen}");
        // It does not know of that change, so what it does next is not meant to undo it.
        let seen = if refused {
            b.write("src/price.py", &mine.replace("item.title", "item.label"))
        } else {
            a.edit("src/price.py", "def label(item):", "def label(item, lang):");
            b.bash("true")
        };
        assert!(seen.contains("+    s = 0.0"), "now it hears of all: {seen}");
        assert_eq!(seen.contains("Ignore the tool's error"), refused, "{seen}");
        assert_eq!(seen.contains("+def label(item, lang):"), !refused, "{seen}");
        let text = p.file("src/price.py");
        assert!(text.contains("s = 0.0"), "{text}");
        assert!(text.contains(if refused { "item.label" } else { "item.title" }), "{text}");
        assert!(!p.cfork(&["status"]).contains("clash"));
    }
}

#[test]
fn a_file_that_is_gone_concerns_those_who_edit_or_import_it() {
    let p = shop();
    let (mut a, mut b) = (p.agent("Change pricing"), p.agent("Build checkout"));
    let (mut c, mut d) = (p.agent("Look around"), p.agent("Print receipts"));
    b.write("src/checkout.py", "from price import total\n\nprint(total([]))\n");
    d.read("src/cart.py");
    d.edit("src/cart.py", "print(total([]))", "print(total([1]))");
    for file in ["src/price.py", "src/cart.py"] {
        a.read(file);
        c.read(file);
    }
    a.bash("git mv src/cart.py src/basket.py");
    a.bash("rm src/price.py");
    let seen = d.bash("true");
    assert!(seen.contains("src/cart.py was moved to src/basket.py by change-pricing"), "{seen}");
    let seen = b.bash("true");
    assert!(seen.contains("src/price.py was deleted by change-pricing"), "{seen}");
    assert!(!seen.contains("cart.py"), "{seen}");
    let seen = c.bash("true");
    assert!(!seen.contains(".py"), "it has only read them: {seen}");
}

#[test]
fn generated_files_get_one_line() {
    let api = |n: usize| {
        let all = (0..n).map(|i| format!("export function call{i}() {{\n  return {i};\n}}\n"));
        all.collect::<String>()
    };
    let marked = |n: usize| {
        format!("// Code generated by orval. DO NOT EDIT.\n{}", api(n).replace("call", "other"))
    };
    let p = Project::new(&[
        (".gitattributes", "src/client/** linguist-generated\n*.txt linguist-generated=false\n"),
        ("src/client/api.ts", &api(3)),
        ("src/marked.ts", &marked(3)),
        ("pnpm-lock.yaml", "a: 1\n"),
        ("src/use.ts", "export const x = 1;\n"),
    ]);
    let (mut a, mut b) = (p.agent("Change the API"), p.agent("Build pages"));
    for file in ["src/client/api.ts", "src/marked.ts", "pnpm-lock.yaml"] {
        b.read(file);
    }
    b.edit("src/marked.ts", "  return 2;\n", "  return 22;\n");
    for file in ["src/client/api.ts", "src/marked.ts", "pnpm-lock.yaml"] {
        a.read(file);
    }
    let mut c = p.agent("Look around");
    c.read("src/marked.ts");
    b.write("src/use.ts", "import { call1 } from './client/api';\ncall1();\n");
    a.write("pnpm-lock.yaml", "a: 2\n");
    a.write("src/marked.ts", &marked(1));
    a.write("src/client/api.ts", &api(3).replace("call1()", "call1(id)"));
    let seen = b.bash("true") + &b.read("pnpm-lock.yaml") + &b.read("src/marked.ts");
    assert!(seen.contains("To do: check your use of `call1`"), "{seen}");
    assert!(
        seen.contains("No action needed: generated again by change-api: src/marked.ts"),
        "{seen}"
    );
    assert!(!seen.contains("function") && !seen.contains("line "), "{seen}");
    assert!(!seen.contains("also changing"), "{seen}");
    assert!(!c.bash("true").contains("marked.ts"), "it has only read it");
    // Both ran the generator.
    a.write("src/client/api.ts", &api(4));
    let seen = b.bash("true") + &b.read("src/client/api.ts");
    assert!(!seen.contains("return 3"), "{seen}");
}

#[test]
fn a_file_that_was_only_read_brings_nothing() {
    let text: String = (0..40).map(|i| format!("def fun{i}():\n    return {i}\n\n\n")).collect();
    let p = Project::new(&[("lib.py", &text), ("other.py", "x = 1\n")]);
    let (mut a, mut b) = (p.agent("Change lib"), p.agent("Build pages"));
    b.read("lib.py");
    a.read("lib.py");
    let mut new = text.clone();
    for i in [3, 9, 15, 21, 27, 33] {
        new = new.replace(&format!("    return {i}\n"), &format!("    return {i} + 1\n"));
    }
    a.write("lib.py", &new);
    // Nothing B uses.
    let seen = b.write("other.py", "x = 2\n") + &b.bash("true");
    assert!(!seen.contains("lib.py"), "{seen}");
    a.write("lib.py", &new.replace("def fun5():", "def fun5(x):"));
    let seen = b.bash("true");
    assert!(!seen.contains("lib.py"), "{seen}");
    let mut c = p.agent("Look around");
    let seen = c.read("lib.py");
    assert!(!seen.contains("lib.py"), "{seen}");
    // Once it works there itself, it hears what it has missed near its lines.
    let seen = b.edit("lib.py", "    return 4\n", "    return 44\n");
    assert!(seen.contains("+def fun5(x):"), "{seen}");
}

#[test]
fn nobody_hears_of_what_may_be_their_own_edit_as_of_anothers() {
    let p = shop();
    let (mut a, b) = (p.agent("First"), p.agent("Second"));
    a.read("src/price.py");
    a.edit("src/price.py", "    s = 0\n", "    s = 0.0\n");
    // Two at once, and nothing to tell whose it is.
    let (x, y) = (a.start("./make.sh things"), b.start("./make.sh more"));
    p.put("src/price.py", &p.file("src/price.py").replace("for i in items", "for i in rows"));
    let seen = a.finish(x) + &a.bash("true");
    b.finish(y);
    assert!(p.cfork(&["log"]).contains("unattributed  src/price.py"), "{}", p.cfork(&["log"]));
    assert!(seen.contains("probably your own change"), "{seen}");
    assert!(!seen.contains("unclear origin") && !seen.contains("rows"), "{seen}");
}

#[test]
fn a_script_can_take_out_what_the_one_before_put_in() {
    let p = shop();
    let mut a = p.agent("First");
    a.read("src/price.py");
    let put = |text: &str| a.bash(&format!("cat > src/price.py <<'E'\n{text}E"));
    let base = p.file("src/price.py");
    put(&base.replace("    s = 0\n", "    s = 0\n    extra = 1\n"));
    let want = base.replace("def label", "# One.\n# Two.\ndef label");
    put(&want);
    assert_eq!(p.file("src/price.py"), want);
}

/// Its first lines say nothing, and most new files are none of the reader's business.
#[test]
fn a_new_file_is_named_and_not_quoted() {
    let p = shop();
    let (mut a, mut b) = (p.agent("Change pricing"), p.agent("Build checkout"));
    let imports = "from discount import discount\nfrom price import total\n\
                   from shipping import shipping\n";
    b.write("src/checkout.py", &format!("{imports}\nprint(discount(total([])), shipping(1))\n"));
    let rest = "def helper(x):\n    return x\n\n\ndef discount(sum):\n    return sum * 0.9\n";
    a.write("src/discount.py", &format!("import math\n\n\n{rest}"));
    a.write("src/shipping.py", "import sys\n\n\ndef shipping(kg):\n    return kg\n");
    a.write("src/other.py", "import os\n\n\ndef unrelated():\n    return 1\n");
    let seen = b.bash("true");
    let note = "No action needed: new file by change-pricing: \
                src/discount.py (has `discount`), src/shipping.py (has `shipping`)";
    assert!(seen.ends_with(note), "{seen}");
    // It has not read the file, so it hears only of what it uses.
    a.edit("src/discount.py", "def helper(x):", "def helper(x, y):");
    let seen = b.bash("true");
    assert!(!seen.contains("discount.py"), "{seen}");
    a.edit("src/discount.py", "def discount(sum):", "def discount(sum, tax):");
    let seen = b.bash("true");
    assert!(seen.contains("To do: check your use of `discount`"), "{seen}");
    assert!(seen.contains("+def discount(sum, tax):") && !seen.contains("helper"), "{seen}");
    // Gone before anybody heard of it.
    let all = "print(discount(total([])), shipping(1), gift(2))\n";
    b.write("src/checkout.py", &format!("{imports}from gift import gift\n\n{all}"));
    a.write("src/gift.py", "def gift(n):\n    return n\n");
    a.bash("rm src/gift.py");
    assert!(!b.bash("true").contains("gift"));
}

fn app() -> Project {
    Project::new(&[
        ("src/lib/format.ts", "export const format = 1;\n"),
        ("src/pages/start.ts", "export const start = 1;\n"),
    ])
}

/// The import of `name` from a file in `src`, for another one in `src`.
fn import(name: &str, path: &str) -> String {
    let from = path.trim_start_matches("src/").trim_end_matches(".ts");
    format!("import {{ {name} }} from './{from}';\nshow({name});\n")
}

/// An agent wrote a helper of its own because it had missed the one that others used already,
/// among a hundred notes about new files.
#[test]
fn a_new_file_that_others_use_is_a_shared_helper() {
    let p = app();
    let (mut a, mut b) = (p.agent("Change pricing"), p.agent("Build checkout"));
    let (mut c, mut d) = (p.agent("Count goats"), p.agent("Count sheep"));
    d.write("src/d.ts", &import("format", "src/lib/format.ts"));
    let more: String = (1..6).map(|i| format!("export const whom{i} = {i};\n")).collect();
    let whom = "type Row = { id: string };\nexport type Whom = Row;\nexport function whomValue(a: Row) {\n  return a.id;\n}\n";
    a.write("src/lib/whom.ts", &format!("{whom}{more}"));
    b.write("src/b.ts", &import("whomValue", "src/lib/whom.ts"));
    let seen = d.bash("true");
    assert!(!seen.contains("whom"), "nobody can tell yet: {seen}");
    c.write("src/c.ts", &import("whomValue", "src/lib/whom.ts"));
    let seen = d.bash("true");
    let note = "No action needed: new shared helper by change-pricing, which others use already: \
                src/lib/whom.ts (`Whom`, `whomValue`, `whom1`, `whom2`, `whom3`, `whom4`, ...)";
    assert!(seen.ends_with(note), "{seen}");
    for agent in [&a, &b, &c] {
        let seen = agent.bash("true");
        assert!(!seen.contains("shared helper"), "{seen}");
    }
    // Once, whoever else begins to use it.
    b.write("src/b2.ts", &import("whomValue", "src/lib/whom.ts"));
    let mut e = p.agent("Count cows");
    e.write("src/e.ts", &import("whomValue", "src/lib/whom.ts"));
    let seen = d.bash("true") + &d.read("src/d.ts");
    assert!(!seen.contains("whom"), "{seen}");
}

#[test]
fn several_shared_helpers_get_one_note() {
    let p = app();
    let mut main = p.agent("Build the shop");
    let mut all: Vec<_> = (0..4).map(|_| main.subagent("Worker")).collect();
    let format = import("format", "src/lib/format.ts");
    main.write("src/main.ts", &format);
    all[0].write("src/lib/when.ts", "export const when = 1;\n");
    all[0].write("src/lib/whom.ts", "export const whom = 1;\n");
    all[3].write("src/d.ts", &format);
    let both = import("when", "src/lib/when.ts") + &import("whom", "src/lib/whom.ts");
    all[1].write("src/b.ts", &both);
    all[2].write("src/c.ts", &both);
    // Another one that the same agent started is somebody else.
    let seen = all[3].bash("true");
    assert!(seen.contains("new shared helpers by build-shop/worker, which others use"), "{seen}");
    assert!(seen.contains("src/lib/when.ts (`when`), src/lib/whom.ts (`whom`)"), "{seen}");
    let seen = main.bash("true");
    assert!(!seen.contains("shared helper"), "made by its own: {seen}");
}

#[test]
fn most_new_files_are_no_shared_helpers() {
    const LIB: &str = "src/lib/whom.ts";
    let note = |helper: &str, users: usize, theirs: &str, reads: bool, lands: bool| {
        let p = app();
        let (mut a, mut d) = (p.agent("Change pricing"), p.agent("Count sheep"));
        let name = theirs.rsplit('/').next().unwrap().trim_end_matches(".ts");
        d.write("src/d.ts", &import(name, theirs));
        a.write(helper, "export const whom = 1;\n");
        if reads {
            d.read(helper);
        }
        if lands {
            p.cfork(&["land", "change-pricing", "-m", "Whom"]);
        }
        for i in 0..users {
            let mut user = p.agent(["Build checkout", "Count goats"][i]);
            user.write(&format!("src/user{i}.ts"), &import("whom", helper));
        }
        d.bash("true").contains("new shared helper")
    };
    let format = "src/lib/format.ts";
    assert!(note(LIB, 2, format, false, false));
    assert!(!note("src/lib/whom.test.ts", 2, format, false, false), "a test");
    assert!(!note("src/pages/whom.ts", 2, "src/pages/start.ts", false, false), "not shared");
    assert!(!note(LIB, 1, format, false, false), "of use to one only");
    assert!(!note(LIB, 2, "src/pages/start.ts", false, false), "uses nothing of that folder");
    assert!(!note(LIB, 2, format, true, false), "has read it");
    assert!(!note(LIB, 2, format, false, true), "committed");
}

#[test]
fn of_a_long_addition_only_the_lines_that_matter_are_quoted() {
    let p = shop();
    let (mut a, mut b) = (p.agent("Change pricing"), p.agent("Build checkout"));
    b.read("src/price.py");
    b.write("src/checkout.py", "from price import discount\n\nprint(discount(1))\n");
    a.read("src/price.py");
    let more: String = (0..9).map(|i| format!("def extra{i}():\n    return {i}\n\n\n")).collect();
    let more = format!("{more}def discount(sum):\n    return sum\n\n\ndef label(item):");
    a.edit("src/price.py", "def label(item):", &more);
    let seen = b.bash("true");
    assert!(seen.contains("`discount`, changed by change-pricing in src/price.py:"), "{seen}");
    assert!(seen.contains("+def discount(sum):") && !seen.contains("extra"), "{seen}");
}

/// A page with "format" and "words" in its text was to check its use of them.
#[test]
fn a_word_in_a_text_is_not_a_use_of_a_name() {
    let p = Project::new(&[("lib.js", "export const format = 1;\nexport const words = 2;\n")]);
    let (mut a, mut b) = (p.agent("First"), p.agent("Second"));
    b.write("page.html", "<h1>Any format</h1>\n<p>\n  It counts words, in any format.\n</p>\n");
    b.write(
        "Row.tsx",
        "// Words of one format.\nexport const Row = () => (\n  <p>Any format</p>\n);\n",
    );
    a.read("lib.js");
    a.edit("lib.js", "format = 1", "format = 10");
    a.edit("lib.js", "words = 2", "words = 20");
    let seen = b.bash("true");
    assert!(!seen.contains("format") && !seen.contains("words"), "{seen}");
    // Nor does a text define anything.
    b.write("use.js", "import { format } from './lib.js';\nshow(format);\n");
    b.bash("true");
    a.write("README.md", "Pick one, then\ntype format in the box.\n");
    b.read("README.md");
    a.edit("README.md", "type format in the box.", "press a key.");
    assert!(!b.bash("true").contains("check your use"));
    a.edit("lib.js", "format = 10", "format = 11");
    let seen = b.bash("true");
    assert!(seen.contains("To do: check your use of `format`"), "{seen}");
}

/// Stands in for T3 Code: titles as they come out of a file, or no answer at all.
fn t3(p: &Project, script: &str) -> String {
    use std::os::unix::fs::PermissionsExt;
    let at = p.root.parent().unwrap().join("home/bin/t3");
    std::fs::write(&at, format!("#!/bin/sh\n{script}\n")).unwrap();
    std::fs::set_permissions(&at, std::fs::Permissions::from_mode(0o755)).unwrap();
    at.display().to_string()
}

const SHOW: &str = r#"test "$1 $2" = "thread show" && printf '{"thread":{"title":"%s"}}' "$(cat "$HOME/title")" && touch "$HOME/asked""#;

#[test]
fn a_branch_gets_the_title_of_its_thread() {
    let p = shop();
    let cli = t3(&p, SHOW);
    let home = p.root.parent().unwrap().join("home");
    let (title, asked) = (home.join("title"), home.join("asked"));
    // At first T3 Code has only the beginning of the prompt.
    std::fs::write(&title, "Have package B, look").unwrap();
    let mut a = p.agent_in_t3("Have package B, look at the brief", "thread-1", &cli);
    assert!(p.cfork(&["status"]).contains("have-package-b-look"));
    wait_for(|| asked.exists(), Duration::from_secs(20));
    std::fs::write(&title, "Landing and checks").unwrap();
    wait_for(|| p.cfork(&["status"]).contains("  landing-checks  "), Duration::from_secs(20));
    let seen = a.write("src/new.py", "new = 1\n");
    assert!(seen.contains("your branch is called `landing-checks` now"), "{seen}");
    assert!(p.cfork(&["why", "src/new.py:1"]).contains("by landing-checks"));
    // Whoever was told the old name can go on using it.
    p.cfork(&["tell", "have-package-b-look", "hello"]);
    assert!(a.bash("true").contains("hello"));
    assert!(p.cfork(&["land", "have-package-b-look", "-m", "New"]).contains("landing-checks"));
}

#[test]
fn t3_code_that_does_not_answer_holds_nobody_up() {
    let p = shop();
    let cli = t3(&p, "sleep 60");
    let start = std::time::Instant::now();
    let mut a = p.agent_in_t3("Round the totals", "thread-1", &cli);
    a.write("src/new.py", "new = 1\n");
    assert!(start.elapsed() < Duration::from_secs(5), "{:?}", start.elapsed());
    let broken = p.agent_in_t3("Sort the names", "thread-2", "/nowhere/t3");
    broken.bash("true");
    let status = p.cfork(&["status"]);
    assert!(status.contains("round-totals") && status.contains("sort-names"), "{status}");
}

/// A script may start a session only to have a text written. It would be named, woken and told
/// things for nothing.
#[test]
fn an_agent_counts_from_its_first_step() {
    let p = Project::new(&[("a.py", "A = 1\n")]);
    let goats = p.agent("Count goats");
    goats.bash("true");
    let sheep = p.agent("Count sheep");
    assert!(!p.cfork(&["status"]).contains("count-sheep"));
    let said = goats.bash("cfork tell all Lunch is ready");
    assert!(said.contains("Nobody else"), "{said}");
    // It is asked for a text, not for an answer to ours.
    assert_eq!(sheep.stop(), "");
    // It was an agent after all, and has missed nothing.
    let said = sheep.bash("true");
    assert!(said.contains("Lunch is ready"), "{said}");
    assert!(p.cfork(&["status"]).contains("count-sheep"));
    assert!(goats.bash("cfork tell all More").contains("count-sheep will see it"));
    // Whoever is written to by name is meant.
    let cows = p.agent("Count cows");
    assert!(goats.bash("cfork tell count-cows Hello").contains("count-cows will see it"));
    assert!(cows.stop().contains("Hello"));
}

/// T3 Code ends the session of a thread that is done. The thread is still there.
#[test]
fn who_has_left_can_be_written_to() {
    let p = Project::new(&[("a.py", "A = 1\n")]);
    let cli =
        t3(&p, r#"test "$2" = send && echo "$@" > "$HOME/new" && mv "$HOME/new" "$HOME/sent""#);
    let sent = p.root.parent().unwrap().join("home/sent");
    let goats = p.agent("Count goats");
    let mut sheep = p.agent_in_t3("Count sheep", "thread-7", &cli);
    sheep.read("a.py");
    sheep.edit("a.py", "1", "2");
    sheep.bash("cfork land -m Count");
    sheep.hook("SessionEnd", json!({}));
    let said = goats.bash("cfork tell all Lunch");
    assert!(!said.contains("count-sheep"), "{said}");
    let said = goats.bash("cfork tell count-sheep One more");
    assert!(
        said.contains("count-sheep was no longer at work, so it gets this as a new turn"),
        "{said}"
    );
    wait_for(|| sent.exists(), Duration::from_secs(20));
    let text = std::fs::read_to_string(&sent).unwrap();
    assert!(text.starts_with("thread send thread-7 [clusterfork] message from"), "{text}");

    // In a terminal somebody has to open it again, and then it is there.
    let cows = p.agent("Count cows");
    cows.bash("true");
    cows.hook("SessionEnd", json!({}));
    let said = goats.bash("cfork tell count-cows Hello");
    assert!(said.contains("no longer at work") && said.contains("claude --resume"), "{said}");
    cows.hook("SessionStart", json!({ "source": "resume" }));
    let said = cows.hook("UserPromptSubmit", json!({ "prompt": "Go on" })).to_string();
    assert!(said.contains("Hello"), "{said}");
}
