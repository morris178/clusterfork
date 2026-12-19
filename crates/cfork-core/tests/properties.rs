//! Section 6 of the spec, checked on random sessions.

mod common;

use cfork_core::*;
use common::*;
use proptest::prelude::*;
use std::collections::{BTreeMap, BTreeSet};

fn merged(e: &Engine) -> At {
    At::merged(e.head())
}

fn lines(e: &Engine, at: &At) -> BTreeMap<LineRef, Why> {
    let files = e.files(at).into_keys();
    files.flat_map(|p| e.blame(at, &p).unwrap()).map(|w| (w.line, w)).collect()
}

fn run(base: Files, actions: &[Action]) -> Session {
    let mut s = Session::new(base);
    actions.iter().for_each(|a| drop(s.run(a)));
    s
}

/// The text a line reference stands for, taken from the log alone.
fn text_of(s: &Session, file: FileId, l: LineRef) -> Vec<u8> {
    match s.engine.edit(l.edit) {
        Some(e) => e.ops.iter().flat_map(|o| &o.insert).nth(l.index as usize).unwrap().to_vec(),
        None => {
            let content = &s.base[file.0 as usize].1;
            content.split(|&b| b == b'\n').nth(l.index as usize - 1).unwrap().to_vec()
        }
    }
}

/// Views worth checking at the end of a session.
fn views(e: &Engine, seed: u64) -> Vec<At> {
    let head = e.head();
    let mid = seed % (head + 1);
    let set = |pos| At::set((1..=head).filter(|i| seed >> (i % 64) & 1 == 1), pos);
    let mut out = vec![At::merged(head), At::merged(mid), set(head), set(mid)];
    out.extend(["a", "b", "c", "h"].map(|b| At::branch(b, head)));
    out.push(At::branch("a", mid));
    out
}

fn dump(e: &Engine, seed: u64) -> impl PartialEq + std::fmt::Debug + use<> {
    let of = |at: &At| {
        let ids = (1..=e.head()).filter(|&i| e.edit(i).is_some());
        let status: Vec<_> = ids.map(|i| e.status(at, i).unwrap()).collect();
        (tree(e, at), e.clashes(at), status)
    };
    views(e, seed).iter().map(of).collect::<Vec<_>>()
}

/// 2000 sessions per property, or as many as `PROPTEST_CASES` says.
fn config() -> ProptestConfig {
    let default = ProptestConfig::default();
    let cases = if std::env::var_os("PROPTEST_CASES").is_some() { default.cases } else { 2000 };
    ProptestConfig { cases, max_shrink_iters: 20000, failure_persistence: None, ..default }
}

