//! One agent's uncommitted edits that another one gets to commit now. In both builds.
mod harness;

use harness::*;
use std::time::Duration;

const LONG: Duration = Duration::from_secs(20);
const GAMES: &str = "def text(a, b):\n    return a\n\n\ndef other():\n    return 0\n";
const FIXED: &str = "def text(a, b):\n    return b\n\n\ndef other():\n    return 0\n";
/// What agents are told to run.
const NAME: &str = if cfg!(feature = "relay") { "cfork-relay" } else { "cfork" };

fn club() -> Project {
    Project::new(&[("src/games.py", GAMES), ("README.md", "club\n")])
}

fn head(p: &Project) -> String {
    p.git(&["log", "-1", "--format=%s"]).trim().into()
}

fn files(p: &Project) -> String {
    p.git(&["show", "--format=", "--name-only", "HEAD"])
}

/// The number of the last edit.
fn last(p: &Project) -> String {
    let log = p.cfork(&["log", "-n", "1"]);
    log.split_whitespace().next().unwrap().into()
}

/// As agents do it in this build. Returns the edit's number.
fn edit(a: &mut Agent, p: &Project, path: &str, old: &str, new: &str) -> String {
    if cfg!(feature = "relay") {
        let said = a.bash_as_agent(&["edit", path, "--old", old, "--new", new]);
        assert!(said.contains("edited"), "{said}");
    } else {
        a.read(path);
        a.edit(path, old, new);
    }
    last(p)
}

fn write(a: &mut Agent, p: &Project, path: &str, text: &str) -> String {
    if cfg!(feature = "relay") {
        a.bash(&format!("printf %s '{text}' | cfork write {path}"));
    } else {
        a.write(path, text);
    }
    assert_eq!(p.file(path), text);
    last(p)
}

/// All that an agent is told until it has heard this.
fn hears(a: &Agent, what: &str) -> String {
    let mut said = String::new();
    wait_for(
        || {
            said += &a.bash("true");
            said.contains(what)
        },
        LONG,
    );
    said
}

fn command(said: &str, with: &str) -> String {
    let found = said.split('`').find(|c| c.starts_with(&format!("{NAME} ")) && c.contains(with));
    let found = found.unwrap_or_else(|| panic!("no command with {with}: {said}"));
    found.replacen(NAME, "cfork", 1)
}

/// The page has the fix in it that somebody else is asked to commit. This is how it went wrong:
/// nobody could commit the fix before the whole page was done.
#[test]
fn a_fix_goes_to_whoever_was_asked_for_it() {
    let p = club();
    let (mut a, b) = (p.agent("Page"), p.agent("Score"));
    write(&mut a, &p, "src/page.py", "page = 1\n");
    let fix = edit(&mut a, &p, "src/games.py", "    return a\n", "    return b\n");
    let test = write(&mut a, &p, "src/games_test.py", "from games import text\n\ntext(1, 2)\n");

    let why = b.bash_as_agent(&["why", "src/games.py:2"]);
    let ask = command(&why, "--ask");
    assert_eq!(ask, format!("cfork land score --with {fix} --ask -m \"...\""));
    // Without that nobody's edits are taken.
    let said = b.fails(&["land", "--with", &fix, "--with", &test, "-m", "Fix"]);
    assert!(said.contains(&format!("{fix}, {test} of page is not yours to commit yet")), "{said}");
    let ask = command(&said, "--ask");
    assert_eq!(head(&p), "base");
    let said = b.bash(&ask);
    assert!(said.contains(&format!("Asked page for {fix}, {test}.")), "{said}");
    assert!(said.contains("score lands by itself once it has them: 2 files"), "{said}");
    assert!(b.bash(&ask).contains("was asked for"), "once is enough");
    assert!(p.cfork(&["status"]).contains(&format!("asked for {fix}, {test} of page to land")));
    assert_eq!(b.stop(), "", "it may end its turn");

    let said = a.bash("true");
    assert!(said.contains("To do: score wants to commit"), "{said}");
    assert!(said.contains(&format!("{fix}, {test} (src/games.py, src/games_test.py)")), "{said}");
    assert_eq!(said.matches("wants to commit").count(), 1, "{said}");
    let give = command(&said, "give");
    assert_eq!(give, format!("cfork give {fix} {test} --to score"));
    assert_eq!(head(&p), "base", "not before it agrees");
    let given = a.bash(&give);
    assert!(given.contains("score lands it by itself now"), "{given}");
    wait_for(|| head(&p) == "Fix", LONG);
    assert_eq!(files(&p), "src/games.py\nsrc/games_test.py\n");
    let body = p.git(&["log", "-1", "--format=%b"]);
    assert!(body.contains("Clusterfork-Branch: score"), "{body}");
    assert!(body.contains("Clusterfork-Includes: page"), "{body}");
    let said = hears(&b, "Landed score as");
    assert!(said.contains(&format!("page gave you {fix}, {test}. Landed score as")), "{said}");
    assert!(said.contains(&format!("with {fix}, {test}, written by page")), "{said}");
    // The automatic landing may finish before the hook for `give` reads the news.
    let news = format!("score committed {fix}, {test} of yours");
    if !given.contains(&news) {
        hears(&a, &news);
    }

    // The rest is still the giver's, and the log knows who wrote what.
    let log = p.cfork(&["log", "src/games.py"]);
    assert!(log.contains("page  src/games.py") && log.contains("given to score; landed"), "{log}");
    a.bash_as_agent(&["land", "-m", "Page"]);
    assert_eq!(files(&p), "src/page.py\n");
    p.sound();
}

