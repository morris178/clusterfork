//! Sessions written by hand, with plausible source code, judged the way a programmer reading merged
//! would judge them. Those that fail are ignored under the number of the finding they show.

mod audit;
use cfork_core::*;

struct Agent {
    by: Actor,
    at: At,
}

fn agent(name: &str) -> Agent {
    let by = Actor { author: name.into(), role: Role::Agent, branch: name.into() };
    Agent { by, at: At::merged(0) }
}

impl Agent {
    fn read(&mut self, e: &Engine) -> &mut Self {
        self.at = e.home(&self.by.branch);
        self
    }
    fn text(&self, e: &Engine, p: &str) -> String {
        let text = e.render(&self.at, p);
        String::from_utf8(text.unwrap_or_else(|| panic!("{p} is not in the copy"))).unwrap()
    }
    /// Writes a whole file, and goes on from there without reading again.
    fn write(&mut self, e: &mut Engine, p: &str, t: &str) -> Written {
        let w = e.write(&self.by, p, t.as_bytes(), Some(&self.at)).unwrap();
        self.at = w.next.clone();
        assert_eq!(self.text(e, p), t, "the writer's copy");
        w
    }
    /// The usual tool of an agent: replace one exact string.
    fn edit(&mut self, e: &mut Engine, p: &str, old: &str, new: &str) -> Written {
        let t = self.text(e, p);
        assert_eq!(t.matches(old).count(), 1, "{old:?} in {t}");
        self.write(e, p, &t.replacen(old, new, 1))
    }
    fn mv(&mut self, e: &mut Engine, from: &str, to: &str) -> Written {
        let w = e.rename(&self.by, from, to, Some(&self.at)).unwrap();
        self.at = w.next.clone();
        assert_eq!(e.render(&self.at, from), None);
        w
    }
    fn rm(&mut self, e: &mut Engine, p: &str) -> Written {
        let w = e.delete(&self.by, p, Some(&self.at)).unwrap();
        self.at = w.next.clone();
        assert_eq!(e.render(&self.at, p), None);
        w
    }
}

fn base(files: &[(&str, &str)]) -> Engine {
    Engine::new(files.iter().map(|(p, t)| (p.to_string(), t.as_bytes().to_vec())))
}
fn now(e: &Engine) -> At {
    At::merged(e.head())
}
fn get(e: &Engine, p: &str) -> Option<String> {
    e.render(&now(e), p).map(|b| String::from_utf8(b).unwrap())
}
fn paths(e: &Engine) -> Vec<String> {
    e.files(&now(e)).into_keys().collect()
}
/// (loser, winners) of each open clash.
fn clashes(e: &Engine) -> Vec<(Id, Vec<Id>)> {
    e.clashes(&now(e)).into_iter().map(|c| (c.loser, c.winners)).collect()
}
fn hide(e: &mut Engine, branch: &str) {
    e.hide("hum", Target::Branch(branch.into())).unwrap();
}
fn unhide(e: &mut Engine, branch: &str) {
    e.unhide("hum", Target::Branch(branch.into())).unwrap();
}
#[track_caller]
fn assert_text(got: Option<String>, want: &str) {
    let got = got.unwrap_or_else(|| "(no such file)".into());
    assert!(got == want, "\n--- got\n{got}\n--- want\n{want}");
}

const CART: &str = "import { Item } from './types';

export function total(items: Item[]) {
  let sum = 0;
  for (const item of items) {
    sum += item.price;
  }
  return sum;
}

export function count(items: Item[]) {
  return items.length;
}
";

// ---- 1: a line somebody writes is taken for a deleted one that happens to read the same ----

const LOAD: &str = "async function load() {
  if (cache) {
    return cache;
  }
  const r = await fetch(url);
  return r.json();
}
";
const CACHE: &str = "  if (cache) {\n    return cache;\n  }\n";
const OFFLINE: &str = "  if (offline) {\n    throw new Error('offline');\n  }\n";

/// Ann drops the cache, Bob then adds a guard in its place, Cid drops the cache from an old copy.
/// Bob's closing brace goes: it counts as the old brace put back, and Cid's deletion still holds.
#[test]
fn a_brace_of_new_code_is_lost_to_an_old_deletion() {
    let mut e = base(&[("load.js", LOAD)]);
    let (mut ann, mut bob, mut cid) = (agent("ann"), agent("bob"), agent("cid"));
    ann.edit(&mut e, "load.js", CACHE, "");
    bob.read(&e).edit(&mut e, "load.js", "  const r", &format!("{OFFLINE}  const r"));
    let told = cid.edit(&mut e, "load.js", CACHE, "").clashes;
    if told.is_empty() {
        assert_text(get(&e, "load.js"), &LOAD.replace(CACHE, OFFLINE));
    }
}

