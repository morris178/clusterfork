//! A check a daemon could run after every write and every hide or unhide, with nothing but the
//! public API. Each complaint is a place where text is, or may be, silently wrong.

#![allow(dead_code)] // each test binary uses a part of it

use cfork_core::*;
use std::collections::{BTreeMap, BTreeSet};

pub type Tree = BTreeMap<String, Vec<u8>>;

pub fn tree(e: &Engine, at: &At) -> Tree {
    e.files(at).into_keys().map(|p| (p.clone(), e.render(at, &p).unwrap())).collect()
}

/// The writer's copy must be what they read with their write done to it, file by file. `expected`
/// is kept by the daemon as plain bytes and never comes from the engine.
pub fn copy(e: &Engine, next: &At, expected: &Tree) -> Vec<String> {
    let got = tree(e, next);
    let paths: BTreeSet<&String> = got.keys().chain(expected.keys()).collect();
    let differ = paths.into_iter().filter(|p| got.get(*p) != expected.get(*p));
    differ.map(|p| format!("the writer's copy is wrong at {p}")).collect()
}

/// Every line that an applied op wrote or put back must show in merged, unless an applied op whose
/// author had read it took it out.
pub fn merged(e: &Engine) -> Vec<String> {
    let at = At::merged(e.head());
    let edits = || (1..=e.head()).filter_map(|id| Some((id, e.edit(id)?)));
    let status: BTreeMap<Id, Vec<Status>> =
        edits().map(|(id, _)| (id, e.status(&at, id).unwrap())).collect();
    let applied = |id: Id, n: usize| status[&id][n] == Status::Applied;
    let mut out = Vec::new();
    for (path, file) in e.files(&at) {
        let shown: BTreeSet<LineRef> =
            e.blame(&at, &path).unwrap().iter().map(|w| w.line).collect();
        for (id, edit) in edits().filter(|(_, x)| x.file == file) {
            let mut index = 0;
            for (n, op) in edit.ops.iter().enumerate() {
                let first = index;
                index += op.insert.len() as u32;
                let on_path = edit.kind == Kind::Rename || edit.kind == Kind::Create && n == 0;
                if !applied(id, n) || on_path || op.same.is_some() {
                    continue;
                }
                for (i, text) in op.insert.iter().enumerate() {
                    let old = op.restores.iter().find(|r| r.offset as usize == i).map(|r| r.line);
                    let line = old.unwrap_or(LineRef { edit: id, index: first + i as u32 });
                    let cut_by_reader = || {
                        edits().any(|(later, x)| {
                            // They had read it, or had written the same line themselves.
                            let twin = |i: &Id| {
                                let ops = &e.edit(*i).unwrap().ops;
                                ops.iter().any(|o| o.same.is_some_and(|s| s.edit == id))
                            };
                            let read = || {
                                e.status(&x.seen, id).unwrap()[n] == Status::Applied
                                    || x.seen.plus.iter().any(twin)
                            };
                            later > id
                                && x.file == file
                                && x.ops
                                    .iter()
                                    .enumerate()
                                    .any(|(m, o)| applied(later, m) && o.delete.contains(&line))
                                && read()
                        })
                    };
                    if !shown.contains(&line) && !cut_by_reader() {
                        let text = String::from_utf8_lossy(text);
                        out.push(format!("{path}: {text:?} of edit {id} is gone, and nobody who had read it took it out"));
                    }
                }
            }
        }
    }
    out
}

/// What a hide brings back must come back whole and in a place that still exists. `before` is the
/// position before the hide. This one is a hint, not a proof: show the user the file.
pub fn returned(e: &Engine, before: Id) -> Vec<String> {
    let (was, now) = (At::merged(before), At::merged(e.head()));
    let everything = At::set(std::iter::empty(), 0);
    let mut out = Vec::new();
    for (path, file) in e.files(&now) {
        let lines = |at: &At| -> Vec<LineRef> {
            let here = e.files(at).into_iter().find(|f| f.1 == file);
            here.map_or(vec![], |(p, _)| e.blame(at, &p).unwrap().iter().map(|w| w.line).collect())
        };
        let applied = |at: &At, id: Id, n: usize| e.status(at, id).unwrap()[n] == Status::Applied;
        let old: BTreeSet<LineRef> = lines(&was).into_iter().collect();
        let new: BTreeSet<LineRef> = lines(&now).into_iter().collect();
        let base = lines(&everything);
        let came_back = |l: &LineRef| new.contains(l) && !old.contains(l);
        let ops = || {
            let edits = (1..=before).filter_map(|id| Some((id, e.edit(id)?)));
            let edits = edits.filter(|(_, x)| x.file == file);
            let edits = edits.filter(|(_, x)| !matches!(x.kind, Kind::Rename | Kind::Delete));
            edits.flat_map(|(id, x)| x.ops.iter().enumerate().map(move |(n, op)| (id, n, x, op)))
        };
        // Lines that an op still in force had put back are part of that op's text.
        let shared: BTreeSet<LineRef> = ops()
            .filter(|&(id, n, ..)| applied(&now, id, n))
            .flat_map(|(_, _, _, op)| op.restores.iter().map(|r| r.line))
            .collect();
        for (id, n, edit, op) in ops() {
            let gone = applied(&was, id, n) && !applied(&now, id, n);
            if gone
                && op.delete.iter().any(came_back)
                && op.delete.iter().any(|l| shared.contains(l) && new.contains(l))
            {
                out.push(format!("{path}: what edit {id} had deleted is woven into newer text"));
            }
            if applied(&now, id, n) && op.delete.len() > 1 {
                // Something came back between two lines that this op deleted as neighbours.
                let seen = lines(&edit.seen);
                for w in op.delete.windows(2) {
                    let place = |l: &LineRef| base.iter().position(|b| b == l);
                    let (Some(a), Some(b)) = (place(&w[0]), place(&w[1])) else { continue };
                    let between = base[a.min(b) + 1..a.max(b)].iter();
                    for l in between.filter(|l| came_back(l) && !seen.contains(l)) {
                        out.push(format!("{path}: {l:?} came back inside what edit {id} deleted"));
                    }
                }
            }
        }
    }
    out
}