proptest! {
    #![proptest_config(config())]

    /// Invariants 3 and 4, checked at every write.
    #[test]
    fn writes_are_kept_and_remove_nothing_unseen((base, actions) in session(30)) {
        let mut s = Session::new(base);
        for action in &actions {
            let before = lines(&s.engine, &merged(&s.engine));
            let files_before = s.engine.files(&merged(&s.engine));
            let Some(w) = s.run(action) else { continue };
            let e = &s.engine;
            let now = merged(e);
            let after = lines(e, &now);
            let Some(&id) = w.result.edits.first() else { continue };
            let file = e.edit(id).unwrap().file;

            // The author's own copy holds exactly what they wrote, including empty slots.
            let next = |at: &At| w.content.is_none() && e.files(at).get(&w.path).is_some_and(|f| *f != file);
            let is_written = |at: &At| next(at) || e.render(at, &w.path) == w.content;
            check!(s, e.render(&w.result.next, &w.path) == w.content, "the copy after {id} got {:?} expected {:?} at {:?}",e.render(&w.result.next,&w.path),w.content,w.result.next);

            // Text an agent makes go missing from merged was part of the copy they had.
            // A human may also push it out, but then an open clash names it. (Or release an
            // older edit that had lost, and whose author had seen the text. Or bring back the
            // winner of a clash that somebody had already settled against this text.)
            for (l, why) in before.iter().filter(|(l, _)| l.edit != 0 && !after.contains_key(l)) {
                // `l.edit` inserted the text first; who shows it now may be an identical edit.
                let authors: Vec<Id> = [l.edit, why.edit].into_iter().chain(why.also.clone()).collect();
                let showed = lines(e, &w.seen).contains_key(l);
                let saw = |at: &At| authors.iter().any(|&id| in_view(e, at, id));
                let human = w.by.role == Role::Human;
                let of = e.edit(l.edit).unwrap().file;
                let file_out = !e.files(&now).values().any(|f| *f == of);
                // The text may be withdrawn and only there because the loser builds on it. Then
                // that clash may have been open before.
                let given_up = authors.iter().filter(|&&a| a != 0)
                    .any(|&a| e.status(&now, a).unwrap().contains(&Status::Withdrawn));
                let open = if given_up { e.clashes(&now) } else { w.result.clashes.clone() };
                let told = open.iter().any(|c| {
                    let mut lost = c.dependents.iter().chain([&c.loser]);
                    lost.any(|&l| authors.contains(&l) || authors.iter().any(|a| e.dependencies(l).unwrap().contains(a)))
                        || file_out && c.file == of
                });
                let released = (1..id).any(|i| e.edit(i).is_some_and(|old| {
                    let status = e.status(&now, i).unwrap();
                    let cuts = |o: &Op| o.delete.contains(l) || old.kind == Kind::Delete && saw(&old.seen);
                    old.ops.iter().zip(status).any(|(o, s)| s == Status::Applied && cuts(o))
                }));
                let resettled = authors.iter().filter(|&&a| a != 0).any(|&a| {
                    e.status(&now, a).unwrap().iter().any(|s| matches!(s, Status::Settled { by } if *by < id))
                });
                // Work that builds on what was yielded brings that back, and with it what it had
                // been yielded to. That may push out a third edit, and an open clash names it.
                let on = e.dependencies(id).unwrap();
                let revived = on.iter().any(|&i| {
                    e.status(&At::merged(id - 1), i).unwrap().contains(&Status::Withdrawn)
                });
                let excused = human && (told || released || resettled) || revived && told;
                check!(s, showed || saw(&w.seen) || excused, "{l:?} removed unseen by {id}");
            }

            // What they deleted or replaced is gone from their copy.
            if let Some(Edit { kind: Kind::Delete, file, .. }) = w.result.edits.last().and_then(|&i| e.edit(i)) {
                check!(s, !e.files(&w.result.next).values().any(|f| f == file), "deleted file is still there");
            }

            // An edit that is in merged is applied, or reported at once as lost.
            if in_view(e, &now, id) {
                for (n, status) in e.status(&now, id).unwrap().iter().enumerate() {
                    let op = (id, n as u32);
                    match status {
                        Status::Applied => {}
                        Status::Lost { .. } => {
                            check!(s, w.result.clashes.iter().any(|c| c.ops.contains(&op)), "{op:?} lost untold");
                        }
                        other => check!(s, false, "new edit {id} is {other:?}"),
                    }
                }
            }

            // Whoever has just read merged gets what they write.
            if (w.fresh || w.blind) && matches!(w.seen.view, View::Merged) {
                check!(s, is_written(&now), "fresh write {id} is not in merged");
                check!(s, w.result.clashes.iter().all(|c| !w.result.edits.contains(&c.loser)), "fresh write {id} lost");
                // Other files stay, unless the write ended a dispute between three files over one
                // path, and with it somebody's earlier decision between the other two holds.
                let touched: Vec<_> = w.result.edits.iter().map(|&i| e.edit(i).unwrap().file).collect();
                let files_now: Vec<FileId> = e.files(&now).into_values().collect();
                for gone in files_before.values().filter(|f| !touched.contains(f) && !files_now.contains(f)) {
                    let mut edits = (1..id).filter(|&i| e.edit(i).is_some_and(|x| x.file == *gone));
                    let decided = edits.any(|i| {
                        e.status(&now, i).unwrap().iter().any(|s| matches!(s, Status::Settled { by } if *by < id))
                    });
                    check!(s, decided, "{id} removed another file");
                }
            }
        }
    }

    /// Invariants 2 and 5 to 6, and: nothing is lost silently.
    #[test]
    fn every_line_and_every_loss_is_accounted_for((base, actions) in session(30), seed: u64) {
        let s = run(base, &actions);
        let e = &s.engine;
        for at in views(e, seed) {
            let files = e.files(&at);
            for (path, file) in &files {
                let blame = e.blame(&at, path).unwrap();
                let texts: Vec<_> = blame.iter().map(|w| text_of(&s, *file, w.line)).collect();
                check!(s, texts.join(&b'\n') == e.render(&at, path).unwrap(), "{path} in {at:?} has lines that are not from the log");
                for w in blame {
                    check!(s, w.edit == 0 && w.line.edit == 0 || in_view(e, &at, w.edit), "{w:?} in {at:?}");
                }
            }
            let clashes = e.clashes(&at);
            let mut undone = BTreeSet::new();
            for id in (1..=at.pos).filter(|&i| e.edit(i).is_some()) {
                let edit = e.edit(id).unwrap();
                for (op, status) in edit.ops.iter().zip(e.status(&at, id).unwrap()) {
                    if status == Status::Applied {
                        for r in &op.restores {
                            for &cut in &r.cuts {
                                let witnessed = e.edit(cut).unwrap().ops.iter().zip(e.status(&edit.seen,cut).unwrap()).any(|(o,status)| o.delete.contains(&r.line) && status==Status::Applied);
                                check!(s, witnessed && text_of(&s,edit.file,r.line)==op.insert[r.offset as usize].as_ref(), "invalid restore by {id}");
                                undone.insert((cut, r.line));
                            }
                        }
                    }
                }
            }
            let mut replaced: BTreeMap<(FileId, LineRef), &Vec<Line>> = BTreeMap::new();
            for id in (1..=at.pos).filter(|&i| e.edit(i).is_some()) {
                let edit = e.edit(id).unwrap();
                for (n, status) in e.status(&at, id).unwrap().iter().enumerate() {
                    let op = (id, n as u32);
                    match *status {
                        Status::Absent => {}
                        Status::Applied => for l in &edit.ops[n].delete {
                            if undone.contains(&(id,*l)) { continue; }
                            let other = replaced.insert((edit.file, *l), &edit.ops[n].insert);
                            let same = other.is_none_or(|o| *o == edit.ops[n].insert);
                            check!(s, same, "two replacements of {l:?} in {at:?}");
                        },
                        Status::Lost { .. } => {
                            check!(s, clashes.iter().any(|c| c.ops.contains(&op)), "{op:?} lost silently in {at:?}");
                        }
                        Status::Settled { by } => {
                            check!(s, in_view(e, &e.edit(by).unwrap().seen, id), "{by} settled {id} unseen");
                            check!(s, in_view(e, &at, by), "{by} settles {id} from outside {at:?}");
                        }
                        Status::Withdrawn => {
                            let named = |ev: &Event| matches!(ev, Event::Yield { ops, .. } if ops.contains(&op));
                            check!(s, e.log()[..at.pos as usize].iter().any(named), "{op:?} withdrawn by nobody");
                        }
                    }
                }
            }
        }
    }

    /// Invariant 3: every version ever written can be had back, whatever happened since.
    #[test]
    fn everything_written_is_recoverable((base, actions) in session(30)) {
        let mut s = Session::new(base);
        let mut wrote = Vec::new();
        for a in &actions {
            wrote.extend(s.run(a).and_then(|w| Some((*w.result.edits.first()?, w.content))));
        }
        for (id, content) in wrote {
            check!(s, s.engine.as_written(id).unwrap() == content, "{id} is {:?} expected {:?}",s.engine.as_written(id),content);
        }
    }

    /// Invariant 2: the log alone determines everything, also after a trip through JSON.
    #[test]
    fn replay_gives_the_same((base, actions) in session(30), seed: u64) {
        let s = run(base, &actions);
        let json = serde_json::to_string(s.engine.log()).unwrap();
        let log: Vec<Event> = serde_json::from_str(&json).unwrap();
        prop_assert_eq!(&log[..], s.engine.log());
        let again = Engine::replay(s.base.clone(), log).unwrap();
        check!(s, dump(&s.engine, seed) == dump(&again, seed), "replay differs");
        // Later events do not change earlier views.
        let pos = seed % (s.engine.head() + 1);
        let prefix = Engine::replay(s.base.clone(), s.engine.log()[..pos as usize].to_vec()).unwrap();
        for at in [At::merged(pos), At::branch("a", pos), At::set((1..=pos).step_by(2), pos)] {
            check!(s, tree(&prefix, &at) == tree(&s.engine, &at), "{at:?} changed after the fact");
            check!(s, prefix.clashes(&at) == s.engine.clashes(&at), "{:#?}\n{:#?}", prefix.clashes(&at), s.engine.clashes(&at));
        }
    }

    #[test]
    fn hide_then_unhide_restores((base, actions) in session(30), pick: u8) {
        let mut s = run(base, &actions);
        let at = |s: &Session| merged(&s.engine);
        let (files, clashes) = (tree(&s.engine, &at(&s)), s.engine.clashes(&at(&s)));
        let already = |s: &Session, t: &Target| s.engine.log().iter().rev().find_map(|e| match e {
            Event::Hide { target, .. } if target == t => Some(true),
            Event::Unhide { target, .. } if target == t => Some(false),
            _ => None,
        }) == Some(true);
        let edits: Vec<Id> = (1..=s.engine.head()).filter(|&i| s.engine.edit(i).is_some()).collect();
        if edits.is_empty() {
            return Ok(());
        }
        for target in [
            Target::Edit(edits[pick as usize % edits.len()]),
            Target::Branch(AUTHORS[pick as usize % AUTHORS.len()].1.into()),
        ] {
            if already(&s, &target) {
                continue;
            }
            let shown = |s: &Session| edits.iter().copied()
                .filter(|&i| in_view(&s.engine, &at(s), i)).collect::<BTreeSet<_>>();
            let was = shown(&s);
            let also: BTreeSet<Id> = s.engine.would_hide(&target).into_iter().collect();
            s.engine.hide("hum", target.clone()).unwrap();
            let own = |id: &Id| match &target {
                Target::Edit(e) => e == id,
                Target::Branch(b) => s.engine.edit(*id).unwrap().by.branch == *b,
            };
            let gone: BTreeSet<Id> = was.difference(&shown(&s)).filter(|i| !own(i)).copied().collect();
            check!(s, gone == also, "hiding {target:?} hid {gone:?}, not {also:?}");
            for id in gone {
                // Or on one already out of merged whose identical twin has now gone too.
                let on = |d: &Id| own(d) || !was.contains(d);
                check!(s, s.engine.dependencies(id).unwrap().iter().any(on), "{id} does not depend on {target:?}");
            }
            s.engine.unhide("hum", target.clone()).unwrap();
            check!(s, tree(&s.engine, &at(&s)) == files, "unhide did not restore the files");
            check!(s, s.engine.clashes(&at(&s)) == clashes, "unhide did not restore the clashes");
        }
    }

    /// Invariant 9.
    #[test]
    fn changed_files_are_those_whose_bytes_differ((base, actions) in session(30), seed: u64) {
        let s = run(base, &actions);
        let (e, head) = (&s.engine, s.engine.head());
        for (from, to) in [(head.saturating_sub(1), head), (seed % (head + 1), (seed >> 8) % (head + 1))] {
            for at in views(e, seed) {
                let a = tree(e, &At::new(at.view.clone(), from));
                let b = tree(e, &At::new(at.view.clone(), to));
                let paths: BTreeSet<_> = a.keys().chain(b.keys()).cloned().collect();
                let differ: Vec<_> = paths.into_iter().filter(|p| a.get(p) != b.get(p)).collect();
                check!(s, e.changed(&at.view, from, to) == differ, "{:?} {from}..{to}: {differ:?}", at.view);
            }
        }
    }

    #[test]
    fn hiding_an_edit_is_as_if_it_had_never_been((base, actions, case) in hide_session(), pick: u16) {
        let mut s = run(base, &actions);
        let edits: Vec<_> = (1..=s.engine.head()).filter(|&i| s.engine.edit(i).is_some()).collect();
        if !edits.is_empty() {
            let i = if case < 5 && pick.is_multiple_of(2) { 0 } else { pick as usize % edits.len() };
            compare_hide(&mut s, edits[i])?;
        }
    }
}