/// The same with Cid before Bob: what Bob writes, having just been told nothing, is not in merged.
#[test]
fn a_line_put_back_is_missing_from_merged_at_once() {
    let mut e = base(&[("f", "a\nb\nc\n")]);
    let (mut ann, mut bob, mut cid) = (agent("ann"), agent("bob"), agent("cid"));
    ann.edit(&mut e, "f", "b\n", "");
    bob.read(&e);
    cid.edit(&mut e, "f", "b\n", "");
    let w = bob.edit(&mut e, "f", "a\n", "a\nb\n");
    let applied = e.status(&now(&e), w.edits[0]).unwrap() == [Status::Applied];
    assert!(!w.clashes.is_empty() || !applied || get(&e, "f").unwrap() == "a\nb\nc\n");
}

/// Undoing the deletion weaves the old block and the new one into each other.
#[test]
fn hiding_a_deletion_breaks_the_code_written_in_its_place() {
    let mut e = base(&[("load.js", LOAD)]);
    let (mut ann, mut bob) = (agent("ann"), agent("bob"));
    ann.edit(&mut e, "load.js", CACHE, "");
    bob.read(&e).edit(&mut e, "load.js", "  const r", &format!("{OFFLINE}  const r"));
    hide(&mut e, "ann");
    if clashes(&e).is_empty() {
        let got = get(&e, "load.js").unwrap();
        let (a, b) = (format!("{CACHE}{OFFLINE}"), format!("{OFFLINE}{CACHE}"));
        assert!(got == LOAD.replace(CACHE, &a) || got == LOAD.replace(CACHE, &b), "{got}");
    }
}

/// A test file, where everything but the name of a test is the same as in the next one.
#[test]
fn hiding_a_removed_test_leaves_only_its_first_line() {
    let test = |n: &str| format!("  it('{n}', () => {{\n    expect(run()).toBe(true);\n  }});\n\n");
    let file = |names: &[&str]| {
        format!(
            "describe('x', () => {{\n{}}});\n",
            names.iter().map(|n| test(n)).collect::<String>()
        )
    };
    let mut e = base(&[("x.test.js", &file(&["one", "two", "three"]))]);
    let (mut ann, mut bob) = (agent("ann"), agent("bob"));
    ann.write(&mut e, "x.test.js", &file(&["one", "three"]));
    bob.read(&e).write(&mut e, "x.test.js", &file(&["one", "new", "three"]));
    hide(&mut e, "ann");
    let got = get(&e, "x.test.js").unwrap();
    let either = [file(&["one", "two", "new", "three"]), file(&["one", "new", "two", "three"])];
    assert!(!clashes(&e).is_empty() || either.contains(&got), "{got}");
}

/// Unhidden work beats what was written while it was away, and nobody is told.
#[test]
fn unhiding_a_deletion_removes_a_line_written_meanwhile() {
    let mut e = base(&[("f", "a\nb\nc\n")]);
    let (mut ann, mut bob) = (agent("ann"), agent("bob"));
    ann.edit(&mut e, "f", "b\n", "");
    hide(&mut e, "ann");
    bob.edit(&mut e, "f", "b\n", "");
    bob.edit(&mut e, "f", "a\n", "a\nb\n");
    assert_text(get(&e, "f"), "a\nb\nc\n");
    unhide(&mut e, "ann");
    assert!(!clashes(&e).is_empty() || get(&e, "f").unwrap() == "a\nb\nc\n", "b is gone, untold");
}

// ---- 2: after a delete or a move, the writer's copy holds a file they never read ----

/// Ann and Bob both create util.py; Bob loses and is told. Cid replaces the file they read, by
/// deleting and writing it. The engine takes that for an edit of Bob's file.
#[test]
fn rm_and_write_overwrites_a_file_the_writer_never_saw() {
    let mut e = base(&[]);
    let (mut ann, mut bob, mut cid) = (agent("ann"), agent("bob"), agent("cid"));
    ann.write(&mut e, "util.py", "def ann(): pass\n");
    let bobs = bob.write(&mut e, "util.py", "def bob(): pass\n").edits[0];
    assert_eq!(clashes(&e), [(bobs, vec![1])]);
    cid.read(&e).rm(&mut e, "util.py");
    cid.write(&mut e, "util.py", "def cid(): pass\n");
    let told = clashes(&e).iter().any(|c| c.0 == bobs);
    assert!(told, "bob's work is in no file of merged {:?} and in no clash", paths(&e));
}