/// Nobody has asked: the receiver lands it with its own work, also after a restart.
#[test]
fn what_was_given_is_the_receivers_work() {
    let p = club();
    let (mut a, mut b) = (p.agent("Page"), p.agent("Score"));
    write(&mut a, &p, "src/page.py", "page = 1\n");
    let fix = edit(&mut a, &p, "src/games.py", "    return a\n", "    return b\n");
    write(&mut b, &p, "src/own.py", "own = 1\n");
    let said = a.bash_as_agent(&["give", &fix, "--to", "score"]);
    assert!(said.contains(&format!("Gave {fix} (src/games.py) to score.")), "{said}");
    let said = b.bash("true");
    assert!(said.contains(&format!("To do: page gave you {fix} (src/games.py)")), "{said}");
    p.restart();
    let why = b.bash_as_agent(&["why", "src/games.py:2"]);
    assert!(why.contains(&format!("{fix} by page")) && why.contains("given to you"), "{why}");
    assert!(!why.contains("--ask"), "{why}");
    let said = a.bash_as_agent(&["land", "--dry-run"]);
    assert!(said.contains("1 file:\n  src/page.py") && !said.contains("games.py"), "{said}");
    let said = b.bash_as_agent(&["land", "--dry-run"]);
    assert!(said.contains("would commit 2 files") && !said.contains("of others"), "{said}");
    // It may leave it out like anything of its own.
    b.bash_as_agent(&["land", "-m", "Own", "--without", &fix]);
    assert_eq!(files(&p), "src/own.py\n");
    b.bash_as_agent(&["land", "-m", "Fix"]);
    assert_eq!((head(&p), files(&p)), ("Fix".into(), "src/games.py\n".into()));
    assert!(a.fails(&["give", &fix, "--to", "score"]).contains("is committed already"));
    p.sound();
}