fn compare_hide(s: &mut Session, omit: Id) -> proptest::test_runner::TestCaseResult {
    let mut p = omit::Projection::without(s.base.len(), s.engine.log(), omit);
    s.engine.hide("hum", Target::Edit(omit)).unwrap();
    let replay = Engine::replay(s.base.clone(), std::mem::take(&mut p.log));
    check!(s, replay.is_ok(), "omit {omit}: {:?}", replay.err());
    let other = replay.unwrap();
    let e = &s.engine;
    let ids = &p.ids;
    let all = At::set(ids.keys().copied(), e.head());
    let remapped = At::set(ids.values().copied(), other.head());
    for (a, b) in [(merged(e), merged(&other)), (all, remapped)] {
        let files = e
            .files(&a)
            .into_iter()
            .map(|(path, f)| (path, p.files.get(&f).copied()))
            .collect::<BTreeMap<_, _>>();
        let want = other
            .files(&b)
            .into_iter()
            .map(|(path, f)| (path, Some(f)))
            .collect::<BTreeMap<_, _>>();
        check!(
            s,
            files == want && tree(e, &a) == tree(&other, &b),
            "omit {omit}: {a:?} differs, want {}",
            story(&s.base, &other)
        );
        let mut got = e.clashes(&a);
        let map = |i: &mut Id| *i = ids.get(i).copied().unwrap_or(Id::MAX);
        for path in files.keys() {
            let mut blame = e.blame(&a, path).unwrap();
            for w in &mut blame {
                let line = p.line(w.line);
                check!(s, line.is_some(), "omit {omit}: unmappable {:?} in {path}", w.line);
                w.line = line.unwrap();
                map(&mut w.edit);
                w.also.iter_mut().for_each(map);
            }
            check!(
                s,
                blame == other.blame(&b, path).unwrap(),
                "omit {omit}: {a:?} blame at {path} differs"
            );
        }
        for c in &mut got {
            map(&mut c.loser);
            c.winners.iter_mut().for_each(map);
            c.dependents.iter_mut().for_each(map);
            c.ops.iter_mut().for_each(|(i, _)| map(i));
            c.file = p.files[&c.file];
        }
        got.sort_by_key(|c| (c.file, c.loser));
        let want = other.clashes(&b);
        check!(s, got == want, "omit {omit}: {a:?} clashes {got:?}, expected {want:?}");
        for id in (1..e.head()).filter(|&id| e.edit(id).is_some()) {
            let mut actual = e.status(&a, id).unwrap();
            let Some(&j) = ids.get(&id) else {
                check!(
                    s,
                    actual.iter().all(|x| *x == Status::Absent),
                    "omit {omit} should remove {id}"
                );
                continue;
            };
            for st in &mut actual {
                match st {
                    Status::Lost { to } | Status::Settled { by: to } => {
                        *to = ids.get(to).copied().unwrap_or(Id::MAX)
                    }
                    _ => {}
                }
            }
            let expected = other.status(&b, j).unwrap();
            check!(
                s,
                actual == expected,
                "omit {omit}: {a:?} edit {id} got {actual:?}, expected {expected:?} {}",
                story(&s.base, &other)
            );
        }
    }
    Ok(())
}