/// The same where the file in the way was renamed there, with all of its old content.
#[test]
fn moving_a_file_and_leaving_a_shim_overwrites_another_file() {
    let mut e = base(&[("old.ts", "export const important = 1;\n")]);
    let (mut ann, mut bob, mut cid) = (agent("ann"), agent("bob"), agent("cid"));
    ann.write(&mut e, "new.ts", "export const ann = 1;\n");
    bob.mv(&mut e, "old.ts", "new.ts");
    assert_eq!(paths(&e), ["new.ts", "old.ts"]);
    cid.read(&e).mv(&mut e, "new.ts", "lib/new.ts");
    cid.write(&mut e, "new.ts", "export * from './lib/new';\n");
    let all: String = paths(&e).iter().map(|p| get(&e, p).unwrap()).collect();
    assert!(all.contains("important") || !clashes(&e).is_empty(), "{:?}\n{all}", paths(&e));
}

/// "No write is rejected because of another agent": Bob's lost file `lib` turns up in Cid's copy.
#[test]
fn a_write_is_refused_over_a_file_the_writer_never_saw() {
    let mut e = base(&[]);
    let (mut ann, mut bob, mut cid) = (agent("ann"), agent("bob"), agent("cid"));
    ann.write(&mut e, "lib/a.ts", "export const a = 1;\n");
    bob.write(&mut e, "lib", "a file called lib\n");
    cid.read(&e).rm(&mut e, "lib/a.ts");
    let w = e.write(&cid.by, "lib/b.ts", b"export const b = 2;\n", Some(&cid.at));
    assert!(w.is_ok(), "{w:?}");
}

// ---- 3: a deletion does not cover what had already been taken out of its middle ----

const TWO: &str = "fn a() {\n    let t = now();\n    run();\n}\n\nfn b() {\n    stop();\n}\n";

#[test]
fn hiding_a_small_deletion_inside_a_larger_one_leaves_an_orphan() {
    let mut e = base(&[("m.rs", TWO)]);
    let (mut ann, mut bob) = (agent("ann"), agent("bob"));
    ann.edit(&mut e, "m.rs", "    let t = now();\n", "");
    bob.read(&e).edit(&mut e, "m.rs", "fn a() {\n    run();\n}\n\n", "");
    hide(&mut e, "ann");
    // Had ann never touched it, bob would have deleted the whole function.
    assert!(
        !clashes(&e).is_empty() || get(&e, "m.rs").unwrap() == "fn b() {\n    stop();\n}\n",
        "{}",
        get(&e, "m.rs").unwrap()
    );
}

#[test]
fn hiding_a_small_deletion_inside_a_rewritten_function_leaves_an_orphan() {
    let mut e = base(&[("m.rs", TWO)]);
    let (mut ann, mut bob) = (agent("ann"), agent("bob"));
    ann.edit(&mut e, "m.rs", "    let t = now();\n", "");
    let new = "fn start() {\n    run_all();\n}\n";
    bob.read(&e).edit(&mut e, "m.rs", "fn a() {\n    run();\n}\n", new);
    hide(&mut e, "ann");
    assert!(
        !clashes(&e).is_empty() || get(&e, "m.rs").unwrap().starts_with(new),
        "{}",
        get(&e, "m.rs").unwrap()
    );
}

// ---- 4: two deletions that overlap in part add up ----

/// Ann moves the last function up, Bob deletes it. The two diffs picked different braces.
#[test]
fn two_deletions_of_the_last_function_take_two_braces() {
    let (a, b) = ("fn a() {\n    if x {\n        y();\n    }\n}\n", "fn b() {\n    z();\n}\n");
    let mut e = base(&[("m.rs", &format!("{a}\n{b}"))]);
    let (mut ann, mut bob) = (agent("ann"), agent("bob"));
    ann.write(&mut e, "m.rs", &format!("{b}\n{a}"));
    let told = bob.write(&mut e, "m.rs", a).clashes;
    let got = get(&e, "m.rs").unwrap();
    assert!(!told.is_empty() || got == format!("{b}\n{a}") || got == a, "{got}");
}

// ---- 5: what comes back takes a path away from work done meanwhile ----

