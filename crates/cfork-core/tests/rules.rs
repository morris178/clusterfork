//! One small example per rule. Headings follow docs/engine-semantics.md.

use cfork_core::*;
use std::collections::BTreeMap;

fn by(author: &str, role: Role) -> Actor {
    Actor { author: author.into(), role, branch: author.into() }
}
fn ann() -> Actor {
    by("ann", Role::Agent)
}
fn bob() -> Actor {
    by("bob", Role::Agent)
}
fn cid() -> Actor {
    by("cid", Role::Agent)
}
fn hum() -> Actor {
    by("hum", Role::Human)
}

/// An engine with one file `f`.
fn file(content: &str) -> Engine {
    Engine::new([("f".to_string(), content.as_bytes().to_vec())])
}
fn now(e: &Engine) -> At {
    At::merged(e.head())
}
fn get(e: &Engine, at: &At, path: &str) -> Option<String> {
    e.render(at, path).map(|b| String::from_utf8(b).unwrap())
}
fn merged(e: &Engine) -> String {
    get(e, &now(e), "f").unwrap()
}
fn branch(e: &Engine, name: &str) -> String {
    get(e, &At::branch(name, e.head()), "f").unwrap()
}
/// Writes `f` from a copy of merged at `pos`, and returns the edit.
fn put(e: &mut Engine, who: &Actor, pos: Id, content: &str) -> Id {
    e.write(who, "f", content.as_bytes(), Some(&At::merged(pos))).unwrap().edits[0]
}
fn hide(e: &mut Engine, edit: Id) {
    e.hide("hum", Target::Edit(edit)).unwrap();
}
fn unhide(e: &mut Engine, edit: Id) {
    e.unhide("hum", Target::Edit(edit)).unwrap();
}
/// (winners, loser, dependents) of each open clash in merged.
fn clashes(e: &Engine) -> Vec<(Vec<Id>, Id, Vec<Id>)> {
    e.clashes(&now(e)).into_iter().map(|c| (c.winners, c.loser, c.dependents)).collect()
}

const PRICE: &str =
    "def total(items):\n    s = 0\n    for i in items:\n        s += i.price\n    return s\n";

#[test]
fn spec_example_stale_write() {
    let mut e = file(PRICE);
    let a = put(&mut e, &ann(), 0, &PRICE.replace("return s", "return round(s, 2)"));
    let b = e.write(
        &bob(),
        "f",
        PRICE.replace("i.price", "i.price * i.qty").as_bytes(),
        Some(&At::merged(0)),
    );
    let b = b.unwrap();
    let both =
        PRICE.replace("return s", "return round(s, 2)").replace("i.price", "i.price * i.qty");
    assert_eq!(merged(&e), both);
    assert_eq!(b.clashes, []);
    assert_eq!(b.unseen, [a]);
}

#[test]
fn spec_example_true_clash() {
    let mut e = file(PRICE);
    let with = |line: &str| PRICE.replace("s += i.price", line);
    let a = put(&mut e, &ann(), 0, &with("s += i.price * i.qty"));
    let b = put(&mut e, &bob(), 0, &with("s += i.price * i.quantity"));
    assert_eq!(merged(&e), with("s += i.price * i.qty"));
    assert_eq!(branch(&e, "bob"), with("s += i.price * i.quantity"));
    let c = &e.clashes(&now(&e))[0];
    assert_eq!((&c.winners[..], c.loser, &c.path[..]), (&[a][..], b, "f"));
    assert_eq!(&c.winner_lines[0][..], b"        s += i.price * i.qty");
    assert_eq!(&c.loser_lines[0][..], b"        s += i.price * i.quantity");

    let pos = e.head();
    put(&mut e, &bob(), pos, &with("s += i.total"));
    assert_eq!(merged(&e), with("s += i.total"));
    assert_eq!(clashes(&e), []);
}

#[test]
fn a_hidden_replacement_gives_the_line_back() {
    let mut e = file("a\nb\nc\n");
    let first = put(&mut e, &ann(), 0, "a\nB\nc\n");
    hide(&mut e, first);
    assert_eq!(merged(&e), "a\nb\nc\n");
    // It is the same line: bob changes it while the replacement is hidden, and that clashes.
    let pos = e.head();
    let second = put(&mut e, &bob(), pos, "a\nb2\nc\n");
    assert_eq!(merged(&e), "a\nb2\nc\n");
    unhide(&mut e, first);
    assert_eq!(merged(&e), "a\nb2\nc\n");
    assert_eq!(clashes(&e), [(vec![second], first, vec![])]);
}

#[test]
fn hiding_a_replacement_hides_what_replaced_it() {
    let mut e = file("a\n");
    let one = put(&mut e, &ann(), 0, "b\n");
    let two = put(&mut e, &bob(), 1, "c\n");
    let three = put(&mut e, &cid(), 2, "d\n");
    assert_eq!(e.dependencies(three).unwrap().into_iter().collect::<Vec<_>>(), [one, two]);
    assert_eq!(e.dependents(one).unwrap().into_iter().collect::<Vec<_>>(), [two, three]);
    assert_eq!(e.would_hide(&Target::Edit(two)), [three]);
    hide(&mut e, two);
    assert_eq!(merged(&e), "b\n");
    hide(&mut e, one);
    assert_eq!(merged(&e), "a\n");
}

#[test]
fn a_line_deleted_twice_stays_deleted_until_both_are_hidden() {
    let mut e = file("a\nb\nc\n");
    let x = put(&mut e, &ann(), 0, "a\nc\n");
    let y = put(&mut e, &bob(), 0, "a\nc\n");
    assert_eq!(clashes(&e), []);
    hide(&mut e, x);
    assert_eq!(merged(&e), "a\nc\n");
    hide(&mut e, y);
    assert_eq!(merged(&e), "a\nb\nc\n");
}

#[test]
fn identical_changes_are_one_change() {
    let mut e = file("a\n");
    let x = put(&mut e, &ann(), 0, "b\n");
    let y = put(&mut e, &bob(), 0, "b\n");
    assert_eq!(merged(&e), "b\n");
    assert_eq!(clashes(&e), []);
    let why = e.why(&now(&e), "f", 1).unwrap();
    assert_eq!((why.edit, why.also), (x, vec![y]));
    // What builds on it needs only one of them.
    let pos = e.head();
    put(&mut e, &cid(), pos, "c\n");
    hide(&mut e, x);
    assert_eq!(merged(&e), "c\n");
    hide(&mut e, y);
    assert_eq!(merged(&e), "a\n");
}

#[test]
fn knowing_one_of_two_identical_changes_is_knowing_both() {
    let mut e = file("b\n");
    let x = put(&mut e, &ann(), 0, "x\n");
    put(&mut e, &bob(), 0, "x\n");
    e.delete(&cid(), "f", Some(&At::merged(x))).unwrap();
    assert_eq!((get(&e, &now(&e), "f"), clashes(&e)), (None, vec![]));
}

#[test]
fn concurrent_inserts_at_one_place_are_kept_in_order() {
    let mut e = file("a\nz\n");
    put(&mut e, &ann(), 0, "a\n1\nz\n");
    put(&mut e, &bob(), 0, "a\n2\nz\n");
    put(&mut e, &cid(), 0, "a\n3\nz\n");
    assert_eq!(merged(&e), "a\n1\n2\n3\nz\n");
    assert_eq!(clashes(&e), []);
}

#[test]
fn an_insert_below_a_line_someone_else_deletes_is_a_clash() {
    let mut e = file("a\nb\nc\n");
    let x = put(&mut e, &ann(), 0, "a\nc\n");
    let y = put(&mut e, &bob(), 0, "a\nb\nnew\nc\n");
    assert_eq!(merged(&e), "a\nc\n");
    assert_eq!(clashes(&e), [(vec![x], y, vec![])]);
    // Above the line it is not.
    let z = put(&mut e, &cid(), 0, "a\nabove\nb\nc\n");
    assert_eq!(merged(&e), "a\nabove\nc\n");
    assert!(clashes(&e).iter().all(|c| c.1 != z));
}

#[test]
fn an_insert_below_a_hidden_edits_line_goes_with_it() {
    let mut e = file("a\nc\n");
    let x = put(&mut e, &ann(), 0, "a\nb\nc\n");
    let y = put(&mut e, &bob(), 1, "a\nb\nb2\nc\n");
    let z = put(&mut e, &cid(), 2, "a\nb\nb2\nc\nd\n");
    assert_eq!(e.would_hide(&Target::Edit(x)), [y]);
    hide(&mut e, x);
    assert_eq!(merged(&e), "a\nc\nd\n");
    assert_eq!(e.status(&now(&e), z).unwrap(), [Status::Applied]);
}

#[test]
fn an_insert_beside_a_deleted_line_does_not_depend_on_the_deletion() {
    let mut e = file("a\nb\nc\n");
    let x = put(&mut e, &ann(), 0, "a\nc\n");
    put(&mut e, &bob(), 1, "a\nnew\nc\n");
    hide(&mut e, x);
    assert_eq!(merged(&e), "a\nnew\nb\nc\n");
}

#[test]
fn a_put_back_restores_the_original_line() {
    let mut e = file("a\nb\nc\n");
    let deleted = put(&mut e, &ann(), 0, "a\nc\n");
    put(&mut e, &bob(), 1, "a\nb\nc\n");
    assert_eq!(merged(&e), "a\nb\nc\n");
    assert_eq!(e.would_hide(&Target::Edit(deleted)), []);
    hide(&mut e, deleted);
    assert_eq!(merged(&e), "a\nb\nc\n");
    assert_eq!(e.why(&now(&e), "f", 2).unwrap().line, LineRef { edit: 0, index: 2 });
    unhide(&mut e, deleted);
    hide(&mut e, 2);
    assert_eq!(merged(&e), "a\nc\n");
}

#[test]
fn only_the_losing_part_of_an_edit_is_left_out_with_what_builds_on_it() {
    let mut e = file("1\n2\n3\n4\n5\n");
    let x = put(&mut e, &ann(), 0, "one\n2\n3\n4\n5\n");
    let w = e.write(&bob(), "f", b"uno\n2\n3\n4\ncinco\n", Some(&At::merged(0))).unwrap();
    let y = w.edits[0];
    assert_eq!(merged(&e), "one\n2\n3\n4\ncinco\n");
    assert_eq!(e.status(&now(&e), y).unwrap(), [Status::Lost { to: x }, Status::Applied]);
    // Bob goes on from his own text, in both places.
    let z = e.write(&bob(), "f", b"UNO\n2\n3\n4\nCINCO\n", Some(&w.next)).unwrap().edits[0];
    assert_eq!(merged(&e), "one\n2\n3\n4\nCINCO\n");
    assert_eq!(clashes(&e), [(vec![x], y, vec![z])]);
    assert_eq!(branch(&e, "bob"), "UNO\n2\n3\n4\nCINCO\n");
}

#[test]
fn neighbouring_changed_lines_are_one_change() {
    let mut e = file("1\n2\n3\n");
    let x = put(&mut e, &ann(), 0, "one\n2\n3\n");
    let y = put(&mut e, &bob(), 0, "uno\ndos\n3\n");
    assert_eq!(merged(&e), "one\n2\n3\n");
    assert_eq!(clashes(&e), [(vec![x], y, vec![])]);
}

#[test]
fn hiding_the_winner_brings_the_loser_back() {
    let mut e = file("a\n");
    let x = put(&mut e, &ann(), 0, "x\n");
    let y = put(&mut e, &bob(), 0, "y\n");
    hide(&mut e, x);
    assert_eq!((merged(&e), clashes(&e)), ("y\n".into(), vec![]));
    unhide(&mut e, x);
    assert_eq!((merged(&e), clashes(&e)), ("x\n".into(), vec![(vec![x], y, vec![])]));
    // Once somebody has settled it on top of the winner, hiding the winner hides that too.
    let pos = e.head();
    e.write_shown(&cid(), "f", b"settled\n", Some(&At::merged(pos)), &[y]).unwrap();
    assert_eq!((merged(&e), clashes(&e)), ("settled\n".into(), vec![]));
    hide(&mut e, x);
    assert_eq!(merged(&e), "y\n");
}