/// Found by `hiding_an_edit_is_as_if_it_had_never_been`. Ann's only write while
/// she alone was hidden made Bob's branch return before hers. Hiding that write
/// must also forget the switch state it was written under: then both branches
/// return together and Bob's stale copy of Ann's change loses to her next one.
#[test]
fn a_hidden_write_does_not_separate_two_returns() {
    use Action::*;
    use Do::*;
    use Read::*;
    let base: Files = vec![("f".into(), vec![]), ("g".into(), b"cr\r".to_vec())];
    let actions = [
        Write(0, Fresh, 1, vec![Replace(0, 2)]),
        HideBranch(1),
        Write(0, Fresh, 1, vec![Replace(0, 3)]),
        HideBranch(0),
        Write(1, Set(0), 1, vec![Replace(0, 2)]),
        UnhideBranch(1),
        Write(0, Fresh, 1, vec![Replace(0, 4)]),
        UnhideBranch(0),
    ];
    let mut s = run(base, &actions);
    compare_hide(&mut s, 7).unwrap();
}

/// Also found by `hiding_an_edit_is_as_if_it_had_never_been`. Edit 8 puts back
/// an empty line it had read as cut, an identity first inserted by edit 1. Edit 10
/// later makes edit 1's change again, so the identity outlives hiding edit 1.
/// Edit 8 never saw it then, so it warns about the base line alone.
#[test]
fn a_put_back_does_not_repeat_a_line_from_after_it() {
    use Action::*;
    use Do::*;
    use Read::*;
    let base: Files =
        vec![("f".into(), b"cr\r\nline 10\ncr\r\n\nline 7".to_vec()), ("g".into(), vec![])];
    let actions = [
        Write(35, Fresh, 6, vec![Insert(153, 84), Remove(161, 21)]),
        Write(31, Fresh, 2, vec![Replace(77, 0)]),
        Write(1, Fresh, 1, vec![Replace(0, 1)]),
        Write(46, Branch(2), 6, vec![Insert(17, 44)]),
        HideBranch(7),
        Write(5, Stale(247), 30, vec![Remove(134, 28)]),
        Rename(0, Fresh, 0, 32),
        Write(0, Fresh, 50, vec![Insert(68, 12)]),
        Write(0, Fresh, 0, vec![Replace(3, 0)]),
        Write(0, Stale(190), 56, vec![Replace(152, 12)]),
        Write(0, Fresh, 0, vec![Replace(0, 0)]),
        Write(0, Fresh, 0, vec![Replace(13, 0)]),
        Write(0, Fresh, 0, vec![Replace(0, 1)]),
    ];
    let mut s = run(base, &actions);
    compare_hide(&mut s, 1).unwrap();
}