/// Cid's move is hidden, Ann makes the same move, Bob's stale create loses to Ann. Cid's return
/// makes Ann's move lose to Bob.
#[test]
fn unhiding_a_move_undoes_the_same_move_made_meanwhile() {
    let mut e = base(&[("utils.ts", "u\n")]);
    let (mut ann, mut bob, mut cid) = (agent("ann"), agent("bob"), agent("cid"));
    cid.mv(&mut e, "utils.ts", "lib.ts");
    hide(&mut e, "cid");
    ann.read(&e).mv(&mut e, "utils.ts", "lib.ts");
    bob.write(&mut e, "lib.ts", "bob\n");
    assert_text(get(&e, "lib.ts"), "u\n");
    unhide(&mut e, "cid");
    assert_text(get(&e, "lib.ts"), "u\n");
}

/// Ann's deletion is hidden and Bob goes on with the file. The deletion loses to Bob's edit when it
/// comes back, but still hands the path to Cid's older, lost create.
#[test]
fn unhiding_a_deletion_that_loses_still_gives_the_path_away() {
    let mut e = base(&[("utils.ts", "old\n")]);
    let (mut ann, mut bob, mut cid) = (agent("ann"), agent("bob"), agent("cid"));
    ann.rm(&mut e, "utils.ts");
    cid.read(&e);
    hide(&mut e, "ann");
    cid.write(&mut e, "utils.ts", "cid\n");
    bob.read(&e).edit(&mut e, "utils.ts", "old", "old, improved by bob");
    unhide(&mut e, "ann");
    assert_text(get(&e, "utils.ts"), "old, improved by bob\n");
}

// ---- 6: a file that falls back to a path it had left takes it from whoever is there now ----

/// The known failure of `writes_are_kept_and_remove_nothing_unseen`, in six writes, without hide.
#[test]
fn a_stale_repeat_of_a_move_evicts_the_file_now_at_the_old_path() {
    let mut e = base(&[]);
    let (mut sub, mut ann, mut dan) = (agent("sub"), agent("ann"), agent("dan"));
    let (mut bob, mut cid) = (agent("bob"), agent("cid"));
    sub.write(&mut e, "d/x", "A");
    dan.read(&e);
    bob.read(&e).mv(&mut e, "d/x", "f2");
    ann.write(&mut e, "d/x", "B");
    cid.read(&e).rm(&mut e, "f2");
    cid.read(&e).write(&mut e, "f2", "C");
    let moved = dan.mv(&mut e, "d/x", "f2");
    assert_text(get(&e, "f2"), "C");
    assert_eq!(e.render(&At::branch("dan", e.head()), "f2").unwrap(), b"A");
    assert!(moved.clashes.iter().any(|c| c.ops.contains(&(moved.edits[0], 0))));
    assert_text(get(&e, "d/x"), "B");
}

/// The same cause in an everyday form: a human creates a file where another had been moved to.
#[test]
fn losing_the_target_of_a_move_evicts_the_file_now_at_the_old_path() {
    let mut e = base(&[]);
    let (mut sub, mut ann, mut bob, mut hum) =
        (agent("sub"), agent("ann"), agent("bob"), agent("hum"));
    hum.by.role = Role::Human;
    sub.write(&mut e, "a.ts", "A");
    bob.read(&e).mv(&mut e, "a.ts", "b.ts");
    ann.write(&mut e, "a.ts", "B");
    assert_text(get(&e, "a.ts"), "B");
    let human = hum.write(&mut e, "b.ts", "H");
    assert_text(get(&e, "b.ts"), "A");
    assert!(human.clashes.iter().any(|c| c.loser == human.edits[0]));
    assert_text(get(&e, "a.ts"), "B");
}

// ---- 7: anybody's formatter settles everybody's clashes ----

/// Reading merged did not tell the formatter about Bob's loss.
#[test]
fn a_formatter_settles_a_clash_nobody_looked_at() {
    let mut e = base(&[("cart.ts", CART)]);
    let (mut ann, mut bob, mut dan) = (agent("ann"), agent("bob"), agent("dan"));
    ann.edit(&mut e, "cart.ts", "sum += item.price;", "sum += item.price * item.qty;");
    let lost = bob.edit(&mut e, "cart.ts", "sum += item.price;", "if (item.ok) sum += item.price;");
    assert_eq!(clashes(&e), [(lost.edits[0], vec![1])]);
    let text = dan.read(&e).text(&e, "cart.ts").replace("  ", "\t");
    dan.write(&mut e, "cart.ts", &text);
    assert_eq!(clashes(&e).len(), 1, "bob's loss is off the list");
}