#[test]
fn only_who_has_an_edit_gives_it_away() {
    let p = club();
    let (mut a, b, c) = (p.agent("Page"), p.agent("Score"), p.agent("Third"));
    let fix = edit(&mut a, &p, "src/games.py", "    return a\n", "    return b\n");
    let said = b.fails(&["give", &fix, "--to", "me"]);
    assert!(said.contains(&format!("{fix} is page's, and only page can give it away")), "{said}");
    assert!(command(&said, "--ask").starts_with("cfork land score --with"), "{said}");
    assert!(c.fails(&["give", &fix, "--to", "score"]).contains("only page can give it away"));
    assert!(b.fails(&["land", "--with", "src/games.py"]).contains(&format!("({fix})")));
    assert!(b.fails(&["land", "page", "--with", "e999"]).contains("no unlanded edit"));
    assert!(a.fails(&["give", &fix, "--to", "page"]).contains("is page's already"));
    assert!(a.fails(&["give", "e999", "--to", "score"]).contains("there is no edit e999"));

    a.bash_as_agent(&["give", &fix, "--to", "score"]);
    let said = a.fails(&["give", &fix, "--to", "third"]);
    assert!(said.contains("only score can give it back"), "{said}");
    let said = b.fails(&["give", &fix, "--to", "third"]);
    let back = command(&said, "--to page");
    assert!(b.bash(&back).contains("to page."));
    assert!(p.cfork(&["land", "page", "--dry-run"]).contains("src/games.py"));
    // What the person has is claimed as before, and the person decides for everybody.
    p.put("README.md", "mine\n");
    p.cfork(&["status"]);
    let said = b.fails(&["give", &last(&p), "--to", "third"]);
    assert!(said.contains("recorded as the person's"), "{said}");
    p.cfork(&["give", &fix, "--to", "third"]);
    assert!(p.cfork(&["land", "third", "--dry-run"]).contains("src/games.py"));
    assert_eq!(head(&p), "base");
    p.sound();
}

#[test]
fn what_belongs_together_goes_together() {
    let p = club();
    let (mut a, b) = (p.agent("Page"), p.agent("Score"));
    let new = write(&mut a, &p, "src/new.py", "one = 1\ntwo = 2\n");
    let on = edit(&mut a, &p, "src/new.py", "two = 2\n", "two = 22\n");
    let said = a.fails(&["give", &on, "--to", "score"]);
    assert!(said.contains(&format!("{on} builds on {new}, which is not committed")), "{said}");
    let both = command(&said, "give");
    assert_eq!(both, format!("cfork give {new} {on} --to score"));
    // And the other way round: alone it is a version that is in the folder no more.
    let said = a.fails(&["give", &new, "--to", "score"]);
    assert!(said.contains(&format!("{new} was changed again by {on}")), "{said}");
    assert_eq!(command(&said, "give"), both);
    // Whoever asks hears the same at once, and nobody is asked for what can't be given.
    let said = b.fails(&["land", "--with", &on, "--ask", "-m", "New"]);
    let ask = command(&said, "--ask");
    assert_eq!(ask, format!("cfork land score --with {new} --with {on} --message New --ask"));
    assert!(!a.bash("true").contains("wants to commit"));
    a.bash(&both);
    b.bash_as_agent(&["land", "-m", "New"]);
    assert_eq!(p.git(&["show", "HEAD:src/new.py"]), "one = 1\ntwo = 22\n");

    // Lines beside it stay the giver's, who hears how to go on.
    let first = write(&mut a, &p, "src/more.py", "one = 1\n");
    let second = edit(&mut a, &p, "src/more.py", "one = 1\n", "one = 1\ntwo = 2\n");
    let said = a.bash_as_agent(&["give", &first, "--to", "score"]);
    assert!(said.contains(&format!("{second} of page builds on it")), "{said}");
    let after = command(&said, "--after");
    assert_eq!(after, "cfork land page --after score");
    a.bash(&format!("{after} -m Two"));
    b.bash_as_agent(&["land", "-m", "One"]);
    wait_for(|| head(&p) == "Two", LONG);
    assert_eq!(p.git(&["show", "HEAD^:src/more.py"]), "one = 1\n");
    p.sound();
}

/// What it took back since is not to be committed by somebody else.
#[test]
fn an_edit_that_was_undone() {
    let p = club();
    let (mut a, _b) = (p.agent("Page"), p.agent("Score"));
    let fix = edit(&mut a, &p, "src/games.py", "    return a\n", "    return b\n");
    let undo = edit(&mut a, &p, "src/games.py", "    return b\n", "    return a\n");
    let said = a.fails(&["give", &fix, "--to", "score"]);
    assert!(said.contains(&format!("changed again by {undo}")), "{said}");
}