#[test]
fn hiding_the_basis_of_a_settlement_reopens_the_clash() {
    let mut e = file("a\n");
    let x = put(&mut e, &ann(), 0, "a\nnote\n");
    let y = put(&mut e, &bob(), 0, "b\n");
    assert_eq!(clashes(&e), [(vec![x], y, vec![])]);
    // Cid saw that and changes `a`, which does not build on ann's note.
    let pos = e.head();
    let z =
        e.write_shown(&cid(), "f", b"c\nnote\n", Some(&At::merged(pos)), &[y]).unwrap().edits[0];
    assert_eq!((merged(&e), clashes(&e)), ("c\nnote\n".into(), vec![]));
    // Cid no longer has a decision based on Ann's win. The two
    // replacements compete directly and Bob was first.
    hide(&mut e, x);
    assert_eq!(merged(&e), "b\n");
    assert_eq!(clashes(&e), [(vec![y], z, vec![])]);
}

#[test]
fn three_way_clash() {
    let mut e = file("a\n");
    let x = put(&mut e, &ann(), 0, "x\n");
    let y = put(&mut e, &bob(), 0, "y\n");
    let z = put(&mut e, &cid(), 0, "z\n");
    assert_eq!(clashes(&e), [(vec![x], y, vec![]), (vec![x], z, vec![])]);
    hide(&mut e, x);
    assert_eq!((merged(&e), clashes(&e)), ("y\n".into(), vec![(vec![y], z, vec![])]));
    hide(&mut e, y);
    assert_eq!((merged(&e), clashes(&e)), ("z\n".into(), vec![]));
}

#[test]
fn a_human_wins_over_an_earlier_edit_and_all_that_was_built_on_it() {
    let mut e = file("a\nb\n");
    let x = put(&mut e, &ann(), 0, "x\nb\n");
    let y = put(&mut e, &bob(), 1, "x2\nb\n");
    let w = e.write(&hum(), "f", b"human\nb\n", Some(&At::merged(0))).unwrap();
    assert_eq!(merged(&e), "human\nb\n");
    let h = w.edits[0];
    assert_eq!(w.clashes.len(), 1);
    assert_eq!(clashes(&e), [(vec![h], x, vec![y])]);
}

#[test]
fn what_a_human_builds_on_counts_as_the_humans() {
    let mut e = file("a\n");
    let x = put(&mut e, &ann(), 0, "x\n");
    let y = put(&mut e, &bob(), 0, "y\n");
    // The human works on from bob's branch, where bob's text is what is there.
    let at = At::branch("bob", e.head());
    e.write(&hum(), "f", b"y, reviewed\n", Some(&at)).unwrap();
    assert_eq!(merged(&e), "y, reviewed\n");
    assert_eq!(clashes(&e), [(vec![y], x, vec![])]);
    // But only from then on: it does not beat what another human wrote before that.
    let mut e = file("a\n");
    let x = put(&mut e, &ann(), 0, "x\n");
    let first = put(&mut e, &hum(), 0, "first human\n");
    let h2 = e.write(&by("eve", Role::Human), "f", b"second\n", Some(&At::branch("ann", 1)));
    assert_eq!(merged(&e), "first human\n");
    assert_eq!(clashes(&e), [(vec![first], x, vec![h2.unwrap().edits[0]])]);
}

#[test]
fn a_stale_write_from_a_branch_view() {
    let mut e = file("a\nb\nc\n");
    let x = put(&mut e, &ann(), 0, "A\nb\nc\n");
    put(&mut e, &bob(), 1, "A\nB\nc\n");
    // Cid read ann's branch, which lacks bob's line. Ann's is built on, bob's is untouched.
    let at = At::branch("ann", e.head());
    assert_eq!(get(&e, &at, "f").unwrap(), "A\nb\nc\n");
    let w = e.write(&cid(), "f", b"A!\nb\nC\n", Some(&at)).unwrap();
    assert_eq!(merged(&e), "A!\nB\nC\n");
    assert_eq!(e.dependencies(w.edits[0]).unwrap().into_iter().collect::<Vec<_>>(), [x]);
}

#[test]
fn yield_withdraws_until_the_winner_is_hidden() {
    let mut e = file("a\n-\nb\n");
    let x = put(&mut e, &ann(), 0, "x\n-\nb\n");
    let y = put(&mut e, &bob(), 0, "y\n-\nB\n");
    assert_eq!(e.yield_clash("bob", x), Err(Error::NoSuchClash));
    e.yield_clash("bob", y).unwrap();
    assert_eq!((merged(&e), clashes(&e)), ("x\n-\nB\n".into(), vec![]));
    // Only the part that lost, and also in bob's own view.
    assert_eq!(branch(&e, "bob"), "a\n-\nB\n");
    assert_eq!(e.status(&now(&e), y).unwrap(), [Status::Withdrawn, Status::Applied]);
    // Without the winner there would have been nothing to yield to.
    hide(&mut e, x);
    assert_eq!(merged(&e), "y\n-\nB\n");
    hide(&mut e, y);
    unhide(&mut e, y);
    unhide(&mut e, x);
    assert_eq!(merged(&e), "x\n-\nB\n");
    assert_eq!(e.as_written(y).unwrap().unwrap(), b"y\n-\nB\n");
}

#[test]
fn yielding_does_not_give_up_another_branchs_work() {
    let mut e = file("a\n");
    let x = put(&mut e, &ann(), 0, "x\n");
    let w = e.write(&bob(), "f", b"y\n", Some(&At::merged(0))).unwrap();
    let (y, y_copy) = (w.edits[0], w.next);
    let z = e.write(&cid(), "f", b"y\ncid\n", Some(&y_copy)).unwrap().edits[0];
    assert_eq!(clashes(&e), [(vec![x], y, vec![z])]);
    e.yield_clash("bob", y).unwrap();
    // Bob is out of it; cid's loss is now a clash of its own, and cid's view is intact.
    assert_eq!(clashes(&e), [(vec![x], z, vec![])]);
    assert_eq!(branch(&e, "cid"), "y\ncid\n");
    assert_eq!(branch(&e, "bob"), "a\n");
}

/// Hiding the winner also removes the reason for withdrawing.
#[test]
fn withdrawing_is_undone_when_the_human_winner_is_hidden() {
    let mut e = file("a\n");
    let x = put(&mut e, &ann(), 0, "x\n");
    let y = put(&mut e, &bob(), 0, "y\n");
    let other = put(&mut e, &hum(), 0, "human\n");
    e.yield_clash("ann", x).unwrap();
    hide(&mut e, other);
    assert_eq!(merged(&e), "x\n");
    put(&mut e, &cid(), 1, "x, cid\n");
    assert_eq!(merged(&e), "x, cid\n");
    assert_eq!(clashes(&e), [(vec![x], y, vec![])]);
}

#[test]
fn a_branch_editing_while_hidden() {
    let mut e = file("a\nb\n");
    put(&mut e, &ann(), 0, "A\nb\n");
    e.hide("hum", Target::Branch("ann".into())).unwrap();
    assert_eq!(merged(&e), "a\nb\n");
    // Ann's home is now her branch view, and it goes on working.
    let home = e.home("ann");
    assert_eq!(get(&e, &home, "f").unwrap(), "A\nb\n");
    e.write(&ann(), "f", b"A\nb, ann\n", Some(&home)).unwrap();
    assert_eq!((merged(&e), branch(&e, "ann")), ("a\nb\n".into(), "A\nb, ann\n".into()));
    // Meanwhile bob takes line 1. Ann returns behind him.
    let pos = e.head();
    let y = put(&mut e, &bob(), pos, "bob\nb\n");
    e.unhide("hum", Target::Branch("ann".into())).unwrap();
    assert_eq!(merged(&e), "bob\nb, ann\n");
    assert_eq!(clashes(&e), [(vec![y], 1, vec![])]);
}

#[test]
fn a_stale_write_against_ones_own_earlier_write_is_a_clash_too() {
    let mut e = file("a\n");
    let x = put(&mut e, &ann(), 0, "x\n");
    let y = put(&mut e, &ann(), 0, "y\n");
    assert_eq!((merged(&e), clashes(&e)), ("x\n".into(), vec![(vec![x], y, vec![])]));
    // The copy a write returns avoids that.
    let mut e = file("a\n");
    let w = e.write(&ann(), "f", b"x\n", Some(&At::merged(0))).unwrap();
    put(&mut e, &bob(), 0, "a\nbob\n");
    e.write(&ann(), "f", b"y\n", Some(&w.next)).unwrap();
    assert_eq!(merged(&e), "y\n");
}

#[test]
fn blind_writes_use_the_current_version() {
    let mut e = file("a\nb\n");
    put(&mut e, &ann(), 0, "A\nb\n");
    let w = e.write(&bob(), "f", b"new\n", None).unwrap();
    assert_eq!(merged(&e), "new\n");
    assert!(e.edit(w.edits[0]).unwrap().blind);
}

#[test]
fn writing_what_is_there_is_not_an_edit() {
    let mut e = file("a\n");
    let w = e.write(&ann(), "f", b"a\n", Some(&At::merged(0))).unwrap();
    assert_eq!((w.edits, e.head()), (vec![], 0));
}

// ---- files ----

#[test]
fn renames_do_not_disturb_edits() {
    let mut e = file("a\nb\n");
    let r = e.rename(&ann(), "f", "g", Some(&At::merged(0))).unwrap().edits[0];
    put(&mut e, &bob(), 0, "a\nB\n");
    assert_eq!(get(&e, &now(&e), "f"), None);
    assert_eq!(get(&e, &now(&e), "g").unwrap(), "a\nB\n");
    assert_eq!(clashes(&e), []);
    assert_eq!(e.dependents(r).unwrap().len(), 0);
    hide(&mut e, r);
    assert_eq!(merged(&e), "a\nB\n");
}

#[test]
fn concurrent_renames_clash_like_lines() {
    let mut e = file("a\n");
    let x = e.rename(&ann(), "f", "g", Some(&At::merged(0))).unwrap().edits[0];
    let y = e.rename(&bob(), "f", "h", Some(&At::merged(0))).unwrap().edits[0];
    assert_eq!(e.files(&now(&e)).into_keys().collect::<Vec<_>>(), ["g"]);
    assert_eq!(clashes(&e), [(vec![x], y, vec![])]);
    let z = e.rename(&cid(), "f", "g", Some(&At::merged(0))).unwrap().edits[0];
    assert!(clashes(&e).iter().all(|c| c.1 != z), "the same rename twice is one");
    hide(&mut e, x);
    hide(&mut e, z);
    assert_eq!(e.files(&now(&e)).into_keys().collect::<Vec<_>>(), ["h"]);
}

#[test]
fn an_edit_wins_over_a_concurrent_delete_in_either_order() {
    for delete_first in [true, false] {
        let mut e = file("a\n");
        let mut delete = None;
        if delete_first {
            delete = Some(e.delete(&ann(), "f", Some(&At::merged(0))).unwrap().edits[0]);
            assert_eq!(get(&e, &now(&e), "f"), None);
        }
        let x = put(&mut e, &bob(), 0, "b\n");
        let d =
            delete.unwrap_or_else(|| e.delete(&ann(), "f", Some(&At::merged(0))).unwrap().edits[0]);
        assert_eq!(merged(&e), "b\n");
        assert_eq!(clashes(&e), [(vec![x], d, vec![])]);
        // Deleting it again, having seen the edit, settles that.
        let at = now(&e);
        e.delete(&ann(), "f", Some(&at)).unwrap();
        assert_eq!((get(&e, &now(&e), "f"), clashes(&e)), (None, vec![]));
    }
}

#[test]
fn a_humans_delete_wins_over_an_agents_edit() {
    let mut e = file("a\n");
    let d = e.delete(&hum(), "f", Some(&At::merged(0))).unwrap().edits[0];
    let w = e.write(&ann(), "f", b"b\n", Some(&At::merged(0))).unwrap();
    assert_eq!(get(&e, &now(&e), "f"), None);
    assert_eq!(w.clashes[0].winners, [d]);
    assert_eq!(branch(&e, "ann"), "b\n");
}