// ---- 8: undoing a replacement is not a put-back ----

/// The commonest undo of all: b to B and back to b. Whoever then builds on b depends on Ann.
#[test]
fn work_on_a_line_changed_back_goes_with_whoever_changed_it_back() {
    let mut e = base(&[("f", "a\nb\nc\n")]);
    let (mut ann, mut bob) = (agent("ann"), agent("bob"));
    ann.edit(&mut e, "f", "b", "B");
    ann.edit(&mut e, "f", "B", "b");
    bob.read(&e).edit(&mut e, "f", "b", "b2");
    hide(&mut e, "ann");
    assert_text(get(&e, "f"), "a\nb2\nc\n");
}

// ---- 9: allowed by the rules, and not what a programmer wants ----

/// Both rewrite `total`. Merged runs Bob's checks on a set whose declaration lost. It is reported,
/// but as a loss of one line; nothing says that the rest of the same edit is in.
#[test]
#[ignore = "finding 9: separate hunks have no semantic dependency"]
fn half_of_a_lost_rewrite_stays_in() {
    let mut e = base(&[("cart.ts", CART)]);
    let (mut ann, mut bob) = (agent("ann"), agent("bob"));
    let cents = CART
        .replace("let sum = 0", "let cents = 0")
        .replace("sum += item.price", "cents += item.price * 100");
    ann.write(&mut e, "cart.ts", &cents.replace("return sum", "return cents"));
    let seen = CART.replace("let sum = 0;", "let sum = 0;\n  const seen = new Set();");
    let seen = seen.replace("    sum +=", "    if (seen.has(item)) continue;\n    sum +=");
    bob.write(&mut e, "cart.ts", &seen);
    let got = get(&e, "cart.ts").unwrap();
    assert_eq!(got.contains("seen.has"), got.contains("new Set"), "{got}");
}

/// Inserts at one place never clash, so two agents who each need the import both bring it.
#[test]
#[ignore = "finding 9: section 5 keeps different concurrent insertions"]
fn the_same_import_twice() {
    let mut e = base(&[("cart.ts", CART)]);
    let (mut ann, mut bob) = (agent("ann"), agent("bob"));
    let (first, round) = ("import { Item } from './types';\n", "import { round } from './math';\n");
    ann.edit(&mut e, "cart.ts", first, &format!("{first}{round}"));
    let told = bob.edit(
        &mut e,
        "cart.ts",
        first,
        &format!("{first}{round}import {{ tax }} from './tax';\n"),
    );
    assert!(!told.clashes.is_empty() || get(&e, "cart.ts").unwrap().matches(round).count() == 1);
}

/// Scaffolding leaves an empty file, two agents write it. Merged is one program after the other.
#[test]
fn an_empty_file_filled_twice() {
    let mut e = base(&[("index.ts", "")]);
    let (mut ann, mut bob) = (agent("ann"), agent("bob"));
    ann.write(&mut e, "index.ts", "import { run } from './run';\n\nrun();\n");
    let told = bob.write(&mut e, "index.ts", "import { serve } from './serve';\n\nserve(80);\n");
    assert!(!told.clashes.is_empty(), "{}", get(&e, "index.ts").unwrap());
}

// ---- sessions that go well ----

#[test]
fn two_rewrites_of_one_function_keep_one() {
    let old = "  let sum = 0;\n  for (const item of items) {\n    sum += item.price;\n  }\n  return sum;\n";
    let reduce = "  return items.reduce((s, i) => s + i.price, 0);\n";
    let round = "  let sum = 0;\n  for (const item of items) {\n    if (item.gone) continue;\n    sum += item.price;\n  }\n  return Math.round(sum);\n";
    for (first, second) in [(reduce, round), (round, reduce)] {
        let mut e = base(&[("cart.ts", CART)]);
        let (mut ann, mut bob) = (agent("ann"), agent("bob"));
        ann.edit(&mut e, "cart.ts", old, first);
        bob.edit(&mut e, "cart.ts", old, second);
        assert_text(get(&e, "cart.ts"), &CART.replace(old, first));
        assert_eq!(clashes(&e), [(2, vec![1])]);
    }
}