/// Exhaust every edit in a fixed sample as well as sampling a random
/// target per proptest case. Include no-op hides and count them separately.
#[test]
fn coverage_of_hide_replay() {
    use proptest::strategy::ValueTree;
    use proptest::test_runner::{Config, RngAlgorithm, TestRng, TestRunner};
    let rng = TestRng::deterministic_rng(RngAlgorithm::ChaCha);
    let mut runner = TestRunner::new_with_rng(Config::default(), rng);
    let mut prefixes = [0; 5];
    // Generate the same fixed sample on one RNG, then split the expensive
    // all-edits comparisons across workers without changing the coverage.
    let sessions: Vec<_> = (0..2000)
        .map(|_| {
            let (base, actions, case) = hide_session().new_tree(&mut runner).unwrap().current();
            if case < 5 {
                prefixes[case as usize] += 1;
            }
            (base, actions)
        })
        .collect();
    let (mut targets, mut checked, mut present, mut disputed) = (0, 0, 0, 0);
    std::thread::scope(|scope| {
        let jobs: Vec<_> =
            sessions.chunks(500).map(|batch| scope.spawn(|| check_all_hides(batch))).collect();
        for job in jobs {
            let (n, c, p, d) = job.join().unwrap();
            targets += n;
            checked += c;
            present += p;
            disputed += d;
        }
    });
    println!(
        "hide replay {checked}/{targets}, {present} initially present, {disputed} with open clashes after hide; put-back, identical, delete/reuse, move/reuse, identical put-back prefixes {prefixes:?}"
    );
    assert_eq!(checked, targets);
    assert!(prefixes.into_iter().all(|n| n >= 150));
}