#[test]
fn two_files_created_at_one_path() {
    let mut e = Engine::new([]);
    let x = e.write(&ann(), "new", b"ann\n", Some(&At::merged(0))).unwrap().edits[0];
    let w = e.write(&bob(), "new", b"bob\n", Some(&At::merged(0))).unwrap();
    assert_eq!(get(&e, &now(&e), "new").unwrap(), "ann\n");
    assert_eq!(get(&e, &At::branch("bob", e.head()), "new").unwrap(), "bob\n");
    assert_eq!((&w.clashes[0].winners[..], w.clashes[0].loser), (&[x][..], w.edits[0]));
    // Bob settles it by editing the file that is there, knowing of both.
    let at = now(&e);
    e.write(&bob(), "new", b"ann\nbob\n", Some(&at)).unwrap();
    assert_eq!(clashes(&e), []);
    assert_eq!(get(&e, &now(&e), "new").unwrap(), "ann\nbob\n");
    // Hiding ann's file gives bob's the path.
    hide(&mut e, x);
    assert_eq!(get(&e, &now(&e), "new").unwrap(), "bob\n");
}

#[test]
fn the_same_file_created_twice_is_one_file() {
    let mut e = Engine::new([]);
    let x = e.write(&ann(), "new", b"same\n", Some(&At::merged(0))).unwrap().edits[0];
    let w = e.write(&bob(), "new", b"same\n", Some(&At::merged(0))).unwrap();
    assert_eq!(w.clashes, []);
    e.write(&bob(), "new", b"same, bob\n", Some(&w.next)).unwrap();
    assert_eq!(get(&e, &now(&e), "new").unwrap(), "same, bob\n");
    hide(&mut e, x);
    assert_eq!(get(&e, &now(&e), "new").unwrap(), "same, bob\n");
}

#[test]
fn a_rename_onto_a_path_taken_meanwhile_stays_where_it_was() {
    let mut e = file("f\n");
    let x = e.write(&ann(), "g", b"ann\n", Some(&At::merged(0))).unwrap().edits[0];
    let y = e.rename(&bob(), "f", "g", Some(&At::merged(0))).unwrap().edits[0];
    assert_eq!(get(&e, &now(&e), "g").unwrap(), "ann\n");
    assert_eq!(merged(&e), "f\n");
    assert_eq!(clashes(&e), [(vec![x], y, vec![])]);
    hide(&mut e, x);
    assert_eq!(get(&e, &now(&e), "g").unwrap(), "f\n");
}

#[test]
fn a_file_and_a_directory_cannot_share_a_path() {
    let mut e = Engine::new([]);
    let x = e.write(&ann(), "d", b"file\n", Some(&At::merged(0))).unwrap().edits[0];
    let y = e.write(&bob(), "d/x", b"inside\n", Some(&At::merged(0))).unwrap().edits[0];
    assert_eq!(e.files(&now(&e)).into_keys().collect::<Vec<_>>(), ["d"]);
    assert_eq!(clashes(&e), [(vec![x], y, vec![])]);
    let blocked = e.write(&cid(), "d/y", b"", Some(&At::merged(1)));
    assert_eq!(blocked, Err(Error::Blocked("d/y".into())));
}

#[test]
fn renaming_over_a_file_replaces_it() {
    let mut e = Engine::new([("f".into(), b"f\n".to_vec()), ("g".into(), b"g\n".to_vec())]);
    let w = e.rename(&ann(), "f", "g", Some(&At::merged(0))).unwrap();
    assert_eq!(w.edits.len(), 2);
    assert_eq!(e.files(&now(&e)).into_keys().collect::<Vec<_>>(), ["g"]);
    assert_eq!(get(&e, &now(&e), "g").unwrap(), "f\n");
    assert_eq!(clashes(&e), []);
}

/// "An edit wins over a delete" must not cost a third party their file.
#[test]
fn a_file_revived_by_a_stale_edit_does_not_take_its_path_back() {
    let mut e = file("old\n");
    e.delete(&ann(), "f", Some(&At::merged(0))).unwrap();
    let new = e.write(&cid(), "f", b"new\n", Some(&At::merged(1))).unwrap().edits[0];
    let w = e.write(&bob(), "f", b"old, bob\n", Some(&At::merged(0))).unwrap();
    assert_eq!(merged(&e), "new\n");
    assert_eq!((&w.clashes[0].winners[..], w.clashes[0].loser), (&[new][..], w.edits[0]));
    assert_eq!(branch(&e, "bob"), "old, bob\n");
}

#[test]
fn a_hidden_deletion_reopens_a_claim_on_a_vacated_path() {
    let mut e = Engine::new([("g".into(), b"old g\n".to_vec()), ("h".into(), b"h\n".to_vec())]);
    let deleted = e.delete(&ann(), "g", Some(&At::merged(0))).unwrap().edits[0];
    let moved = e.rename(&bob(), "h", "g", Some(&At::merged(1))).unwrap().edits[0];
    hide(&mut e, deleted);
    assert_eq!(get(&e, &now(&e), "g").unwrap(), "old g\n");
    assert_eq!(get(&e, &now(&e), "h").unwrap(), "h\n");
    assert_eq!(clashes(&e), [(vec![0], moved, vec![])]);
    hide(&mut e, moved);
    assert_eq!(get(&e, &now(&e), "g").unwrap(), "old g\n");
}

/// A human can change the file they read. A stale create is a new claim.
#[test]
fn the_first_holder_keeps_the_slot_against_a_stale_human_create() {
    let mut e = Engine::new([("f".into(), b"f\n".to_vec()), ("g".into(), b"g\n".to_vec())]);
    e.write(&bob(), "g", b"g, bob\n", None).unwrap();
    let moved = e.rename(&ann(), "g", "h", None).unwrap().edits[0];
    e.write(&cid(), "g", b"cid\n", None).unwrap();
    let w = e.write(&hum(), "h", b"human\n", Some(&At::merged(0))).unwrap();
    assert_eq!(get(&e, &now(&e), "g").unwrap(), "cid\n");
    assert_eq!(get(&e, &now(&e), "h").unwrap(), "g, bob\n");
    assert_eq!(clashes(&e), [(vec![moved], w.edits[0], vec![])]);
    assert_eq!(get(&e, &At::branch("hum", e.head()), "h").unwrap(), "human\n");
}

#[test]
fn when_the_holder_leaves_the_slot_stays_vacant() {
    let mut e = Engine::new([]);
    e.write(&ann(), "new", b"ann\n", Some(&At::merged(0))).unwrap();
    e.write(&bob(), "new", b"bob\n", Some(&At::merged(0))).unwrap();
    let at = now(&e);
    let mut moved = Engine::replay([], e.log().to_vec()).unwrap();
    e.delete(&ann(), "new", Some(&at)).unwrap();
    assert_eq!(get(&e, &now(&e), "new"), None);
    assert_eq!(clashes(&e), [(vec![1], 2, vec![])]);
    moved.rename(&ann(), "new", "newer", Some(&at)).unwrap();
    assert_eq!(get(&moved, &now(&moved), "new"), None);
    assert_eq!(clashes(&moved), [(vec![1], 2, vec![])]);
    assert_eq!(get(&moved, &now(&moved), "newer").unwrap(), "ann\n");
}

/// Found by the property tests: ann's earlier, lost rename must not come true when the file she
/// wanted to displace moves away over hers.
#[test]
fn renaming_over_a_file_settles_where_that_file_wanted_to_go() {
    let mut e = Engine::new([("f".into(), b"f\n".to_vec()), ("g".into(), b"g\n".to_vec())]);
    let bobs = e.write(&bob(), "g", b"g, bob\n", Some(&At::merged(0))).unwrap().edits[0];
    let lost = e.rename(&ann(), "f", "g", Some(&At::merged(0))).unwrap().edits[1];
    assert!(clashes(&e).contains(&(vec![bobs], lost, vec![])));
    assert_eq!(e.files(&now(&e)).into_keys().collect::<Vec<_>>(), ["f", "g"]);
    let at = now(&e);
    e.rename(&cid(), "g", "f", Some(&at)).unwrap();
    assert_eq!(e.files(&now(&e)).into_keys().collect::<Vec<_>>(), ["f"]);
    assert_eq!(merged(&e), "g, bob\n");
}

/// Found by the property tests: whoever has just read merged gets the path they write to, also
/// where a human's file had already lost it.
#[test]
fn a_path_lost_before_stays_lost_to_those_who_knew() {
    let mut e = Engine::new([("f".into(), b"f\n".to_vec()), ("g".into(), b"g\n".to_vec())]);
    e.rename(&hum(), "f", "d", Some(&At::merged(0))).unwrap();
    let eves = e.write(&by("eve", Role::Human), "d", b"eve\n", Some(&At::merged(0))).unwrap();
    assert_eq!(get(&e, &now(&e), "d").unwrap(), "f\n");
    let at = now(&e);
    e.rename(&ann(), "g", "d", Some(&at)).unwrap();
    assert_eq!(get(&e, &now(&e), "d").unwrap(), "g\n");
    // The losing file is still a different file, even if a human edits it.
    e.write(&by("eve", Role::Human), "d", b"eve!\n", Some(&eves.next)).unwrap();
    assert_eq!(get(&e, &now(&e), "d").unwrap(), "g\n");
    assert_eq!(get(&e, &At::branch("eve", e.head()), "d").unwrap(), "eve!\n");
}

/// Found by the property tests: this was refused.
#[test]
fn creating_a_file_again_after_yielding_it() {
    let mut e = Engine::new([]);
    e.write(&ann(), "d", b"ann\n", Some(&At::merged(0))).unwrap();
    let w = e.write(&bob(), "d", b"bob\n", Some(&At::merged(0))).unwrap();
    e.write(&cid(), "d", b"bob\n", Some(&At::merged(0))).unwrap();
    e.yield_clash("bob", w.edits[0]).unwrap();
    let at = At::branch("bob", e.head());
    assert_eq!(get(&e, &at, "d"), None);
    let w = e.write(&bob(), "d", b"bob\n", Some(&at)).unwrap();
    assert_eq!(get(&e, &w.next, "d").unwrap(), "bob\n");
}

// ---- bytes ----

#[test]
fn bytes_survive() {
    let odd: [&[u8]; 8] = [
        b"",
        b"\n",
        b"no newline",
        b"crlf\r\nmixed\nend\r\n",
        b"\r",
        b"\n\n\n",
        b"\xff\xfe not utf-8 \x80\n\xc3\x28",
        b"nul \0 \n binary \n",
    ];
    for from in odd {
        for to in odd {
            let mut e = Engine::new([("f".to_string(), from.to_vec())]);
            assert_eq!(e.render(&At::merged(0), "f").unwrap(), from);
            e.write(&ann(), "f", to, Some(&At::merged(0))).unwrap();
            assert_eq!(e.render(&now(&e), "f").unwrap(), to);
            assert_eq!(e.files(&now(&e)).len(), 1);
            e.write(&ann(), "g", to, Some(&now(&e))).unwrap();
            assert_eq!(e.render(&now(&e), "g").unwrap(), to);
        }
    }
}

/// If lines carried their newline, this would give "a\nbc\n".
#[test]
fn a_missing_final_newline_never_joins_two_lines() {
    let mut e = file("a\n");
    put(&mut e, &ann(), 0, "a\nb");
    put(&mut e, &bob(), 0, "a\nc\n");
    assert_eq!(merged(&e), "a\nc\nb");
}