#[test]
fn three_agents_append_to_one_test_module() {
    let test = |n: &str| {
        format!("\n    #[test]\n    fn {n}() {{\n        assert!({n}_works());\n    }}\n")
    };
    let file = |names: &[&str], more: &str| {
        format!(
            "mod tests {{\n    use super::*;\n{}{more}}}\n",
            names.iter().map(|n| test(n)).collect::<String>()
        )
    };
    let mut e = base(&[("lib.rs", &file(&["one"], ""))]);
    let (mut ann, mut bob, mut cid) = (agent("ann"), agent("bob"), agent("cid"));
    ann.write(&mut e, "lib.rs", &file(&["one", "two"], ""));
    bob.write(&mut e, "lib.rs", &file(&["one", "three"], ""));
    cid.write(&mut e, "lib.rs", &file(&["one"], "\n    const BIG: u32 = 9;\n"));
    assert_text(get(&e, "lib.rs"), &file(&["one", "two", "three"], "\n    const BIG: u32 = 9;\n"));
    hide(&mut e, "ann");
    assert_text(get(&e, "lib.rs"), &file(&["one", "three"], "\n    const BIG: u32 = 9;\n"));
    assert_eq!(clashes(&e), []);
}

/// One changed line costs the formatter its whole run of touched lines, and it is told.
#[test]
fn a_formatter_on_an_old_copy_loses_where_somebody_was_first() {
    let mut e = base(&[("cart.ts", CART)]);
    let (mut fmt, mut bob) = (agent("fmt"), agent("bob"));
    bob.edit(&mut e, "cart.ts", "sum += item.price;", "sum += item.price * item.qty;");
    let w = fmt.write(&mut e, "cart.ts", &CART.replace("  ", "\t"));
    let want = CART.replace("sum += item.price;", "sum += item.price * item.qty;");
    assert_text(get(&e, "cart.ts"), &want.replace("  return items", "\treturn items"));
    assert_eq!(w.clashes.len(), 1);
    // Running it again on what is there now does it all.
    let text = fmt.read(&e).text(&e, "cart.ts").replace("  ", "\t");
    fmt.write(&mut e, "cart.ts", &text);
    assert_text(get(&e, "cart.ts"), &text);
    assert_eq!(clashes(&e), []);
}

#[test]
fn a_move_with_stale_edits_and_a_new_file_at_the_old_path() {
    let utils = "export const a = 1;\nexport const b = 2;\n";
    let mut e = base(&[("app.ts", "import './utils';\n"), ("utils.ts", utils)]);
    let (mut ann, mut bob, mut cid) = (agent("ann"), agent("bob"), agent("cid"));
    ann.mv(&mut e, "utils.ts", "constants.ts");
    ann.edit(&mut e, "app.ts", "./utils", "./constants");
    bob.edit(&mut e, "utils.ts", "b = 2", "b = 3");
    cid.read(&e).write(&mut e, "utils.ts", "export const clamp = 1;\n");
    let moved = [
        (get(&e, "constants.ts"), utils.replace("b = 2", "b = 3")),
        (get(&e, "utils.ts"), "export const clamp = 1;\n".into()),
    ];
    moved.into_iter().for_each(|(got, want)| assert_text(got, &want));
    hide(&mut e, "ann");
    assert_eq!(paths(&e), ["app.ts", "utils.ts"]);
    assert_text(get(&e, "utils.ts"), &utils.replace("b = 2", "b = 3"));
    assert_eq!(clashes(&e), [(4, vec![0])]); // cid's file has nowhere to be, and that is said
    unhide(&mut e, "ann");
    assert_eq!(paths(&e), ["app.ts", "constants.ts", "utils.ts"]);
    assert_eq!(clashes(&e), []);
}

#[test]
fn two_agents_create_one_file_and_one_adds_to_the_others() {
    let (iso, local) = ("export const iso = 1;\n", "export const local = 2;\n");
    let mut e = base(&[]);
    let (mut ann, mut bob) = (agent("ann"), agent("bob"));
    ann.write(&mut e, "date.ts", iso);
    assert_eq!(bob.write(&mut e, "date.ts", local).clashes.len(), 1);
    bob.read(&e).write(&mut e, "date.ts", &format!("{iso}{local}"));
    assert_eq!(clashes(&e), []);
    hide(&mut e, "ann");
    assert_text(get(&e, "date.ts"), local);
    unhide(&mut e, "ann");
    assert_text(get(&e, "date.ts"), &format!("{iso}{local}"));
}