#[test]
fn hidden_edits_stay_where_they_are() {
    let p = club();
    let (mut a, b) = (p.agent("Page"), p.agent("Score"));
    let page = write(&mut a, &p, "src/page.py", "page = 1\n");
    let fix = edit(&mut a, &p, "src/games.py", "    return a\n", "    return b\n");
    a.bash_as_agent(&["hide", &fix]);
    let said = a.fails(&["give", &fix, "--to", "score"]);
    assert!(said.contains("is not in the folder, hidden by you"), "{said}");
    assert_eq!(command(&said, "unhide"), format!("cfork unhide {fix}"));
    assert!(b.fails(&["land", "--with", &fix, "--ask"]).contains("hidden by page"));
    a.bash_as_agent(&["unhide", &fix]);
    a.bash_as_agent(&["give", &fix, "--to", "score"]);
    // Neither branch has all of its edits for itself.
    for branch in ["page", "score"] {
        let said = p.fails(&["hide", branch]);
        assert!(said.contains(&format!("page gave {fix} to score")), "{said}");
    }
    p.cfork(&["hide", &fix]);
    assert!(b.fails(&["land"]).contains("nothing but hidden edits"));
    p.cfork(&["unhide", &fix]);
    b.bash_as_agent(&["land", "-m", "Fix"]);
    p.cfork(&["hide", "score"]);
    assert!(a.fails(&["give", &page, "--to", "score"]).contains("score is not in the folder"));
    p.cfork(&["hide", "page"]);
    p.sound();
}

#[test]
fn an_open_clash_is_settled_first() {
    let p = club();
    let (mut a, mut b) = (p.agent("Page"), p.agent("Score"));
    let c = p.agent("Third");
    a.read("src/games.py");
    b.read("src/games.py");
    let won = edit(&mut a, &p, "src/games.py", "    return a\n", "    return 1\n");
    if cfg!(feature = "relay") {
        b.bash_as_agent(&[
            "edit",
            "src/games.py",
            "--old",
            "    return a\n",
            "--new",
            "    return 2\n",
        ]);
    } else {
        b.edit("src/games.py", "    return a\n", "    return 2\n");
    }
    let lost = last(&p);
    let said = b.fails(&["give", &lost, "--to", "third"]);
    assert!(said.contains("in a clash that is still open"), "{said}");
    let settle = command(&said, "yield");
    assert!(c.fails(&["land", "--with", &lost, "--ask"]).contains("First score settles it"));
    // Who is in the file can go, and whoever lost settles it as before.
    a.bash_as_agent(&["give", &won, "--to", "third"]);
    b.bash(&settle);
    c.bash_as_agent(&["land", "-m", "Third"]);
    assert!(p.git(&["show", "HEAD:src/games.py"]).contains("return 1"));
    p.sound();
}

#[test]
fn whoever_gets_it_has_to_be_there() {
    let p = club();
    let (mut a, b, c) = (p.agent("Page"), p.agent("Score"), p.agent("Third"));
    let fix = edit(&mut a, &p, "src/games.py", "    return a\n", "    return b\n");
    b.hook("SessionEnd", serde_json::json!({}));
    let said = a.fails(&["give", &fix, "--to", "score"]);
    assert!(said.contains("score is no longer at work"), "{said}");
    // One that leaves with it can't give it back any more.
    a.bash_as_agent(&["give", &fix, "--to", "third"]);
    c.hook("SessionEnd", serde_json::json!({}));
    let said = a.bash_as_agent(&["give", &fix, "--to", "me"]);
    assert!(said.contains("to page."), "{said}");
    a.bash_as_agent(&["land", "-m", "Back"]);
    assert_eq!(p.file("src/games.py"), FIXED);
    assert_eq!(files(&p), "src/games.py\n");
    p.sound();
}

/// Its landing needs nobody to be there for it.
#[test]
fn whoever_asked_may_leave() {
    let p = club();
    let (mut a, mut b) = (p.agent("Page"), p.agent("Score"));
    let fix = edit(&mut a, &p, "src/games.py", "    return a\n", "    return b\n");
    write(&mut b, &p, "src/own.py", "own = 1\n");
    b.bash_as_agent(&[
        "land",
        "--with",
        &fix,
        "--ask",
        "-m",
        "Both",
        "--test",
        "grep -q b src/games.py",
    ]);
    b.hook("SessionEnd", serde_json::json!({}));
    p.restart();
    a.bash_as_agent(&["give", &fix, "--to", "score"]);
    wait_for(|| head(&p) == "Both", LONG);
    assert_eq!(files(&p), "src/games.py\nsrc/own.py\n");
    p.sound();
}