#[test]
fn concurrent_binary_edits_clash_as_a_whole() {
    let mut e = Engine::new([("f".to_string(), b"\0\n1\n2".to_vec())]);
    let x = e.write(&ann(), "f", b"\0\n1\nann", Some(&At::merged(0))).unwrap().edits[0];
    let y = e.write(&bob(), "f", b"\0\nbob\n2", Some(&At::merged(0))).unwrap().edits[0];
    assert_eq!(e.render(&now(&e), "f").unwrap(), b"\0\n1\nann");
    assert_eq!(clashes(&e), [(vec![x], y, vec![])]);
    // Text added to what another turned into a binary file is a clash, not a mixture.
    let mut e = file("a\n");
    e.write(&ann(), "f", b"\0", Some(&At::merged(0))).unwrap();
    put(&mut e, &bob(), 0, "top\na\n");
    assert_eq!(e.render(&now(&e), "f").unwrap(), b"\0");
}

// ---- log ----

#[test]
fn changed_reports_only_files_whose_bytes_changed() {
    let mut e = Engine::new([("f".into(), b"a\n".to_vec()), ("g".into(), b"g\n".to_vec())]);
    let x = put(&mut e, &ann(), 0, "x\n");
    let y = put(&mut e, &bob(), 0, "y\n");
    let changed = |e: &Engine, from| e.changed(&View::Merged, from, e.head());
    assert_eq!(changed(&e, 0), ["f"]);
    assert_eq!(changed(&e, x), [] as [&str; 0], "bob lost, so nothing changed");
    e.yield_clash("bob", y).unwrap();
    assert_eq!(changed(&e, y), [] as [&str; 0]);
    let pos = e.head();
    e.hide("hum", Target::Branch("ann".into())).unwrap();
    assert_eq!(changed(&e, pos), ["f"]);
    e.rename(&cid(), "g", "h", Some(&now(&e))).unwrap();
    assert_eq!(changed(&e, pos + 1), ["g", "h"]);
}

#[test]
fn replay_rejects_events_that_do_not_fit() {
    let mut e = file("a\n");
    put(&mut e, &ann(), 0, "b\n");
    put(&mut e, &ann(), 1, "c\n");
    let base = [("f".to_string(), b"a\n".to_vec())];
    assert!(Engine::replay(base.clone(), e.log().to_vec()).is_ok());
    let gap = e.log()[1..].to_vec();
    assert_eq!(Engine::replay(base, gap).err(), Some(Error::BadEvent(1)));
    assert_eq!(e.hide("hum", Target::Edit(9)), Err(Error::NoSuchEdit(9)));
    assert_eq!(e.write(&ann(), "f", b"", Some(&At::merged(9))), Err(Error::BadCopy));
}

#[test]
fn restored_lines_and_unrelated_work_survive_without_the_deletion() {
    let mut e = file("a\nb\nc\nd\ne");
    let cut = put(&mut e, &ann(), 0, "a\nd\ne");
    let restore = put(&mut e, &bob(), cut, "a\nb\nc\nnew\nd\nE");
    assert_eq!(e.edit(restore).unwrap().ops[0].restores.len(), 2);
    assert!(e.dependencies(restore).unwrap().is_empty());
    hide(&mut e, cut);
    assert_eq!(merged(&e), "a\nb\nc\nnew\nd\nE");
    assert_eq!(clashes(&e), []);
    hide(&mut e, restore);
    assert_eq!(merged(&e), "a\nb\nc\nd\ne");
}

#[test]
fn a_restore_cancels_only_the_deletions_its_writer_read() {
    let mut e = file("a\nb\nc");
    let cut = put(&mut e, &ann(), 0, "a\nc");
    let second = put(&mut e, &cid(), 0, "a\nc");
    let restore = put(&mut e, &bob(), cut, "a\nb\nc");
    assert_eq!(merged(&e), "a\nc");
    assert_eq!(clashes(&e), [(vec![second], restore, vec![])]);
    hide(&mut e, second);
    assert_eq!(merged(&e), "a\nb\nc");
}

#[test]
fn hiding_a_restore_reopens_a_later_replacement_against_the_cut() {
    let mut e = file("a\nb\nc");
    let cut = put(&mut e, &ann(), 0, "a\nc");
    let restore = put(&mut e, &bob(), cut, "a\nb\nc");
    let replace = put(&mut e, &cid(), restore, "a\nx\nc");
    hide(&mut e, restore);
    assert_eq!(merged(&e), "a\nc");
    assert_eq!(clashes(&e), [(vec![cut], replace, vec![])]);
    hide(&mut e, cut);
    assert_eq!(merged(&e), "a\nx\nc");
}

#[test]
fn the_only_seen_author_of_the_same_change_is_hidden() {
    let mut e = file("b");
    let x = put(&mut e, &ann(), 0, "x");
    let y = put(&mut e, &bob(), 0, "x");
    let d = e.delete(&cid(), "f", Some(&At::merged(x))).unwrap().edits[0];
    assert_eq!(get(&e, &now(&e), "f"), None);
    hide(&mut e, x);
    assert_eq!(merged(&e), "x");
    assert_eq!(clashes(&e), [(vec![y], d, vec![])]);
    unhide(&mut e, x);
    hide(&mut e, y);
    assert_eq!(get(&e, &now(&e), "f"), None);
    assert_eq!(clashes(&e), []);
}

#[test]
fn hiding_a_move_does_not_leave_a_vacancy() {
    let mut e = file("original");
    let rename = e.rename(&ann(), "f", "g", None).unwrap().edits[0];
    let create = e.write(&bob(), "f", b"new", None).unwrap().edits[0];
    hide(&mut e, rename);
    assert_eq!(merged(&e), "original");
    assert_eq!(clashes(&e), [(vec![0], create, vec![])]);
}

#[test]
fn hidden_inserts_do_not_steer_the_order_of_the_others() {
    let mut e = file("z");
    let x = put(&mut e, &ann(), 0, "first\nz");
    put(&mut e, &bob(), 0, "second\nz");
    put(&mut e, &cid(), x, "third\nfirst\nz");
    hide(&mut e, x);
    assert_eq!(merged(&e), "second\nthird\nz");
}

#[test]
fn rejoining_a_clash_keeps_the_incumbent_and_reports_the_whole_loss() {
    let mut e = file("base");
    let a = put(&mut e, &ann(), 0, "x");
    let child = put(&mut e, &ann(), a, "x2");
    hide(&mut e, a);
    let b = put(&mut e, &bob(), 0, "y");
    unhide(&mut e, a);
    assert_eq!(merged(&e), "y");
    assert_eq!(clashes(&e), [(vec![b], a, vec![child])]);
    assert_eq!(branch(&e, "ann"), "x2");
    hide(&mut e, b);
    assert_eq!(merged(&e), "x2");
}

#[test]
fn unhide_keeps_the_file_created_in_the_meantime() {
    let mut e = Engine::new([]);
    let a = put(&mut e, &ann(), 0, "x");
    hide(&mut e, a);
    let b = put(&mut e, &bob(), 2, "y");
    unhide(&mut e, a);
    assert_eq!(merged(&e), "y");
    assert_eq!(clashes(&e), [(vec![b], a, vec![])]);
}

#[test]
fn unrelated_write_during_hide_preserves_an_old_clash() {
    let mut e = file("a\nb");
    let a = put(&mut e, &ann(), 0, "x\nb");
    let b = put(&mut e, &bob(), 0, "y\nb");
    hide(&mut e, a);
    put(&mut e, &cid(), 3, "y\nB");
    unhide(&mut e, a);
    assert_eq!(merged(&e), "x\nB");
    assert_eq!(clashes(&e), [(vec![a], b, vec![])]);
}

#[test]
fn fresh_edit_of_a_restored_line() {
    let mut e = Engine::new([("f".into(), b"".to_vec()), ("g".into(), b"a\n\na".to_vec())]);
    let r = e.rename(&ann(), "g", "f", None).unwrap();
    let x = e.write(&cid(), "f", b"a", None).unwrap();
    e.write(&ann(), "f", b"b\0", Some(&r.next)).unwrap();
    e.write(&ann(), "g", b"a\na", Some(&At::set([3], 4))).unwrap();
    e.hide("h", Target::Branch("ann".into())).unwrap();
    e.write(&ann(), "f", b"b2\0", None).unwrap();
    e.write(&cid(), "f", b"", Some(&x.next)).unwrap();
    e.unhide("h", Target::Branch("ann".into())).unwrap();
    assert_eq!(merged(&e), "a\n");
    put(&mut e, &ann(), 9, "new\n");
    assert_eq!(merged(&e), "new\n", "{:?}", e.log());
}

#[test]
fn replacing_a_line_restored_in_a_mixed_op() {
    let mut e = file("a\nb\nc\nd\ne\nf\ng");
    put(&mut e, &bob(), 0, "a\nc\nd\ne\nf\ng");
    put(&mut e, &bob(), 1, "x");
    put(&mut e, &ann(), 0, "a\nb\nx\nd\nnote\ne\nf\ng");
    put(&mut e, &ann(), 2, "y");
    put(&mut e, &hum(), 1, "a\nc\nd\ng");
    assert_eq!(merged(&e), "a\nx\nd\nnote\ng");
    put(&mut e, &ann(), 5, "a\nb\ny\nd");
    put(&mut e, &ann(), 6, "g");
    assert_eq!(merged(&e), "g", "{:?}", e.log());
}

#[test]
fn a_restore_can_be_edited_after_a_human_cut() {
    let mut e = file("\n");
    put(&mut e, &bob(), 0, "\nx");
    put(&mut e, &ann(), 0, "\n\nx");
    put(&mut e, &ann(), 2, "\ny");
    e.write(&hum(), "f", b"x", Some(&At::set([2, 3], 3))).unwrap();
    put(&mut e, &ann(), 4, "");
    assert_eq!(merged(&e), "");
    let r = put(&mut e, &ann(), 5, "x");
    assert_eq!(e.as_written(r).unwrap().unwrap(), b"x", "{:?}", e.log());
    assert_eq!(merged(&e), "x");
}

#[test]
fn the_old_losers_continuation_counts_as_intervening_work() {
    let mut e = file("base");
    let a = put(&mut e, &ann(), 0, "x");
    let b = put(&mut e, &bob(), 0, "y");
    hide(&mut e, a);
    put(&mut e, &cid(), 3, "y again");
    unhide(&mut e, a);
    assert_eq!(merged(&e), "y again");
    assert_eq!(clashes(&e), [(vec![b], a, vec![])]);
}

#[test]
fn writing_after_two_branches_rejoin() {
    let mut e = Engine::new([("f".into(), vec![]), ("g".into(), vec![])]);
    e.hide("h", Target::Branch("bob".into())).unwrap();
    e.write(&ann(), "g", b"\n\n", None).unwrap();
    unhide(&mut e, 2);
    e.hide("h", Target::Branch("ann".into())).unwrap();
    e.write(&ann(), "g", b"x\n\n", None).unwrap();
    e.write(&ann(), "f", b"x", None).unwrap();
    e.write(&cid(), "d/x", b"", None).unwrap();
    e.write(&cid(), "g", b"\n", Some(&At::branch("ann", 7))).unwrap();
    e.rename(&bob(), "g", "f", Some(&At::set([7, 8], 8))).unwrap();
    e.delete(&bob(), "f", None).unwrap();
    e.write(&ann(), "g", b"b\0", None).unwrap();
    e.unhide("h", Target::Branch("bob".into())).unwrap();
    put(&mut e, &bob(), 7, "x");
    e.unhide("h", Target::Branch("ann".into())).unwrap();
    // Bob deleted the moved file during Ann's absence. That deletion
    // survives her return even against the later binary rewrite.
    assert_eq!(e.status(&now(&e), 11).unwrap(), [Status::Applied]);
    assert!(clashes(&e).contains(&(vec![11], 2, vec![5, 8, 12])));
    let r = e.write(&ann(), "g", b"x\n", None).unwrap();
    assert_eq!(get(&e, &now(&e), "g").unwrap(), "x\n", "{r:?}");
}

#[test]
fn a_dormant_restore_does_not_prevent_file_deletion() {
    let mut e = file("a\nb");
    let cut = put(&mut e, &ann(), 0, "a");
    put(&mut e, &bob(), cut, "a\nb");
    e.delete(&cid(), "f", Some(&At::merged(0))).unwrap();
    hide(&mut e, cut);
    assert_eq!(get(&e, &now(&e), "f"), None);
    assert_eq!(clashes(&e), []);
}