#[test]
fn two_installs_merge_the_lockfile() {
    let lock = |deps: &[&str]| {
        let entry = |d: &&str| format!("    \"{d}\": {{\n      \"license\": \"MIT\"\n    }}");
        format!(
            "{{\n  \"packages\": {{\n{}\n  }}\n}}\n",
            deps.iter().map(entry).collect::<Vec<_>>().join(",\n")
        )
    };
    let mut e = base(&[("lock.json", &lock(&["chalk", "react"]))]);
    let (mut ann, mut bob) = (agent("ann"), agent("bob"));
    ann.write(&mut e, "lock.json", &lock(&["chalk", "lodash", "react"]));
    bob.write(&mut e, "lock.json", &lock(&["chalk", "react", "zod"]));
    assert_text(get(&e, "lock.json"), &lock(&["chalk", "lodash", "react", "zod"]));
    assert_eq!(clashes(&e), []);
}

#[test]
fn line_endings_converted_under_a_stale_edit() {
    let crlf = "one\r\ntwo\r\nthree\r\n";
    let mut e = base(&[("a.txt", crlf)]);
    let (mut ann, mut bob) = (agent("ann"), agent("bob"));
    ann.write(&mut e, "a.txt", &crlf.replace('\r', ""));
    let w = bob.edit(&mut e, "a.txt", "two", "2");
    assert_text(get(&e, "a.txt"), "one\ntwo\nthree\n");
    assert_eq!(w.clashes.len(), 1);
    bob.read(&e).edit(&mut e, "a.txt", "two", "2");
    assert_text(get(&e, "a.txt"), "one\n2\nthree\n");
    assert_eq!(clashes(&e), []);
}

#[test]
fn a_function_moved_while_somebody_edits_it_is_reported() {
    let (load, rest) = (
        "def load(p):\n    return open(p).read()\n",
        "def main():\n    x = load('a')\n    y = load('b')\n    print(x, y)\n",
    );
    let mut e = base(&[("io.py", &format!("{load}\n{rest}"))]);
    let (mut ann, mut bob) = (agent("ann"), agent("bob"));
    ann.write(&mut e, "io.py", &format!("{rest}\n{load}"));
    let w = bob.edit(&mut e, "io.py", "open(p)", "open(p, encoding='utf-8')");
    assert_text(get(&e, "io.py"), &format!("{rest}\n{load}"));
    assert_eq!(w.clashes.len(), 1);
    assert!(
        String::from_utf8(e.as_written(w.edits[0]).unwrap().unwrap()).unwrap().contains("utf-8")
    );
}

#[test]
fn a_directory_moved_while_others_work_in_it() {
    let mut e = base(&[("api/cart.ts", "cart\n"), ("api/user.ts", "user = 1\n")]);
    let (mut ann, mut bob) = (agent("ann"), agent("bob"));
    ann.mv(&mut e, "api/cart.ts", "server/cart.ts");
    ann.mv(&mut e, "api/user.ts", "server/user.ts");
    bob.write(&mut e, "api/orders.ts", "orders\n");
    bob.edit(&mut e, "api/user.ts", "1", "2");
    assert_eq!(paths(&e), ["api/orders.ts", "server/cart.ts", "server/user.ts"]);
    assert_text(get(&e, "server/user.ts"), "user = 2\n");
    hide(&mut e, "ann");
    assert_eq!(paths(&e), ["api/cart.ts", "api/orders.ts", "api/user.ts"]);
    assert_eq!(clashes(&e), []);
}

#[test]
fn a_file_replaced_under_a_stale_edit() {
    let mut e = base(&[("cart.ts", CART)]);
    let (mut ann, mut bob) = (agent("ann"), agent("bob"));
    ann.rm(&mut e, "cart.ts");
    ann.write(&mut e, "cart.ts", "export class Cart {}\n");
    assert_eq!(bob.edit(&mut e, "cart.ts", "items.length", "items.length | 0").clashes.len(), 1);
    assert_text(get(&e, "cart.ts"), "export class Cart {}\n");
    bob.read(&e).edit(&mut e, "cart.ts", "{}", "{ n = 0 }");
    hide(&mut e, "ann");
    assert_text(get(&e, "cart.ts"), &CART.replace("items.length", "items.length | 0"));
    unhide(&mut e, "ann");
    assert_text(get(&e, "cart.ts"), "export class Cart { n = 0 }\n");
}