fn check_all_hides(sessions: &[(Files, Vec<Action>)]) -> (usize, usize, usize, usize) {
    let (mut targets, mut checked, mut present, mut disputed) = (0, 0, 0, 0);
    for (base, actions) in sessions {
        let s = run(base.clone(), actions);
        let e = &s.engine;
        let edits: Vec<_> = (1..=e.head()).filter(|&i| e.edit(i).is_some()).collect();
        targets += edits.len();
        for id in edits {
            present += usize::from(in_view(e, &merged(e), id));
            let mut session = Session::new(base.clone());
            session.engine = Engine::replay(base.clone(), e.log().to_vec()).unwrap();
            compare_hide(&mut session, id).unwrap();
            let after = &session.engine;
            disputed += usize::from(!after.clashes(&merged(after)).is_empty());
            checked += 1;
        }
    }
    (targets, checked, present, disputed)
}

/// The properties above mean little if the sessions never get into trouble.
#[test]
fn sessions_reach_the_hard_cases() {
    use proptest::strategy::ValueTree;
    use proptest::test_runner::{Config, RngAlgorithm, TestRng, TestRunner};
    let rng = TestRng::deterministic_rng(RngAlgorithm::ChaCha);
    let mut runner = TestRunner::new_with_rng(Config::default(), rng);
    let mut n: BTreeMap<&str, usize> = BTreeMap::new();
    let mut count = |what, yes: bool| *n.entry(what).or_default() += usize::from(yes);
    for _ in 0..2000 {
        let (base, actions) = session(30).new_tree(&mut runner).unwrap().current();
        let mut s = Session::new(base);
        let (mut clashed, mut hid_dependents) = (false, false);
        for a in &actions {
            let before = merged(&s.engine);
            if let Action::HideBranch(_) | Action::HideEdit(_) = a {
                s.run(a);
                let e = &s.engine;
                if let Some(Event::Hide { target, .. }) = e.log().last() {
                    // The same question one event earlier.
                    let mut e =
                        Engine::replay(s.base.clone(), e.log()[..e.log().len() - 1].to_vec())
                            .unwrap();
                    let also = !e.would_hide(target).is_empty();
                    count("hides", true);
                    count("hides that take dependents along", also);
                    hid_dependents |= also;
                    e.hide("hum", target.clone()).unwrap();
                }
                continue;
            }
            let yielded = matches!(a, Action::Yield(_)) && !s.engine.clashes(&before).is_empty();
            count("yields", yielded);
            let Some(w) = s.run(a) else { continue };
            let e = &s.engine;
            let Some(&id) = w.result.edits.first() else { continue };
            count("edits", true);
            count("edits from an old copy", !w.result.unseen.is_empty());
            count("edits that build on another", !e.dependencies(id).unwrap().is_empty());
            count("edits that clash", !w.result.clashes.is_empty());
            count(
                "clashes over a path",
                w.result
                    .clashes
                    .iter()
                    .any(|c| c.winner_lines.is_empty() && !c.loser_lines.is_empty()),
            );
            count(
                "clashes with dependents",
                w.result.clashes.iter().any(|c| !c.dependents.is_empty()),
            );
            count("clashes with several losers", w.result.clashes.len() > 1);
            count(
                "clashes a later human wins",
                w.by.role == Role::Human && w.result.clashes.iter().any(|c| c.winners == [id]),
            );
            clashed |= !w.result.clashes.is_empty();
        }
        let (e, at) = (&s.engine, merged(&s.engine));
        for id in (1..=e.head()).filter(|&i| e.edit(i).is_some()) {
            let status = e.status(&at, id).unwrap();
            count(
                "edits settled at the end",
                status.iter().any(|s| matches!(s, Status::Settled { .. })),
            );
            count(
                "edits half lost at the end",
                status.contains(&Status::Applied)
                    && status.iter().any(|s| matches!(s, Status::Lost { .. })),
            );
        }
        count("lines from identical edits", lines(e, &at).values().any(|w| !w.also.is_empty()));
        count("sessions", true);
        count("sessions with a clash", clashed);
        count("sessions with a hidden dependent", hid_dependents);
    }
    for (what, n) in &n {
        println!("{n:6}  {what}");
    }
    let least = |what: &str, share: f64, of: &str| {
        assert!(n[what] as f64 >= share * n[of] as f64, "{what}: {} of {}", n[what], n[of]);
    };
    least("sessions with a clash", 0.5, "sessions");
    least("sessions with a hidden dependent", 0.1, "sessions");
    least("edits that clash", 0.15, "edits");
    least("edits that build on another", 0.3, "edits");
    least("edits from an old copy", 0.2, "edits");
    least("yields", 0.02, "edits");
    for rare in [
        "clashes over a path",
        "clashes with dependents",
        "clashes a later human wins",
        "edits settled at the end",
        "edits half lost at the end",
    ] {
        least(rare, 0.005, "edits");
    }
}