#[test]
fn a_line_can_come_back_beside_its_replacement() {
    let mut e = file("a\nb");
    let cut = put(&mut e, &ann(), 0, "a\nx");
    put(&mut e, &bob(), cut, "a\nb\nx");
    hide(&mut e, cut);
    assert_eq!(merged(&e), "a\nb");
}

#[test]
fn a_hidden_intervening_cut_does_not_split_identical_insertions() {
    let mut e = file("a");
    let first = put(&mut e, &ann(), 0, "a\nb");
    let cut = put(&mut e, &cid(), first, "a");
    let second = put(&mut e, &bob(), 0, "a\nb");
    assert_eq!(clashes(&e), [(vec![cut], second, vec![])]);
    hide(&mut e, cut);
    assert_eq!(merged(&e), "a\nb");
    assert_eq!(clashes(&e), []);
    assert_eq!(e.why(&now(&e), "f", 2).unwrap().also, [second]);
}

#[test]
fn matching_a_later_insertion_is_not_an_identical_create() {
    let mut e = Engine::new([]);
    let first = put(&mut e, &ann(), 0, "a");
    let edit = put(&mut e, &ann(), first, "b\na");
    let create = put(&mut e, &bob(), 0, "b");
    hide(&mut e, edit);
    assert_eq!(clashes(&e), [(vec![first], create, vec![])]);
    hide(&mut e, first);
    assert_eq!(merged(&e), "b");
}

#[test]
fn replacing_a_claimant_keeps_a_displaced_base_file_out() {
    let mut e = Engine::new([
        ("f".into(), b"f".to_vec()),
        ("g".into(), b"g".to_vec()),
        ("h".into(), b"h".to_vec()),
    ]);
    e.rename(&ann(), "f", "k", None).unwrap();
    put(&mut e, &ann(), 1, "new");
    e.rename(&ann(), "g", "k", Some(&At::merged(1))).unwrap();
    put(&mut e, &ann(), 0, "old, edited");
    assert_eq!(merged(&e), "new");
    e.rename(&ann(), "h", "f", None).unwrap();
    assert_eq!(merged(&e), "h");
}

#[test]
fn replacing_a_directory_blocker_does_not_revive_a_lost_rename() {
    let mut e = Engine::new([("f".into(), b"f".to_vec()), ("g".into(), b"g".to_vec())]);
    e.rename(&ann(), "g", "d", None).unwrap();
    e.rename(&bob(), "f", "d/x", Some(&At::merged(0))).unwrap();
    e.rename(&cid(), "f", "k", Some(&At::merged(0))).unwrap();
    assert_eq!(get(&e, &now(&e), "k").unwrap(), "f");
    e.rename(&ann(), "k", "d", None).unwrap();
    assert_eq!(get(&e, &now(&e), "d").as_deref(), Some("f"));
    assert!(matches!(e.status(&now(&e), 2).unwrap()[..], [Status::Lost { .. }]));
}

#[test]
fn an_edit_written_on_the_hidden_branch_also_queues_behind_earlier_intervening_work() {
    let mut e = file("base");
    let branch = Target::Branch("hum".into());
    e.hide("h", branch.clone()).unwrap();
    let b = put(&mut e, &bob(), 1, "b");
    let a = e.write(&hum(), "f", b"a", None).unwrap().edits[0];
    e.unhide("h", branch).unwrap();
    assert_eq!(merged(&e), "b");
    assert_eq!(clashes(&e), [(vec![b], a, vec![])]);
}

#[test]
fn rejoining_a_path_clash_preserves_edits_to_the_old_loser() {
    let mut e = Engine::new([]);
    let a = put(&mut e, &ann(), 0, "x");
    let b = put(&mut e, &bob(), 0, "y");
    hide(&mut e, a);
    put(&mut e, &cid(), 3, "new y");
    unhide(&mut e, a);
    assert_eq!(merged(&e), "new y");
    assert_eq!(clashes(&e), [(vec![b], a, vec![])]);
}

#[test]
fn a_restore_against_a_withdrawn_cut_follows_it_back_in() {
    let mut e = file("a\nb");
    e.delete(&hum(), "f", None).unwrap();
    let cut = put(&mut e, &bob(), 0, "x");
    e.yield_clash("bob", cut).unwrap();
    e.write(&hum(), "f", b"a\nx\ny", Some(&At::branch("bob", cut))).unwrap();
    assert_eq!(merged(&e), "a\nx\ny");
    put(&mut e, &ann(), 4, "A\nx\ny");
    assert_eq!(merged(&e), "A\nx\ny");
}

#[test]
fn work_at_another_path_does_not_promote_a_later_stale_rename() {
    let mut e = file("original");
    let a = e.write(&ann(), "g", b"created", None).unwrap().edits[0];
    hide(&mut e, a);
    put(&mut e, &bob(), 2, "edited elsewhere");
    unhide(&mut e, a);
    e.write(&ann(), "g", b"still here", None).unwrap();
    let moved = e.rename(&bob(), "f", "g", Some(&At::merged(2))).unwrap().edits[0];
    assert_eq!(get(&e, &now(&e), "g").unwrap(), "still here");
    assert_eq!(clashes(&e), [(vec![a], moved, vec![])]);
}

#[test]
fn two_authors_restore_a_line_and_insert_the_same_neighbours() {
    for text in ["a\nb\nnew\nc", "a\nnew\nb\nc"] {
        let mut e = file("a\nb\nc");
        let cut = put(&mut e, &ann(), 0, "a\nc");
        let first = put(&mut e, &bob(), cut, text);
        let second = put(&mut e, &cid(), cut, text);
        assert_eq!(merged(&e), text);
        hide(&mut e, cut);
        assert_eq!(merged(&e), text);
        hide(&mut e, first);
        assert_eq!(merged(&e), text);
        hide(&mut e, second);
        assert_eq!(merged(&e), "a\nb\nc");
    }
}

#[test]
fn hiding_a_blocker_allows_the_first_overwrite_to_take_the_slot() {
    let mut e = Engine::new([("f".into(), b"f".to_vec()), ("g".into(), b"g".to_vec())]);
    let first = e.write(&bob(), "g", b"first", None).unwrap().edits[0];
    e.rename(&ann(), "f", "g", Some(&At::merged(0))).unwrap();
    e.write(&cid(), "g", b"kept", Some(&At::merged(0))).unwrap();
    e.delete(&ann(), "f", None).unwrap();
    hide(&mut e, first);
    assert_eq!(get(&e, &now(&e), "g").unwrap(), "f");
    e.rename(&ann(), "f", "g", Some(&At::merged(0))).unwrap();
    assert_eq!(get(&e, &now(&e), "g").unwrap(), "f");
    assert!(clashes(&e).iter().any(|c| c.1 == 4));
}

#[test]
fn the_last_path_for_a_deleted_file_uses_its_remaining_authors() {
    let mut e = file("original");
    e.rename(&ann(), "f", "k", None).unwrap();
    e.rename(&bob(), "f", "d", Some(&At::merged(0))).unwrap();
    e.delete(&hum(), "f", Some(&At::merged(0))).unwrap();
    e.rename(&cid(), "f", "k", Some(&At::merged(0))).unwrap();
    hide(&mut e, 1);
    let open = e.clashes(&now(&e));
    assert_eq!(open.len(), 2);
    assert!(open.iter().all(|c| c.path == "k"));
}

#[test]
fn writing_a_branch_copy_does_not_change_its_path() {
    let mut e = file("base");
    let b = put(&mut e, &bob(), 0, "b");
    let c = put(&mut e, &cid(), 0, "c");
    e.rename(&bob(), "f", "d", None).unwrap();
    e.write(&ann(), "d/x", b"mine", Some(&At::merged(0))).unwrap();
    e.write(&bob(), "d", b"second", Some(&At::set([b, 3], 4))).unwrap();
    e.write(&ann(), "d", b"first", Some(&At::set([c, 3, 5], 5))).unwrap();
    put(&mut e, &ann(), b, "other");
    e.hide("h", Target::Branch("ann".into())).unwrap();
    e.delete(&ann(), "d", Some(&At::merged(6))).unwrap();
    let at = e.home("ann");
    assert_eq!(get(&e, &at, "f").as_deref(), Some("first"));
    let written = e.write(&ann(), "f", b"new", Some(&at)).unwrap();
    assert_eq!(get(&e, &written.next, "f").as_deref(), Some("new"));
}

#[test]
fn an_earlier_loser_does_not_inherit_a_later_coauthors_read() {
    let mut e = file("a");
    let note = put(&mut e, &hum(), 0, "a\nnote");
    let early = put(&mut e, &ann(), 0, "b");
    let other = put(&mut e, &cid(), 2, "c\nnote");
    put(&mut e, &cid(), 3, "d\nnote");
    let late = put(&mut e, &bob(), note, "b\nnote");
    assert_eq!(merged(&e), "d\nnote", "{:?} {:?}", e.log(), clashes(&e));
    assert!(clashes(&e).contains(&(vec![other], late, vec![])));
    hide(&mut e, other);
    assert_eq!(merged(&e), "b\nnote");
    assert_eq!(clashes(&e), [(vec![note], early, vec![])]);
}

#[test]
fn a_stale_coauthor_cannot_displace_unseen_work_after_a_settlement_changes() {
    let mut e = file("a\nz");
    let note = put(&mut e, &hum(), 0, "a\nnote\nz");
    put(&mut e, &ann(), 0, "b\nz");
    put(&mut e, &ann(), 2, "a");
    put(&mut e, &hum(), note, "a\nchanged\nz");
    put(&mut e, &ann(), 4, "c");
    put(&mut e, &ann(), 5, "d");
    put(&mut e, &bob(), note, "b\nnote\nz");
    assert_eq!(merged(&e), "d", "{:?}", clashes(&e));
}

#[test]
fn editing_the_overwritten_file_does_not_reclaim_the_path() {
    let mut e = Engine::new([("f".into(), b"".to_vec()), ("g".into(), b"a\na".to_vec())]);
    e.write(&ann(), "g", b"x\na\na", None).unwrap();
    put(&mut e, &ann(), 1, "b");
    e.write(&ann(), "g", b"", None).unwrap();
    e.write(&ann(), "g", b"a", Some(&At::merged(0))).unwrap();
    e.write(&ann(), "g", b"a", None).unwrap();
    e.rename(&ann(), "f", "g", None).unwrap();
    let w = e.write(&hum(), "g", b"x\na\na", Some(&At::merged(0))).unwrap();
    assert_eq!(get(&e, &now(&e), "g").unwrap(), "b");
    assert!(!w.clashes.is_empty());
    e.write(&ann(), "g", b"y\na", None).unwrap();
    assert_eq!(get(&e, &now(&e), "g").unwrap(), "y\na");
}

#[test]
fn a_fresh_edit_uses_the_coauthor_who_actually_supplied_the_line() {
    let mut e = file("a\nz");
    put(&mut e, &ann(), 0, "a\nx\nz");
    let cut = put(&mut e, &hum(), 0, "z");
    let restored = put(&mut e, &cid(), cut, "a\nz");
    let at = At::set([cut, restored], restored);
    e.write(&bob(), "f", b"a\nx\nz", Some(&at)).unwrap();
    assert_eq!(merged(&e), "a\nx\nz");
    put(&mut e, &hum(), 4, "a\nz");
    assert_eq!(merged(&e), "a\nz", "{:?}", clashes(&e));
}

#[test]
fn a_stale_content_edit_reopening_a_settled_move_queues_behind_a_revived_holder() {
    let mut e = Engine::new([("f".into(), b"f".to_vec()), ("g".into(), b"g".to_vec())]);
    e.write(&ann(), "g", b"first", None).unwrap();
    let moved = e.rename(&bob(), "f", "g", Some(&At::merged(0))).unwrap().edits[0];
    e.delete(&cid(), "f", None).unwrap();
    e.delete(&cid(), "g", None).unwrap();
    e.write(&ann(), "g", b"new g", Some(&At::merged(3))).unwrap();
    assert_eq!(get(&e, &now(&e), "g").unwrap(), "new g");
    put(&mut e, &bob(), 0, "new f");
    assert_eq!(get(&e, &now(&e), "g").unwrap(), "new g", "{:?}", clashes(&e));
    assert_eq!(merged(&e), "new f");
    assert!(clashes(&e).contains(&(vec![0], moved, vec![])), "{:?}", clashes(&e));
}