#[test]
fn nobody_has_to_agree_once_the_author_is_gone() {
    let p = club();
    let (mut a, b) = (p.agent("Page"), p.agent("Score"));
    write(&mut a, &p, "src/page.py", "page = 1\n");
    let fix = edit(&mut a, &p, "src/games.py", "    return a\n", "    return b\n");
    b.bash_as_agent(&["land", "--with", &fix, "--ask", "-m", "Fix"]);
    a.hook("SessionEnd", serde_json::json!({}));
    let said = hears(&b, "page ended without giving you");
    assert!(!p.cfork(&["status"]).contains("asked for"));
    assert!(!b.bash_as_agent(&["why", "src/games.py:2"]).contains("--ask"));
    b.bash(&command(&said, "--with"));
    assert_eq!(files(&p), "src/games.py\n");
    assert!(p.git(&["log", "-1", "--format=%b"]).contains("Clusterfork-Includes: page"));
    p.sound();
}

/// Landings that were asked for before go on with what each has then.
#[test]
fn landings_that_wait_while_it_is_given() {
    let p = club();
    let (mut a, mut b, mut c) = (p.agent("Page"), p.agent("Score"), p.agent("Third"));
    write(&mut c, &p, "src/third.py", "third = 1\n");
    write(&mut a, &p, "src/page.py", "page = 1\n");
    let fix = edit(&mut a, &p, "src/games.py", "    return a\n", "    return b\n");
    a.bash_as_agent(&["land", "--after", "third", "-m", "Page"]);
    b.bash_as_agent(&["land", "--with", &fix, "--ask", "-m", "Fix"]);
    write(&mut b, &p, "src/later.py", "later = 1\n");
    a.bash_as_agent(&["give", &fix, "--to", "score"]);
    wait_for(|| head(&p) == "Fix", LONG);
    assert_eq!(files(&p), "src/games.py\n");
    hears(&b, "made it after you asked");
    c.bash_as_agent(&["land", "-m", "Third"]);
    wait_for(|| head(&p) == "Page", LONG);
    assert_eq!(files(&p), "src/page.py\n");
    // The author is faster.
    let fix = edit(&mut a, &p, "src/games.py", "    return 0\n", "    return 1\n");
    b.bash_as_agent(&["land", "--with", &fix, "--without", "src/later.py", "--ask", "-m", "Again"]);
    a.bash_as_agent(&["land", "-m", "Other"]);
    hears(&b, &format!("no longer waits to be landed: {fix} is committed already"));
    assert_eq!(head(&p), "Other");
    // Called off, it changes nothing that it is given.
    let fix = edit(&mut a, &p, "src/games.py", "    return 1\n", "    return 2\n");
    b.bash_as_agent(&["land", "--with", &fix, "--ask", "-m", "Two"]);
    b.bash_as_agent(&["land", "--cancel"]);
    a.bash_as_agent(&["give", &fix, "--to", "score"]);
    std::thread::sleep(Duration::from_millis(1500));
    assert_eq!(head(&p), "Other");
    p.sound();
}

/// The commit that its giver was testing had it in it.
#[test]
fn it_is_given_during_the_givers_test() {
    let p = club();
    let (mut a, b) = (p.agent("Page"), p.agent("Score"));
    write(&mut a, &p, "src/page.py", "page = 1\n");
    let fix = edit(&mut a, &p, "src/games.py", "    return a\n", "    return b\n");
    let (began, go) = (p.root.with_file_name("began"), p.root.with_file_name("go"));
    let test =
        format!("touch {}; until [ -e {} ]; do sleep 0.02; done", began.display(), go.display());
    let landing = a.start(&format!("cfork land -m Page --test '{test}'"));
    wait_for(|| began.exists(), LONG);
    p.cfork(&["give", &fix, "--to", "score"]);
    std::fs::write(&go, "").unwrap();
    let said = a.finish(landing);
    assert!(said.contains("given away meanwhile"), "{said}");
    assert_eq!(files(&p), "src/page.py\n");
    b.bash_as_agent(&["land", "-m", "Fix"]);
    assert_eq!(files(&p), "src/games.py\n");
    p.sound();
}