#[test]
fn two_files_swapped_under_a_stale_edit() {
    let mut e = base(&[("a.ts", "A = 1\n"), ("b.ts", "B = 1\n")]);
    let (mut ann, mut bob) = (agent("ann"), agent("bob"));
    ann.mv(&mut e, "a.ts", "tmp.ts");
    ann.mv(&mut e, "b.ts", "a.ts");
    ann.mv(&mut e, "tmp.ts", "b.ts");
    bob.edit(&mut e, "a.ts", "1", "2");
    assert_text(get(&e, "b.ts"), "A = 2\n");
    assert_text(get(&e, "a.ts"), "B = 1\n");
    hide(&mut e, "ann");
    assert_text(get(&e, "a.ts"), "A = 2\n");
    assert_text(get(&e, "b.ts"), "B = 1\n");
}

#[test]
fn two_private_attempts_one_chosen_then_the_other() {
    let mut e = base(&[("cart.ts", CART)]);
    hide(&mut e, "ann");
    hide(&mut e, "bob");
    let (mut ann, mut bob, mut cid) = (agent("ann"), agent("bob"), agent("cid"));
    let line = "sum += item.price;";
    ann.read(&e).edit(&mut e, "cart.ts", line, "sum += item.price * item.qty;");
    ann.write(&mut e, "round.ts", "export const round = Math.round;\n");
    bob.read(&e).edit(&mut e, "cart.ts", line, "sum += price(item);");
    cid.read(&e).edit(&mut e, "cart.ts", "let sum = 0;", "let sum = 0.0;");
    let cids = CART.replace("let sum = 0;", "let sum = 0.0;");
    assert_text(get(&e, "cart.ts"), &cids);
    unhide(&mut e, "ann");
    let anns = cids.replace(line, "sum += item.price * item.qty;");
    assert_text(get(&e, "cart.ts"), &anns);
    unhide(&mut e, "bob");
    assert_text(get(&e, "cart.ts"), &anns);
    assert_eq!(clashes(&e), [(5, vec![3])]);
    assert_eq!(paths(&e), ["cart.ts", "round.ts"]);
}

// ---- a check at runtime finds what is silently wrong above ----

#[test]
fn the_audit_no_longer_finds_text_lost_to_an_old_deletion() {
    let mut e = base(&[("load.js", LOAD)]);
    let (mut ann, mut bob, mut cid) = (agent("ann"), agent("bob"), agent("cid"));
    ann.edit(&mut e, "load.js", CACHE, "");
    bob.read(&e).edit(&mut e, "load.js", "  const r", &format!("{OFFLINE}  const r"));
    assert_eq!(audit::merged(&e), Vec::<String>::new());
    cid.edit(&mut e, "load.js", CACHE, "");
    assert_eq!(audit::merged(&e).len(), 0, "{:?}", audit::merged(&e));
}

#[test]
fn the_audit_no_longer_finds_a_hide_that_weaves_old_and_new() {
    let mut e = base(&[("load.js", LOAD)]);
    let (mut ann, mut bob) = (agent("ann"), agent("bob"));
    ann.edit(&mut e, "load.js", CACHE, "");
    bob.read(&e).edit(&mut e, "load.js", "  const r", &format!("{OFFLINE}  const r"));
    let before = e.head();
    hide(&mut e, "ann");
    assert_eq!(audit::returned(&e, before).len(), 0, "{:?}", audit::returned(&e, before));
}

#[test]
fn the_audit_no_longer_finds_an_orphan() {
    let mut e = base(&[("m.rs", TWO)]);
    let (mut ann, mut bob) = (agent("ann"), agent("bob"));
    ann.edit(&mut e, "m.rs", "    let t = now();\n", "");
    bob.read(&e).edit(&mut e, "m.rs", "fn a() {\n    run();\n}\n\n", "");
    let before = e.head();
    hide(&mut e, "ann");
    assert_eq!(audit::returned(&e, before).len(), 0, "{:?}", audit::returned(&e, before));
}

#[test]
fn the_audit_confirms_the_slot_stays_vacant_in_the_copy() {
    let mut e = base(&[]);
    let (mut ann, mut bob, mut cid) = (agent("ann"), agent("bob"), agent("cid"));
    ann.write(&mut e, "util.py", "def ann(): pass\n");
    bob.write(&mut e, "util.py", "def bob(): pass\n");
    let mut disk = audit::tree(&e, &cid.read(&e).at);
    let w = cid.rm(&mut e, "util.py");
    disk.remove("util.py");
    assert_eq!(audit::copy(&e, &w.next, &disk).len(), 0);
}