#[test]
fn a_stale_write_after_rejoining_cannot_steal_an_intervening_file() {
    let mut e = file("original");
    put(&mut e, &ann(), 0, "x");
    put(&mut e, &ann(), 1, "y");
    let branch = Target::Branch("ann".into());
    e.hide("h", branch.clone()).unwrap();
    e.delete(&bob(), "f", None).unwrap();
    e.rename(&ann(), "f", "k", None).unwrap();
    e.unhide("h", branch).unwrap();
    let holder = e.write(&cid(), "k", b"new", Some(&At::merged(0))).unwrap().edits[0];
    e.write(&cid(), "k", b"edited", None).unwrap();
    put(&mut e, &ann(), 0, "x");
    assert_eq!(get(&e, &now(&e), "k").as_deref(), Some("edited"), "{:?}", clashes(&e));
    assert_eq!(e.files(&now(&e))["k"], e.edit(holder).unwrap().file);
}

#[test]
fn a_content_edit_at_a_fallback_path_does_not_revive_a_deletion_at_another_path() {
    let mut e = file("original");
    e.rename(&ann(), "f", "k", None).unwrap();
    e.rename(&ann(), "k", "f", None).unwrap();
    e.delete(&ann(), "f", None).unwrap();
    put(&mut e, &bob(), 3, "new");
    e.rename(&ann(), "k", "f", Some(&At::merged(1))).unwrap();
    e.write(&cid(), "k", b"contender", Some(&At::merged(2))).unwrap();
    assert_eq!(get(&e, &now(&e), "k").as_deref(), Some("original"));
    e.write(&cid(), "k", b"edited", None).unwrap();
    assert_eq!(get(&e, &now(&e), "k").as_deref(), Some("edited"), "{:?}", clashes(&e));
}

#[test]
fn reviving_a_file_does_not_demote_a_returned_edit_below_future_writes() {
    let mut e = file("a");
    let a = put(&mut e, &ann(), 0, "b");
    hide(&mut e, a);
    e.delete(&bob(), "f", None).unwrap();
    unhide(&mut e, a);
    e.write(&ann(), "f", b"note\nb", Some(&At::branch("ann", 4))).unwrap();
    assert_eq!(merged(&e), "note\nb");
    let stale = put(&mut e, &cid(), 0, "c");
    assert_eq!(merged(&e), "note\nb");
    assert!(clashes(&e).contains(&(vec![a], stale, vec![])));
}

#[test]
fn a_human_writing_to_the_fallback_path_does_not_move_it_back() {
    let mut e = Engine::new([("f".into(), b"f".to_vec()), ("g".into(), b"g".to_vec())]);
    e.rename(&ann(), "g", "d", None).unwrap();
    e.rename(&ann(), "f", "d", None).unwrap();
    e.write(&bob(), "d", b"edited", Some(&At::merged(1))).unwrap();
    assert_eq!(get(&e, &now(&e), "g").as_deref(), Some("edited"));
    e.write(&hum(), "g", b"done", None).unwrap();
    assert_eq!(get(&e, &now(&e), "g").as_deref(), Some("done"));
    assert_eq!(get(&e, &now(&e), "d").as_deref(), Some("f"));
}

#[test]
fn writing_after_hiding_a_revival_keeps_the_restored_path() {
    let mut e = Engine::new([("f".into(), b"a\nb".to_vec()), ("g".into(), b"g".to_vec())]);
    e.rename(&ann(), "f", "d", None).unwrap();
    e.rename(&ann(), "g", "d", None).unwrap();
    let revival = e.write(&bob(), "d", b"A\nb", Some(&At::merged(1))).unwrap().edits[0];
    assert_eq!(merged(&e), "A\nb");
    put(&mut e, &ann(), 4, "A\nB");
    hide(&mut e, revival);
    assert_eq!(get(&e, &now(&e), "d").as_deref(), Some("g"));
    assert_eq!(merged(&e), "a\nB");
    e.write(&ann(), "d", b"edited", None).unwrap();
    assert_eq!(get(&e, &now(&e), "d").as_deref(), Some("edited"));
}

#[test]
fn continuing_a_withdrawn_loser_does_not_restore_its_intervening_priority() {
    let mut e = file("a");
    let a = put(&mut e, &ann(), 0, "x");
    put(&mut e, &bob(), 0, "y");
    hide(&mut e, a);
    let loss = e.write(&cid(), "f", b"z", Some(&At::merged(0))).unwrap();
    unhide(&mut e, a);
    e.yield_clash("cid", loss.edits[0]).unwrap();
    assert_eq!(merged(&e), "x");
    let child = e.write(&cid(), "f", b"again", Some(&loss.next)).unwrap().edits[0];
    assert_eq!(merged(&e), "x");
    assert!(clashes(&e).contains(&(vec![a], child, vec![])));
}

#[test]
fn an_already_lost_edit_does_not_defeat_an_intervening_delete() {
    let mut e = file("base");
    let a = put(&mut e, &ann(), 0, "a");
    put(&mut e, &bob(), 0, "b");
    let branch = Target::Branch("cid".into());
    e.hide("h", branch.clone()).unwrap();
    let delete = e.delete(&ann(), "f", None).unwrap().edits[0];
    let returning = put(&mut e, &cid(), a, "new\na");
    e.unhide("h", branch).unwrap();
    assert_eq!(get(&e, &now(&e), "f"), None);
    assert!(clashes(&e).contains(&(vec![delete], returning, vec![])));
}

#[test]
fn settling_a_delete_after_unhide_does_not_change_the_current_path() {
    let mut e = Engine::new([("f".into(), b"f".to_vec()), ("g".into(), b"a\nb".to_vec())]);
    let first = e.write(&ann(), "g", b"a\nx", None).unwrap().edits[0];
    e.write(&bob(), "g", b"y", Some(&At::merged(0))).unwrap();
    hide(&mut e, first);
    e.rename(&cid(), "f", "g", Some(&At::merged(0))).unwrap();
    unhide(&mut e, first);
    assert_eq!(get(&e, &now(&e), "g").as_deref(), Some("a\nx"));
    e.write(&ann(), "g", b"A\nx", None).unwrap();
    assert_eq!(get(&e, &now(&e), "g").as_deref(), Some("A\nx"));
}

#[test]
fn an_older_base_file_cannot_be_vacated_by_a_delete_that_never_won() {
    let mut e = Engine::new([("f".into(), b"f".to_vec()), ("g".into(), b"g".to_vec())]);
    put(&mut e, &ann(), 0, "held");
    let moved = e.rename(&bob(), "f", "k", None).unwrap().edits[0];
    let delete = e.delete(&cid(), "f", Some(&At::merged(0))).unwrap().edits[0];
    let create = put(&mut e, &ann(), 3, "other");
    let a = Target::Branch("ann".into());
    e.hide("h", a.clone()).unwrap();
    e.rename(&ann(), "g", "f", Some(&At::set([delete], 5))).unwrap();
    hide(&mut e, moved);
    e.unhide("h", a).unwrap();
    assert_eq!(merged(&e), "held");
    put(&mut e, &ann(), 8, "still held");
    e.rename(&ann(), "f", "z", Some(&At::set([create, moved], 5))).unwrap();
    assert_eq!(merged(&e), "still held");
}

#[test]
fn reopening_a_settled_move_cannot_steal_a_new_file_through_an_older_move() {
    let mut e = Engine::new([("f".into(), b"f".to_vec()), ("g".into(), b"g".to_vec())]);
    e.rename(&cid(), "g", "d/x", None).unwrap();
    e.rename(&ann(), "f", "d/x", Some(&At::merged(0))).unwrap();
    e.rename(&ann(), "d/x", "f", None).unwrap();
    e.write(&ann(), "d/x", b"new", Some(&At::merged(0))).unwrap();
    e.write(&ann(), "d/x", b"edited", None).unwrap();
    assert_eq!(get(&e, &now(&e), "d/x").as_deref(), Some("edited"));
    e.rename(&bob(), "f", "d", Some(&At::merged(0))).unwrap();
    assert_eq!(get(&e, &now(&e), "d/x").as_deref(), Some("edited"));
}

#[test]
fn settling_a_lost_delete_keeps_the_rename_that_defeated_it() {
    let mut e = Engine::new([("f".into(), b"f".to_vec()), ("g".into(), b"g".to_vec())]);
    e.write(&ann(), "g", b"edited", None).unwrap();
    e.rename(&ann(), "f", "g", Some(&At::merged(0))).unwrap();
    e.rename(&ann(), "g", "f", None).unwrap();
    e.rename(&bob(), "f", "k", Some(&At::merged(0))).unwrap();
    assert_eq!(get(&e, &now(&e), "k").as_deref(), Some("f"));
    e.write(&ann(), "k", b"new", None).unwrap();
    assert_eq!(get(&e, &now(&e), "k").as_deref(), Some("new"));
}

#[test]
fn reopening_a_settled_replacement_cannot_steal_a_new_file() {
    let mut e = file("a\nb\nc");
    let human = put(&mut e, &hum(), 0, "a\nB\nc");
    put(&mut e, &ann(), 0, "all");
    put(&mut e, &ann(), 2, "a\nB\nC");
    e.delete(&ann(), "f", None).unwrap();
    put(&mut e, &ann(), 4, "new");
    hide(&mut e, human);
    assert_eq!(merged(&e), "new");
    put(&mut e, &bob(), 0, "A\nb\nc");
    assert_eq!(merged(&e), "new");
}

#[test]
fn a_settled_delete_cannot_promote_a_later_unseen_edit() {
    let mut e = file("a\nb");
    let branch = Target::Branch("hum".into());
    e.hide("h", branch.clone()).unwrap();
    e.delete(&ann(), "f", None).unwrap();
    e.write(&hum(), "f", b"A\nb", None).unwrap();
    let independent = put(&mut e, &bob(), 0, "a\nB");
    e.unhide("h", branch).unwrap();
    put(&mut e, &cid(), 5, "again\nB");
    hide(&mut e, independent);
    assert_eq!(merged(&e), "again\nb");
    put(&mut e, &ann(), 0, "a\nnote\nb");
    assert_eq!(merged(&e), "again\nb");
}

#[test]
fn settling_an_intervening_contest_does_not_reorder_the_old_one() {
    let mut e = file("a\nb");
    put(&mut e, &ann(), 0, "a");
    let other = put(&mut e, &hum(), 0, "a\nb\nnote");
    hide(&mut e, other);
    e.write(&bob(), "f", b"binary\0", Some(&At::merged(0))).unwrap();
    unhide(&mut e, other);
    let old = merged(&e);
    let new = old.replacen("a", "A", 1);
    put(&mut e, &ann(), 5, &new);
    assert_eq!(merged(&e), new);
}

#[test]
fn confirming_a_delete_lost_to_returning_work_preserves_the_content() {
    let mut e = file("original");
    let a = Target::Branch("ann".into());
    e.hide("h", a.clone()).unwrap();
    e.rename(&ann(), "f", "k", None).unwrap();
    e.delete(&cid(), "f", None).unwrap();
    put(&mut e, &ann(), 0, "returning");
    e.unhide("h", a).unwrap();
    assert_eq!(get(&e, &now(&e), "k"), None);
    put(&mut e, &bob(), 0, "revived");
    assert_eq!(get(&e, &now(&e), "k").as_deref(), Some("revived"));
    e.rename(&cid(), "k", "g", None).unwrap();
    assert_eq!(get(&e, &now(&e), "g").as_deref(), Some("revived"));
}