/// What uses it lands after whoever has it now, and not after its author.
#[test]
fn what_uses_it_waits_for_whoever_has_it() {
    let p = club();
    let (mut a, b) = (p.agent("Page"), p.agent("Score"));
    let price = write(&mut a, &p, "src/price.py", "def total(items):\n    return 0\n");
    write(&mut a, &p, "src/cart.py", "from price import total\n\nprint(total([]))\n");
    let cart = last(&p);
    let said = a.bash_as_agent(&["give", &cart, "--to", "score"]);
    assert!(said.contains("But score can't land before this is committed or given"), "{said}");
    assert!(b.fails(&["land"]).contains("src/price.py of page (`total`)"));
    b.bash_as_agent(&["give", &cart, "--to", "page"]);
    a.bash_as_agent(&["give", &price, "--to", "score"]);
    let said = a.fails(&["land", "-m", "Cart"]);
    assert!(said.contains("src/price.py of score (`total`)"), "{said}");
    a.bash(&command(&said, "--after"));
    b.bash_as_agent(&["land", "-m", "Price"]);
    wait_for(|| head(&p) == "Cart", LONG);
    p.sound();
}

#[test]
fn work_of_subagents() {
    let p = club();
    let (a, b) = (p.agent("Page"), p.agent("Score"));
    let mut one = a.subagent("worker");
    let fix = edit(&mut one, &p, "src/games.py", "    return a\n", "    return b\n");
    one.hook("SubagentStop", serde_json::json!({}));
    // Whoever started it answers for it.
    let said = b.bash_as_agent(&["land", "--with", &fix, "--ask", "-m", "Fix"]);
    assert!(said.contains("Asked page/worker"), "{said}");
    let said = a.bash("true");
    assert!(b.fails(&["give", &fix, "--to", "me"]).contains("only page/worker can"));
    let said = a.bash(&command(&said, "give"));
    assert!(said.contains("to score"), "{said}");
    wait_for(|| head(&p) == "Fix", LONG);
    let more = write(&mut p.agent("Third"), &p, "src/more.py", "more = 1\n");
    let said = p.fails(&["give", &more, "--to", "page/worker"]);
    assert!(said.contains("Give it to page, who started it"), "{said}");
    p.sound();
}

#[test]
fn an_idle_author_in_t3_code_is_woken() {
    use std::os::unix::fs::PermissionsExt;
    let p = club();
    let (cli, sent) = (p.root.with_file_name("t3"), p.root.with_file_name("sent"));
    let script = format!("#!/bin/sh\n[ \"$2\" = send ] && echo \"$3: $4\" >> {}\n", sent.display());
    std::fs::write(&cli, script).unwrap();
    std::fs::set_permissions(&cli, std::fs::Permissions::from_mode(0o755)).unwrap();
    let mut a = p.agent_in_t3("Page", "thread-1", &cli.display().to_string());
    let (b, mut c) = (p.agent("Score"), p.agent("Third"));
    let fix = edit(&mut a, &p, "src/games.py", "    return a\n", "    return b\n");
    a.stop();
    let said = b.bash_as_agent(&["land", "--with", &fix, "--ask"]);
    assert!(!said.contains("idle"), "{said}");
    wait_for(|| std::fs::read_to_string(&sent).is_ok_and(|s| s.contains(" give ")), LONG);
    // Elsewhere it has to be opened again, and whoever asks is to know.
    let own = write(&mut c, &p, "src/own.py", "own = 1\n");
    c.stop();
    let said = b.bash_as_agent(&["land", "--with", &own, "--ask"]);
    assert!(said.contains("who is idle and sees it with its next prompt"), "{said}");
}