#[test]
fn writing_at_a_fallback_path_after_a_repeated_rename_keeps_that_path() {
    let mut e = Engine::new([("f".into(), b"f".to_vec()), ("g".into(), b"g".to_vec())]);
    e.write(&ann(), "g", b"edited", None).unwrap();
    let moved = e.rename(&ann(), "f", "k", None).unwrap().edits[0];
    e.rename(&ann(), "k", "g", Some(&At::set([moved], 2))).unwrap();
    e.rename(&ann(), "g", "k", None).unwrap();
    e.rename(&bob(), "f", "k", Some(&At::merged(0))).unwrap();
    assert_eq!(get(&e, &now(&e), "f").as_deref(), Some("f"), "{:?}", e.files(&now(&e)));
    e.write(&ann(), "f", b"done", None).unwrap();
    assert_eq!(get(&e, &now(&e), "f").as_deref(), Some("done"), "{:?}", e.files(&now(&e)));
}

#[test]
fn a_released_move_cannot_steal_a_new_file_when_the_deleted_path_loses() {
    let mut e = Engine::new([("f".into(), b"f".to_vec()), ("g".into(), b"g".to_vec())]);
    let first = e.rename(&ann(), "f", "k", None).unwrap().edits[0];
    let lost = e.rename(&bob(), "g", "k", Some(&At::merged(0))).unwrap().edits[0];
    e.rename(&bob(), "g", "h", None).unwrap();
    e.delete(&bob(), "h", None).unwrap();
    hide(&mut e, first);
    let new = e.write(&ann(), "k", b"new", None).unwrap().edits[0];
    assert_eq!(get(&e, &now(&e), "k").as_deref(), Some("new"));
    let stale = e.write(&cid(), "g", b"stale", Some(&At::merged(0))).unwrap().edits[0];
    assert_eq!(get(&e, &now(&e), "k").as_deref(), Some("new"));
    assert_eq!(e.status(&now(&e), lost).unwrap(), [Status::Applied]);
    assert!(clashes(&e).contains(&(vec![new], stale, vec![])), "{:?}", clashes(&e));
}

#[test]
fn a_stale_write_does_not_redate_a_file_already_confirmed_present() {
    let mut e = Engine::new([("f".into(), b"a\nb".to_vec()), ("g".into(), b"g".to_vec())]);
    put(&mut e, &ann(), 0, "x\nb");
    let delete = e.rename(&ann(), "g", "f", Some(&At::merged(0))).unwrap().edits[1];
    let note = put(&mut e, &bob(), 3, "note\nx\nb");
    let copy = At::set([delete, note], note);
    e.write(&hum(), "f", b"note\nh\nb", Some(&copy)).unwrap();
    assert_eq!(merged(&e), "note\nh\nb");
    put(&mut e, &cid(), 0, "a\nB");
    assert_eq!(merged(&e), "note\nh\nB");
}

#[test]
fn invalid_paths_are_refused_before_any_edit_is_appended() {
    let mut e = file("original");
    for p in [
        "",
        ".",
        "..",
        "lib/./a",
        "lib/../a",
        ".git",
        "a/.git/x",
        "/tmp/file",
        "a//b",
        "a/",
        "a\0b",
    ] {
        assert!(!valid_path(p));
        assert!(Engine::try_new([(p.to_owned(), vec![])]).is_err());
        assert!(e.write(&ann(), p, b"bad", None).is_err());
        assert!(e.delete(&ann(), p, None).is_err());
        assert!(e.rename(&ann(), "f", p, None).is_err());
        assert!(e.rename(&ann(), p, "f", None).is_err());
    }
    assert_eq!(e.head(), 0);
    assert!(valid_path(".github/workflows/test.yml"));
    let mut log = e.versioned_log();
    assert_eq!(log.rules_version, RULES_VERSION);
    log.rules_version += 1;
    assert!(Engine::replay_versioned([], log).is_err());
}

#[test]
fn moving_a_blocked_file_to_a_free_slot_also_restores_its_content() {
    let mut e = Engine::new([("f".into(), b"f".to_vec()), ("g".into(), b"a\nb".to_vec())]);
    e.write(&ann(), "g", b"A\nb", None).unwrap();
    e.rename(&ann(), "f", "g", None).unwrap();
    e.write(&bob(), "g", b"a\nB", Some(&At::merged(0))).unwrap();
    e.rename(&cid(), "g", "k", Some(&At::merged(0))).unwrap();
    assert_eq!(get(&e, &now(&e), "k").as_deref(), Some("A\nB"));
    e.write(&cid(), "k", b"edited", None).unwrap();
    assert_eq!(get(&e, &now(&e), "k").as_deref(), Some("edited"));
}

#[test]
fn hiding_a_block_deletion_reports_a_partial_put_back_without_splicing() {
    let mut e = file("a\nb\nc\nd");
    let cut = put(&mut e, &ann(), 0, "a\nd");
    let part = put(&mut e, &bob(), cut, "a\nb\nx\nd");
    assert!(e.edit(part).unwrap().ops[0].restores.is_empty());
    assert!(clashes(&e).is_empty());
    hide(&mut e, cut);
    assert_eq!(merged(&e), "a\nb\nx\nb\nc\nd");
    assert_eq!(clashes(&e), [(vec![0], part, vec![])]);
    unhide(&mut e, cut);
    assert!(clashes(&e).is_empty());
}

#[test]
fn even_a_deleted_single_brace_is_not_identity_evidence() {
    let mut e = file("a\n  }\nz");
    let cut = put(&mut e, &ann(), 0, "a\nz");
    let brace = put(&mut e, &bob(), cut, "a\n  }\nz");
    assert!(e.edit(brace).unwrap().ops[0].restores.is_empty());
    hide(&mut e, cut);
    assert_eq!(clashes(&e), [(vec![0], brace, vec![])]);
}

#[test]
fn a_returning_cut_sees_the_same_move_through_its_first_author() {
    let mut e = file("original");
    e.rename(&cid(), "f", "k", None).unwrap();
    let next = e.rename(&ann(), "k", "h", None).unwrap().edits[0];
    hide(&mut e, next);
    e.rename(&bob(), "f", "k", Some(&At::merged(0))).unwrap();
    unhide(&mut e, next);
    assert_eq!(get(&e, &now(&e), "h").as_deref(), Some("original"));
    assert!(clashes(&e).is_empty());
}

#[test]
fn incremental_audit_checks_real_bytes_and_both_rename_paths() {
    let mut e = file("a\nb");
    let cut = e.write(&ann(), "f", b"a", None).unwrap();
    let mut disk = BTreeMap::from([("f".to_string(), b"a".to_vec())]);
    assert!(e.audit_write(&cut, &disk).is_empty());
    let restored = e.write(&bob(), "f", b"a\nb", None).unwrap();
    assert_eq!(
        e.audit_write(&restored, &disk),
        [AuditIssue::Copy {
            path: "f".into(),
            expected: Some(b"a".to_vec()),
            actual: Some(b"a\nb".to_vec())
        }]
    );
    disk.insert("f".into(), b"a\nb".to_vec());
    assert!(e.audit_write(&restored, &disk).is_empty());
    let moved = e.rename(&cid(), "f", "g", None).unwrap();
    assert_eq!(e.audit_write(&moved, &disk).len(), 2);
    let bytes = disk.remove("f").unwrap();
    disk.insert("g".into(), bytes);
    assert!(e.audit_write(&moved, &disk).is_empty());
    let deleted = e.delete(&cid(), "g", None).unwrap();
    assert!(e.audit_write(&deleted, &BTreeMap::new()).is_empty());
}

#[test]
fn a_new_claim_cannot_change_a_past_return_order() {
    let mut e = Engine::new([("f".into(), vec![]), ("g".into(), b"x\nx\n".to_vec())]);
    e.write(&ann(), "g", b"x\n", None).unwrap();
    e.rename(&bob(), "g", "f", None).unwrap();
    e.write(&ann(), "g", b"", Some(&At::merged(0))).unwrap();
    e.delete(&ann(), "f", None).unwrap();
    put(&mut e, &ann(), 0, "x");
    let a = Target::Branch("ann".into());
    e.hide("h", a.clone()).unwrap();
    e.delete(&ann(), "f", Some(&At::merged(0))).unwrap();
    e.write(&ann(), "g", b"x\n", Some(&At::merged(0))).unwrap();
    e.write(&bob(), "d/x", b"", None).unwrap();
    e.unhide("h", a).unwrap();
    let at = now(&e);
    let prior = (e.files(&at), e.clashes(&at));
    e.rename(&ann(), "d/x", "g", Some(&at)).unwrap();
    assert_eq!((e.files(&at), e.clashes(&at)), prior);
}

#[test]
fn an_intervening_restore_can_supply_an_anchor_to_returning_work() {
    let mut e = file("3\n2\n");
    let cut = put(&mut e, &cid(), 0, "3\n2");
    let mine = e.write(&ann(), "f", b"", Some(&At::merged(cut))).unwrap();
    let later = e.write(&ann(), "f", b"\n3", Some(&mine.next)).unwrap();
    let branch = Target::Branch("ann".into());
    e.hide("h", branch.clone()).unwrap();
    e.write(&cid(), "f", b"3\n2\n6\n", None).unwrap();
    e.unhide("h", branch).unwrap();
    assert_eq!(merged(&e), "3\n2\n6\n\n3");
    assert_eq!(e.status(&now(&e), later.edits[0]).unwrap(), [Status::Applied]);
}

#[test]
fn deleting_after_yield_does_not_settle_the_loss_against_a_hidden_winner() {
    let mut e = file("a");
    let del = e.delete(&ann(), "f", None).unwrap().edits[0];
    let change = put(&mut e, &bob(), 0, "b");
    e.yield_clash("ann", del).unwrap();
    e.delete(&ann(), "f", None).unwrap();
    hide(&mut e, change);
    assert_eq!(e.status(&now(&e), del).unwrap(), [Status::Applied]);
}

#[test]
fn damaged_identity_and_read_evidence_is_refused() {
    let base = [("f".to_owned(), b"a\nb".to_vec())];
    let mut e = Engine::new(base.clone());
    put(&mut e, &ann(), 0, "a");
    put(&mut e, &ann(), 1, "a\nb");
    let bad = |mutate: fn(&mut Op)| {
        let mut log = e.versioned_log();
        let Event::Edit(edit) = &mut log.events[1] else { panic!() };
        mutate(&mut edit.ops[0]);
        assert_eq!(Engine::replay_versioned(base.clone(), log).err(), Some(Error::BadEvent(2)));
    };
    bad(|op| op.restores[0].cuts[0] = 4_000_000_000);
    bad(|op| op.restores.push(op.restores[0].clone()));
    bad(|op| op.same = Some(LineRef { edit: 1, index: 77 }));
    bad(|op| op.context.as_mut().unwrap().saw.push((2, 0)));
    bad(|op| op.context.as_mut().unwrap().covered.push(LineRef { edit: 0, index: 0 }));
    bad(|op| op.context.as_mut().unwrap().paired = Some(1));
}

#[test]
fn yields_are_conditional_per_losing_op() {
    let mut e = file("a\n-\nb");
    let x = put(&mut e, &ann(), 0, "x\n-\nb");
    let y = put(&mut e, &cid(), 0, "a\n-\ny");
    let both = put(&mut e, &bob(), 0, "A\n-\nB");
    e.yield_clash("bob", both).unwrap();
    hide(&mut e, x);
    assert_eq!(merged(&e), "A\n-\ny");
    assert_eq!(e.status(&now(&e), both).unwrap(), [Status::Applied, Status::Withdrawn]);
    hide(&mut e, y);
    assert_eq!(merged(&e), "A\n-\nB");
}

#[test]
fn a_path_loss_still_names_the_disputed_slot_after_the_holder_leaves() {
    let mut e = file("old");
    e.write(&ann(), "g", b"first", None).unwrap();
    let m = e.rename(&bob(), "f", "g", Some(&At::merged(0))).unwrap().edits[0];
    e.rename(&ann(), "g", "k", None).unwrap();
    assert_eq!(clashes(&e), [(vec![1], m, vec![])]);
    assert_eq!(e.clashes(&now(&e))[0].path, "g");
    assert_eq!(e.render(&now(&e), "g"), None);
}

#[test]
fn the_audit_allows_stale_and_hidden_writes_to_differ_from_merged() {
    let mut e = file("a");
    put(&mut e, &ann(), 0, "winner");
    let disk = BTreeMap::from([("f".into(), b"private".to_vec())]);
    let stale = e.write(&bob(), "f", b"private", Some(&At::merged(0))).unwrap();
    assert_eq!(merged(&e), "winner");
    assert!(e.audit_write(&stale, &disk).is_empty());

    e.hide("h", Target::Branch("cid".into())).unwrap();
    let hidden = e.write(&cid(), "f", b"private", Some(&now(&e))).unwrap();
    assert_eq!(merged(&e), "winner");
    assert!(e.audit_write(&hidden, &disk).is_empty());
}

#[test]
fn the_audit_catches_a_wrong_fresh_merge_even_when_the_copy_matches() {
    let mut e = file("a");
    put(&mut e, &ann(), 0, "a\nnote");
    let written = e.write(&bob(), "f", b"b\nnote", None).unwrap();
    let disk = BTreeMap::from([("f".into(), b"b\nnote".to_vec())]);
    assert!(e.audit_write(&written, &disk).is_empty());

    // Simulate missing read evidence. Bob's local change still applies to
    // his copy, but an incorrect clash now leaves Ann's original 'a'.
    let mut log = e.log().to_vec();
    let Event::Edit(edit) = &mut log[1] else { panic!() };
    edit.ops[0].context.as_mut().unwrap().saw.clear();
    let broken = Engine::replay([("f".into(), b"a".to_vec())], log).unwrap();
    assert_eq!(broken.render(&written.next, "f").unwrap(), b"b\nnote");
    assert_eq!(
        broken.audit_write(&written, &disk),
        [AuditIssue::Merged {
            path: "f".into(),
            expected: Some(b"b\nnote".to_vec()),
            actual: Some(b"a\nnote".to_vec())
        }]
    );
}

#[test]
fn an_old_interior_cut_cannot_swallow_a_new_identical_replacement() {
    for branch in [false, true] {
        let mut e = file("a\nb\nc");
        let first = put(&mut e, &ann(), 0, "a\nB\nc");
        put(&mut e, &ann(), 1, "a\nc");
        put(&mut e, &bob(), 2, "D");
        // Bob's broader cut covers the old B without depending on it.
        let read = if branch {
            At::branch("bob", e.head())
        } else {
            hide(&mut e, first);
            now(&e)
        };
        assert_eq!(e.render(&read, "f").unwrap(), b"b\nD");
        let written = e.write(&bob(), "f", b"B\nD", Some(&read)).unwrap();
        let disk = BTreeMap::from([("f".into(), b"B\nD".to_vec())]);
        assert_eq!(e.render(&written.next, "f").unwrap(), b"B\nD");
        assert!(e.audit_write(&written, &disk).is_empty());
        if !branch {
            assert_eq!(merged(&e), "B\nD");
            assert!(written.clashes.is_empty());
            // Replaying the old identity choice reproduces the silent
            // failure. Both independent checks must flag it.
            let mut log = e.log().to_vec();
            let Event::Edit(edit) = log.last_mut().unwrap() else { panic!() };
            edit.ops[0].same = Some(LineRef { edit: first, index: 0 });
            edit.ops[0].context.as_mut().unwrap().saw.push((3, 0));
            let broken = Engine::replay([("f".into(), b"a\nb\nc".to_vec())], log).unwrap();
            assert!(matches!(
                broken.audit_write(&written, &disk).as_slice(),
                [AuditIssue::Copy { .. }, AuditIssue::Missing { edit: 5, .. }]
            ));
        }
    }
}

#[test]
fn a_blocked_coauthor_cannot_take_priority_from_the_holder_of_a_shared_move() {
    let mut e = Engine::new([("f".into(), b"f".to_vec()), ("g".into(), b"g".to_vec())]);
    let first = e.rename(&ann(), "g", "f", None).unwrap();
    e.rename(&ann(), "g", "f", Some(&At::merged(0))).unwrap();
    hide(&mut e, first.edits[1]);
    // The first attempt lost to base f. The second one cleared the slot.
    e.rename(&ann(), "f", "g", Some(&At::merged(2))).unwrap();
    assert_eq!(e.render(&now(&e), "g").unwrap(), b"g");
    let written = e.rename(&hum(), "g", "k", None).unwrap();
    assert!(written.clashes.is_empty());
    assert_eq!(e.render(&now(&e), "k").unwrap(), b"g");
    assert!(e.audit_write(&written, &BTreeMap::from([("k".into(), b"g".to_vec())])).is_empty());
}

#[test]
fn confirming_a_lost_file_delete_preserves_the_hunk_that_beat_it() {
    let mut e = file("a\nb\nc\nd");
    put(&mut e, &ann(), 0, "a\nb\nq\nc\nd\nr");
    put(&mut e, &bob(), 0, "c");
    e.delete(&ann(), "f", None).unwrap();
    put(&mut e, &ann(), 0, "a\nx\nb\nc\nd");
    put(&mut e, &hum(), 0, "head\na");
    assert_eq!(merged(&e), "head\na\nx");
    // Only Bob's second cut is applied. His first must not displace x
    // when the edit of x confirms that the file stayed around.
    let written = e.write(&ann(), "f", b"head\na\ny", None).unwrap();
    assert_eq!(merged(&e), "head\na\ny");
    assert!(
        e.audit_write(&written, &BTreeMap::from([("f".into(), b"head\na\ny".to_vec())])).is_empty()
    );
}

#[test]
fn confirming_an_indirect_loss_preserves_the_original_precedence() {
    let mut e = file("a\nb\nc\nd");
    let rewrite = put(&mut e, &ann(), 0, "rewrite");
    let human = put(&mut e, &hum(), 0, "a\nb\nc\nh\nd");
    put(&mut e, &ann(), 2, "A\nb\nc\nh\nd");
    put(&mut e, &bob(), 3, "A\nh\nd");
    put(&mut e, &ann(), 2, "intro\na\nchange\nh\nd");
    hide(&mut e, human);
    assert_eq!(merged(&e), "intro\nA\nd");
    let written = e.write(&ann(), "f", b"intro\nnew\nA\nd", None).unwrap();
    assert_eq!(merged(&e), "intro\nnew\nA\nd");
    assert_eq!(e.status(&now(&e), rewrite).unwrap(), [Status::Settled { by: written.edits[0] }]);
    assert!(
        e.audit_write(&written, &BTreeMap::from([("f".into(), b"intro\nnew\nA\nd".to_vec())]))
            .is_empty()
    );
}

#[test]
fn a_fresh_move_preserves_the_outcome_of_a_human_delete() {
    let mut e = file("a\nb\nc\nd");
    put(&mut e, &ann(), 0, "rewrite");
    let cut = put(&mut e, &ann(), 0, "a\nb\nc");
    e.delete(&hum(), "f", None).unwrap();
    // The append competes with the cut. Only the human note can
    // defeat the file deletion and bring the earlier cut back.
    put(&mut e, &ann(), 0, "a\nb\nC\nd\nappend");
    e.write(&hum(), "f", b"a\nb\nc\nnote", Some(&At::set([cut], e.head()))).unwrap();
    assert_eq!(merged(&e), "a\nb\nc\nnote");
    let moved = e.rename(&ann(), "f", "k", None).unwrap();
    assert_eq!(get(&e, &now(&e), "k").unwrap(), "a\nb\nc\nnote");
    assert_eq!(e.status(&now(&e), cut).unwrap(), [Status::Applied]);
    let disk = BTreeMap::from([("k".into(), b"a\nb\nc\nnote".to_vec())]);
    assert!(e.audit_write(&moved, &disk).is_empty());
}

#[test]
fn a_fresh_write_can_use_the_restore_that_survived_a_retry() {
    let mut e = file("a\nb\nc");
    let cut = put(&mut e, &hum(), 0, "b\nc");
    put(&mut e, &hum(), cut, "b");
    put(&mut e, &ann(), 2, "x\ny\nz\na");
    let rival = put(&mut e, &ann(), cut, "a");
    // The human read the rival restore. That restore loses, so the
    // human's edit loses too. Ann can still use her own restored a.
    e.write(&hum(), "f", b"q", Some(&At::set([cut, rival], e.head()))).unwrap();
    assert_eq!(merged(&e), "x\ny\nz\na");
    let written = e.write(&ann(), "f", b"y\nz\nq", None).unwrap();
    assert_eq!(merged(&e), "y\nz\nq");
    let disk = BTreeMap::from([("f".into(), b"y\nz\nq".to_vec())]);
    assert!(e.audit_write(&written, &disk).is_empty());
}

#[test]
fn editing_a_line_does_not_wake_a_dormant_restore_the_writer_read() {
    let mut e = file("a\nb");
    let cut = put(&mut e, &bob(), 0, "a");
    hide(&mut e, cut);
    let at = At::merged(cut);
    let binary = e.write(&cid(), "f", b"v1\0", Some(&at)).unwrap().edits[0];
    e.write(&hum(), "f", b"a\nb", Some(&at)).unwrap();
    // With the only original cut hidden, the human put-back has no
    // work. Replacing the whole file must not wake it against v1.
    assert_eq!(e.status(&now(&e), binary).unwrap(), [Status::Applied]);
    let written = e.write(&cid(), "f", b"v2\0", None).unwrap();
    let disk = BTreeMap::from([("f".into(), b"v2\0".to_vec())]);
    assert!(e.audit_write(&written, &disk).is_empty());
    assert_eq!(e.render(&now(&e), "f").unwrap(), b"v2\0");
    assert!(written.clashes.is_empty());
}

#[test]
fn an_unseen_cut_still_competes_with_a_dormant_restore() {
    let mut e = file("a\nb");
    let cut = put(&mut e, &bob(), 0, "a");
    let restore = put(&mut e, &hum(), cut, "a\nb");
    hide(&mut e, cut);
    let stale = put(&mut e, &cid(), 0, "a\nB");
    assert_eq!(merged(&e), "a\nb");
    assert_eq!(clashes(&e), [(vec![restore], stale, vec![])]);
}

#[test]
fn restored_base_text_beside_a_stale_binary_is_reported() {
    let mut e = file("a\nb");
    let cut = put(&mut e, &bob(), 0, "a");
    hide(&mut e, cut);
    let at = At::merged(cut);
    let binary = e.write(&cid(), "f", b"v1\0", Some(&at)).unwrap();
    let disk = BTreeMap::from([("f".into(), b"v1\0".to_vec())]);
    assert_eq!(e.render(&binary.next, "f").unwrap(), b"v1\0");
    assert_eq!(e.render(&now(&e), "f").unwrap(), b"v1\0\nb");
    assert_eq!(clashes(&e), [(vec![0], binary.edits[0], vec![])]);
    assert_eq!(binary.clashes, e.clashes(&now(&e)));
    assert_eq!(
        e.audit_write(&binary, &disk),
        [AuditIssue::Merged {
            path: "f".into(),
            expected: Some(b"v1\0".to_vec()),
            actual: Some(b"v1\0\nb".to_vec()),
        }]
    );
    unhide(&mut e, cut);
    assert_eq!(e.render(&now(&e), "f").unwrap(), b"v1\0");
    assert!(clashes(&e).is_empty());
}

#[test]
fn inserting_over_a_returned_binary_base_is_reported() {
    let mut e = file("v1\0");
    let text = put(&mut e, &ann(), 0, "a\nb");
    let prefix = put(&mut e, &bob(), text, "header\na\nb");
    hide(&mut e, text);
    assert_eq!(merged(&e), "header\nv1\0");
    assert_eq!(clashes(&e), [(vec![0], prefix, vec![])]);
    unhide(&mut e, text);
    assert_eq!(merged(&e), "header\na\nb");
    assert!(clashes(&e).is_empty());
}
