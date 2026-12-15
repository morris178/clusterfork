//! An independent attack on the engine: its own generator, its own shrinker, and oracles that do
//! not ask the engine whether the engine is right. `ADV_CASES=200000` runs longer.
mod audit;
use audit::{Tree, tree};
use cfork_core::*;
use std::collections::{BTreeMap, BTreeSet};
use std::panic::{AssertUnwindSafe, catch_unwind};

#[derive(Clone)]
struct Rng(u64);
impl Rng {
    fn new(seed: u64) -> Self {
        Rng(seed.wrapping_mul(0x9e37_79b9_7f4a_7c15) | 1)
    }
    fn next(&mut self) -> u64 {
        self.0 ^= self.0 << 13;
        self.0 ^= self.0 >> 7;
        self.0 ^= self.0 << 17;
        self.0.wrapping_mul(0x2545_f491_4f6c_dd1d) >> 11
    }
    fn below(&mut self, n: usize) -> usize {
        (self.next() % n as u64) as usize
    }
    fn chance(&mut self, percent: usize) -> bool {
        self.below(100) < percent
    }
}

// ---- sessions ----

const WHO: [(&str, &str, Role); 5] = [
    ("ann", "a", Role::Agent),
    ("bob", "b", Role::Agent),
    ("cid", "c", Role::Agent),
    ("dan", "d", Role::Agent),
    ("hum", "h", Role::Human),
];
const PATHS: [&str; 6] = ["f", "g", "h", "d/x", "d/y", "d"];

/// Few distinct lines, most of them boilerplate, as in real code.
const LINES: [&str; 10] = ["}", "", "x {", "y {", "1", "2", "3", "4", "5", "6"];

#[derive(Clone, Debug, PartialEq)]
enum See {
    Fresh,
    /// Merged as it was after the step with this number.
    After(usize),
    /// What the author last had in front of them, with their own writes since.
    Own,
}
#[derive(Clone, Debug, PartialEq)]
enum What {
    /// Replace `cut` lines from `at` by these.
    Edit {
        file: usize,
        at: usize,
        cut: usize,
        put: Vec<usize>,
    },
    Full {
        path: usize,
        text: Vec<usize>,
    },
    Delete {
        file: usize,
    },
    Rename {
        file: usize,
        to: usize,
    },
}
#[derive(Clone, Debug, PartialEq)]
enum Aim {
    Branch(usize),
    Step(usize),
}
#[derive(Clone, Debug, PartialEq)]
enum Act {
    Do(usize, See, What),
    Hide(Aim),
    Unhide(Aim),
    Yield(usize),
}
type Step = (usize, Act);
type Case = (Vec<(String, Vec<usize>)>, Vec<Step>);

#[derive(Clone, Copy)]
struct Mix {
    steps: usize,
    people: usize,
    edit: usize,
    full: usize,
    delete: usize,
    rename: usize,
    hide: usize,
    yields: usize,
    files: usize,
    lines: usize,
}
const CONTENT: Mix = Mix {
    steps: 12,
    people: 5,
    edit: 80,
    full: 2,
    delete: 1,
    rename: 1,
    hide: 10,
    yields: 6,
    files: 1,
    lines: 8,
};
const AGENTS: Mix = Mix { people: 4, ..MOVES };
const AGENTS_TEXT: Mix = Mix { people: 4, ..CONTENT };
const MOVES: Mix = Mix {
    steps: 14,
    people: 5,
    edit: 25,
    full: 18,
    delete: 14,
    rename: 22,
    hide: 14,
    yields: 7,
    files: 3,
    lines: 3,
};

fn text(lines: &[usize]) -> Vec<u8> {
    lines.iter().map(|&l| LINES[l]).collect::<Vec<_>>().join("\n").into_bytes()
}

fn generate(seed: u64, m: Mix) -> Case {
    let mut r = Rng::new(seed);
    let words = |r: &mut Rng, n: usize| (0..n).map(|_| r.below(LINES.len())).collect::<Vec<_>>();
    let base = (0..1 + r.below(m.files))
        .map(|i| {
            let n = 1 + r.below(m.lines);
            (PATHS[i].to_string(), words(&mut r, n))
        })
        .collect();
    let mut steps = Vec::new();
    for uid in 1..=3 + r.below(m.steps) {
        let total = m.edit + m.full + m.delete + m.rename + m.hide + m.yields;
        let mut pick = r.below(total);
        let mut is = |n: usize| {
            let hit = pick < n;
            pick = if hit { usize::MAX } else { pick - n };
            hit
        };
        let what = if is(m.edit) {
            let n = r.below(4);
            Some(What::Edit {
                file: r.below(4),
                at: r.below(m.lines + 2),
                cut: r.below(4),
                put: words(&mut r, n),
            })
        } else if is(m.full) {
            let n = 1 + r.below(3);
            Some(What::Full { path: r.below(PATHS.len()), text: words(&mut r, n) })
        } else if is(m.delete) {
            Some(What::Delete { file: r.below(4) })
        } else if is(m.rename) {
            Some(What::Rename { file: r.below(4), to: r.below(PATHS.len()) })
        } else {
            None
        };
        let act = if let Some(what) = what {
            let see = match r.below(10) {
                0..4 => See::Fresh,
                4..8 => See::After(r.below(uid)),
                _ => See::Own,
            };
            Act::Do(r.below(m.people), see, what)
        } else if is(m.hide) {
            let aim = if r.chance(50) {
                Aim::Branch(r.below(m.people))
            } else {
                Aim::Step(1 + r.below(uid))
            };
            if r.chance(50) { Act::Hide(aim) } else { Act::Unhide(aim) }
        } else {
            Act::Yield(r.below(8))
        };
        steps.push((uid, act));
    }
    (base, steps)
}

struct World {
    base: Vec<(String, Vec<u8>)>,
    e: Engine,
    /// The log position after each step, and the edits it made.
    after: BTreeMap<usize, Id>,
    made: BTreeMap<usize, Vec<Id>>,
    own: Vec<At>,
    /// What a plain directory would hold if only this author wrote to it since their last read.
    disk: Vec<Tree>,
}

struct Wrote {
    who: usize,
    seen: At,
    fresh: bool,
    written: Written,
    /// Merged before, and what an ordinary directory holding that would be now.
    expected: Tree,
}

impl World {
    fn new(base: &[(String, Vec<usize>)]) -> Self {
        let base: Vec<_> = base.iter().map(|(p, t)| (p.clone(), text(t))).collect();
        let e = Engine::new(base.clone());
        let disk = vec![tree(&e, &At::merged(0)); WHO.len()];
        World {
            base,
            e,
            after: BTreeMap::new(),
            made: BTreeMap::new(),
            own: vec![At::merged(0); WHO.len()],
            disk,
        }
    }
    fn now(&self) -> At {
        At::merged(self.e.head())
    }
    fn merged(&self) -> Tree {
        tree(&self.e, &self.now())
    }
    fn pos(&self, step: usize) -> Id {
        self.after.range(..=step).next_back().map_or(0, |(_, &p)| p)
    }
    fn target(&self, aim: &Aim) -> Option<Target> {
        Some(match aim {
            Aim::Branch(b) => Target::Branch(WHO[*b].1.into()),
            Aim::Step(s) => Target::Edit(*self.made.get(s)?.first()?),
        })
    }

    fn run(&mut self, (uid, act): &Step) -> Option<Wrote> {
        let mut out = None;
        match act {
            Act::Hide(aim) => {
                if let Some(t) = self.target(aim) {
                    self.e.hide("hum", t).unwrap();
                }
            }
            Act::Unhide(aim) => {
                if let Some(t) = self.target(aim) {
                    self.e.unhide("hum", t).unwrap();
                }
            }
            Act::Yield(n) => {
                let open = self.e.clashes(&self.now());
                if let Some(c) = open.get(n % open.len().max(1)) {
                    self.e.yield_clash("x", c.loser).unwrap();
                }
            }
            Act::Do(who, see, what) => out = self.act(*who, see, what),
        }
        if let Some(w) = &out {
            self.made.insert(*uid, w.written.edits.clone());
        }
        self.after.insert(*uid, self.e.head());
        out
    }

    fn act(&mut self, who: usize, see: &See, what: &What) -> Option<Wrote> {
        let (author, branch, role) = WHO[who];
        let by = Actor { author: author.into(), role, branch: branch.into() };
        let at = match see {
            See::Fresh => self.e.home(branch),
            See::After(s) => At::merged(self.pos(*s)),
            See::Own => self.own[who].clone(),
        };
        if *see != See::Own {
            self.disk[who] = tree(&self.e, &at);
            self.own[who] = at.clone();
        }
        let files = tree(&self.e, &at);
        let nth = |n: &usize| files.keys().nth(n % files.len().max(1)).cloned();
        // (path written or left, its content, path left)
        let mut merged = self.merged();
        let fresh = at == self.now() && at == self.e.home(branch);
        let written = match what {
            What::Edit { .. } | What::Full { .. } => {
                let (path, content) = match what {
                    What::Edit { file, at, cut, put } => {
                        let path = nth(file)?;
                        let old = String::from_utf8(files[&path].clone()).unwrap();
                        let mut lines: Vec<&str> = old.split('\n').collect();
                        let from = at % (lines.len() + 1);
                        let to = (from + cut).min(lines.len());
                        lines.splice(from..to, put.iter().map(|&l| LINES[l]));
                        (path, lines.join("\n").into_bytes())
                    }
                    What::Full { path, text: t } => (PATHS[*path].to_string(), text(t)),
                    _ => unreachable!(),
                };
                let w = self.e.write(&by, &path, &content, Some(&at)).ok()?;
                for t in [&mut merged, &mut self.disk[who]] {
                    t.insert(path.clone(), content.clone());
                }
                w
            }
            What::Delete { file } => {
                let path = nth(file)?;
                let w = self.e.delete(&by, &path, Some(&at)).unwrap();
                merged.remove(&path);
                self.disk[who].remove(&path);
                w
            }
            What::Rename { file, to } => {
                let from = nth(file)?;
                let to = PATHS[*to];
                let w = self.e.rename(&by, &from, to, Some(&at)).ok()?;
                for t in [&mut merged, &mut self.disk[who]] {
                    if let Some(c) = t.remove(&from) {
                        t.insert(to.to_string(), c);
                    }
                }
                w
            }
        };
        self.own[who] = written.next.clone();
        Some(Wrote { who, seen: at, fresh, written, expected: merged })
    }
}

fn run(case: &Case) -> World {
    let mut w = World::new(&case.0);
    case.1.iter().for_each(|s| drop(w.run(s)));
    w
}

fn story(w: &World) -> String {
    let t = |l: &[u8]| String::from_utf8_lossy(l).into_owned();
    let mut out = String::new();
    for (p, c) in &w.base {
        out += &format!("  base {p} {:?}\n", t(c));
    }
    for (i, ev) in w.e.log().iter().enumerate() {
        let id = i as Id + 1;
        out += &format!("  {id} ");
        if let Event::Edit(x) = ev {
            out += &format!(
                "{} {:?} file{} @{:?}:{}{:?}",
                x.by.author, x.kind, x.file.0, x.seen.view, x.seen.pos, x.seen.plus
            );
            for op in &x.ops {
                let r = |l: &LineRef| format!("{}.{}", l.edit, l.index);
                let del: Vec<_> = op.delete.iter().map(r).collect();
                let ins: Vec<_> = op.insert.iter().map(|l| t(l)).collect();
                let back: Vec<_> =
                    op.restores.iter().map(|x| format!("{}x{:?}", r(&x.line), x.cuts)).collect();
                out += &format!(
                    " | -{del:?} +{ins:?} after {:?} back {back:?}",
                    op.after.as_ref().map(r)
                );
            }
            out += &format!(" => {:?}\n", w.e.status(&w.now(), id).unwrap());
        } else {
            out += &format!("{ev:?}\n");
        }
    }
    for (p, c) in w.merged() {
        out += &format!("  merged {p} {:?}\n", t(&c));
    }
    for c in w.e.clashes(&w.now()) {
        out +=
            &format!("  clash {:?} beat {} {:?} at {}\n", c.winners, c.loser, c.dependents, c.path);
    }
    out
}

// ---- search and shrink ----

type Check = fn(&Case) -> Result<(), String>;

fn fails(check: Check, case: &Case) -> Option<String> {
    match catch_unwind(AssertUnwindSafe(|| check(case))) {
        Ok(Ok(())) => None,
        Ok(Err(e)) => Some(e),
        Err(p) => {
            let s = p.downcast_ref::<String>().cloned();
            let s = s.or_else(|| p.downcast_ref::<&str>().map(|s| s.to_string()));
            Some(format!("PANIC {}", s.unwrap_or_default()))
        }
    }
}

fn shrink(check: Check, mut case: Case) -> Case {
    let mut budget = 4000;
    let mut try_ = |c: Case, best: &mut Case| {
        budget -= 1;
        let ok = budget > 0 && fails(check, &c).is_some();
        if ok {
            *best = c;
        }
        ok
    };
    loop {
        let before = case.clone();
        let mut i = 0;
        while i < case.1.len() {
            let mut c = case.clone();
            c.1.remove(i);
            if !try_(c, &mut case) {
                i += 1;
            }
        }
        for i in 0..case.1.len() {
            let mut options = Vec::new();
            if let Act::Do(who, see, what) = &case.1[i].1 {
                if *see != See::Fresh {
                    options.push(Act::Do(*who, See::Fresh, what.clone()));
                }
                if let What::Edit { file, at, cut, put } = what {
                    for n in 0..put.len() {
                        let mut p = put.clone();
                        p.remove(n);
                        options.push(Act::Do(
                            *who,
                            see.clone(),
                            What::Edit { file: *file, at: *at, cut: *cut, put: p },
                        ));
                    }
                    if *cut > 0 {
                        options.push(Act::Do(
                            *who,
                            see.clone(),
                            What::Edit { file: *file, at: *at, cut: cut - 1, put: put.clone() },
                        ));
                    }
                }
                if let What::Full { path, text } = what
                    && text.len() > 1
                {
                    options.push(Act::Do(
                        *who,
                        see.clone(),
                        What::Full { path: *path, text: text[1..].to_vec() },
                    ));
                }
            }
            for o in options {
                let mut c = case.clone();
                c.1[i].1 = o;
                try_(c, &mut case);
            }
        }
        for f in 0..case.0.len() {
            let mut i = 0;
            while case.0[f].1.len() > 1 && i < case.0[f].1.len() {
                let mut c = case.clone();
                c.0[f].1.remove(i);
                if !try_(c, &mut case) {
                    i += 1;
                }
            }
        }
        if case == before {
            return case;
        }
    }
}

fn cases(default: u64) -> u64 {
    // Keep a deterministic sample of every mix in the quick debug suite.
    // Release runs and explicit ADV_CASES still exercise the full budgets.
    let default = if cfg!(debug_assertions) { default.min(1000) } else { default };
    std::env::var("ADV_CASES").ok().and_then(|s| s.parse().ok()).unwrap_or(default)
}

/// Runs the check on many sessions and reports how many fail, with the shortest few of them.
fn explore(check: Check, mixes: &[Mix], default: u64) {
    let (n, start) = (cases(default), std::env::var("ADV_SEED").map_or(0, |s| s.parse().unwrap()));
    let threads = 6;
    let hook = std::panic::take_hook();
    std::panic::set_hook(Box::new(|_| {}));
    let mut found: Vec<(u64, Case, String)> = std::thread::scope(|s| {
        let work = |t: u64| {
            move || {
                let mut found = Vec::new();
                for seed in (start + t..start + n).step_by(threads) {
                    let case = generate(seed, mixes[seed as usize / threads % mixes.len()]);
                    if fails(check, &case).is_some() {
                        // Shrinking costs more than finding.
                        let case = if found.len() < 40 { shrink(check, case) } else { case };
                        let why = fails(check, &case).unwrap();
                        found.push((seed, case, why));
                    }
                }
                found
            }
        };
        let all: Vec<_> = (0..threads as u64).map(|t| s.spawn(work(t))).collect();
        all.into_iter().flat_map(|h| h.join().unwrap()).collect()
    });
    std::panic::set_hook(hook);
    found.sort_by_key(|(seed, (b, s), _)| {
        (s.len(), b.iter().map(|f| f.1.len()).sum::<usize>(), *seed)
    });
    let show: usize = std::env::var("ADV_SHOW").ok().and_then(|s| s.parse().ok()).unwrap_or(3);
    for (seed, case, why) in found.iter().take(show) {
        println!("seed {seed}: {why}\n  steps {:?}", case.1);
        if let Ok(w) = catch_unwind(AssertUnwindSafe(|| run(case))) {
            println!("{}", story(&w));
        }
    }
    assert!(found.is_empty(), "{} of {n} sessions fail", found.len());
}

// ---- oracles ----

fn readable(t: &Tree) -> BTreeMap<&str, std::borrow::Cow<'_, str>> {
    t.iter().map(|(p, c)| (&p[..], String::from_utf8_lossy(c))).collect()
}

/// Is every content of `want` somewhere in `got`?
fn holds_all(got: &Tree, want: &Tree) -> bool {
    let mut left: Vec<_> = got.values().collect();
    want.values().all(|c| left.iter().position(|l| *l == c).map(|i| left.remove(i)).is_some())
}

/// After a write to a file's content, the author's copy is what a directory holding their read
/// would be: every file of it, not just the written one. With `moves`, also after a delete or a
/// move. The source path in the copy must stay empty.
fn copy_is_a_disk((base, steps): &Case, moves: bool) -> Result<(), String> {
    let mut w = World::new(base);
    for s in steps {
        let Some(x) = w.run(s) else { continue };
        let copy = tree(&w.e, &x.written.next);
        let moved = matches!(s.1, Act::Do(_, _, What::Delete { .. } | What::Rename { .. }));
        let disk = &w.disk[x.who];
        if (!moved || moves) && copy != *disk {
            let (copy, disk) = (readable(&copy), readable(disk));
            return Err(format!("step {}: the copy is {copy:?}, a disk would hold {disk:?}", s.0));
        }
        w.disk[x.who] = copy;
    }
    Ok(())
}

/// A fresh write changes only its target. For moves, check that all expected contents survive.
fn fresh_write_changes_only_its_target((base, steps): &Case, moves: bool) -> Result<(), String> {
    let mut w = World::new(base);
    for s in steps {
        let Some(x) = w.run(s) else { continue };
        let merged = w.merged();
        let moved = matches!(s.1, Act::Do(_, _, What::Delete { .. } | What::Rename { .. }));
        if x.fresh
            && if moved { moves && !holds_all(&merged, &x.expected) } else { merged != x.expected }
        {
            let (merged, disk) = (readable(&merged), readable(&x.expected));
            return Err(format!("step {}: merged is {merged:?}, a disk would hold {disk:?}", s.0));
        }
    }
    Ok(())
}

/// What an op that counts as applied wrote is there, right after the write. `put_back` includes
/// lines that count as deleted ones put back.
fn applied_text_shows((base, steps): &Case, put_back: bool) -> Result<(), String> {
    let mut w = World::new(base);
    for s in steps {
        let Some(x) = w.run(s) else { continue };
        for &id in &x.written.edits {
            let edit = w.e.edit(id).unwrap();
            let files = w.e.files(&w.now());
            let Some(path) = files.iter().find(|f| *f.1 == edit.file).map(|f| f.0) else {
                continue;
            };
            let shown: BTreeSet<LineRef> =
                w.e.blame(&w.now(), path).unwrap().iter().map(|l| l.line).collect();
            let mut index = 0;
            for (n, status) in w.e.status(&w.now(), id).unwrap().into_iter().enumerate() {
                let op = &edit.ops[n];
                let first = index;
                index += op.insert.len() as u32;
                let on_path = matches!(edit.kind, Kind::Rename | Kind::Delete)
                    || edit.kind == Kind::Create && n == 0;
                if status != Status::Applied || on_path || op.same.is_some() {
                    continue;
                }
                for (i, text) in op.insert.iter().enumerate() {
                    let old = op.restores.iter().find(|r| r.offset as usize == i).map(|r| r.line);
                    let line = old.unwrap_or(LineRef { edit: id, index: first + i as u32 });
                    if !shown.contains(&line) && (put_back || old.is_none()) {
                        let text = String::from_utf8_lossy(text);
                        return Err(format!("edit {id} is applied, but its {text:?} is missing"));
                    }
                }
            }
        }
    }
    Ok(())
}

/// An edit nobody read is not missed: hiding it gives the session without it, run again from the
/// authors' actual buffers rather than from the recorded operations.
fn hiding_unread_work_is_the_session_without_it((base, steps): &Case) -> Result<(), String> {
    let w = run(&(base.clone(), steps.clone()));
    let e = &w.e;
    'next: for (uid, ids) in &w.made {
        if ids.is_empty()
            || steps.iter().any(|s| {
                matches!(&s.1, Act::Hide(Aim::Step(t)) | Act::Unhide(Aim::Step(t)) if t == uid)
                    || matches!(s.1, Act::Yield(_))
            })
        {
            continue;
        }
        for (_, others) in w.made.range(uid + 1..) {
            for id in others {
                let seen = &e.edit(*id).unwrap().seen;
                let saw = |i: &Id| e.status(seen, *i).unwrap().iter().any(|s| *s != Status::Absent);
                if seen.pos >= ids[0] && ids.iter().any(saw)
                    || seen.plus.iter().any(|p| ids.contains(p))
                {
                    continue 'next;
                }
            }
        }
        let without: Vec<Step> = steps.iter().filter(|s| s.0 != *uid).cloned().collect();
        let other = run(&(base.clone(), without));
        let mut same = other.made.iter().map(|(k, v)| (*k, v.len())).collect::<Vec<_>>();
        let mut with =
            w.made.iter().filter(|m| m.0 != uid).map(|(k, v)| (*k, v.len())).collect::<Vec<_>>();
        same.retain(|x| x.1 > 0);
        with.retain(|x| x.1 > 0);
        if same != with {
            continue; // an author's position now means another copy
        }
        let mut hidden = run(&(base.clone(), steps.clone()));
        for id in ids {
            hidden.e.hide("hum", Target::Edit(*id)).unwrap();
        }
        let (a, b) = (hidden.merged(), other.merged());
        // "Where that is impossible, a clash is reported, never a silent difference."
        if a != b && losers(&hidden).len() <= losers(&other).len() {
            return Err(format!(
                "hiding step {uid} (edits {ids:?}) gives {:?}, without it {:?}; clashes {:?} / {:?}",
                readable(&a),
                readable(&b),
                losers(&hidden),
                losers(&other)
            ));
        }
    }
    Ok(())
}
fn losers(w: &World) -> Vec<(Id, Vec<Id>)> {
    w.e.clashes(&w.now()).into_iter().map(|c| (c.loser, c.winners)).collect()
}

/// No write in between: any dance of hides that ends where it began leaves no trace.
fn switching_back_and_forth_restores((base, steps): &Case) -> Result<(), String> {
    let mut w = run(&(base.clone(), steps.clone()));
    let mut hidden: BTreeSet<Target> = BTreeSet::new();
    for ev in w.e.log() {
        match ev {
            Event::Hide { target, .. } => drop(hidden.insert(target.clone())),
            Event::Unhide { target, .. } => drop(hidden.remove(target)),
            _ => {}
        }
    }
    let mut targets: Vec<Target> = ["a", "b", "h"].map(|b| Target::Branch(b.into())).to_vec();
    targets.extend(w.made.values().flatten().take(6).map(|&i| Target::Edit(i)));
    let mut r = Rng::new(steps.len() as u64 * 77 + w.e.head());
    let (files, clashes) = (w.merged(), w.e.clashes(&w.now()));
    let mut now = hidden.clone();
    for _ in 0..6 {
        let t = targets[r.below(targets.len())].clone();
        if now.remove(&t) {
            w.e.unhide("hum", t).unwrap();
        } else {
            now.insert(t.clone());
            w.e.hide("hum", t).unwrap();
        }
    }
    for t in now.difference(&hidden) {
        w.e.unhide("hum", t.clone()).unwrap();
    }
    for t in hidden.difference(&now) {
        w.e.hide("hum", t.clone()).unwrap();
    }
    let what = "after hides and unhides that cancel out";
    if w.merged() != files {
        return Err(format!(
            "{what}: {:?}, before {:?}\n{}",
            readable(&w.merged()),
            readable(&files),
            story(&w)
        ));
    }
    if w.e.clashes(&w.now()) != clashes {
        return Err(format!(
            "{what}: clashes {:?}, before {:?}\n{}",
            losers(&w),
            clashes.iter().map(|c| (c.loser, &c.winners)).collect::<Vec<_>>(),
            story(&w)
        ));
    }
    Ok(())
}

/// "Returning work counts as new": unhiding gives what writing that work now would have given.
/// Only for work nobody else has read, so that it can be moved to the end of the session.
fn returning_work_counts_as_new((base, steps): &Case) -> Result<(), String> {
    let third = steps.len() / 3;
    let who = 0;
    let of = |s: &&Step, mine: bool| matches!(s.1, Act::Do(by, ..) if (by == who) == mine);
    let before: Vec<Step> = steps[..third].iter().filter(|s| of(s, false)).cloned().collect();
    let mine: Vec<Step> = steps[third..2 * third].iter().filter(|s| of(s, true)).cloned().collect();
    let since: Vec<Step> = steps[third..].iter().filter(|s| of(s, false)).cloned().collect();
    if mine.is_empty() || since.is_empty() {
        return Ok(());
    }
    // Ann reads once, before anything of hers, then goes on from her own copy.
    let last = before.last().map_or(0, |s| s.0);
    let mine: Vec<Step> = mine
        .into_iter()
        .enumerate()
        .map(|(i, (uid, act))| {
            let Act::Do(w, see, what) = act else { unreachable!() };
            let see = match see {
                _ if i > 0 => See::Own,
                See::After(n) if n <= last => See::After(n),
                _ => See::After(last),
            };
            (uid, Act::Do(w, see, what))
        })
        .collect();
    let first_mine = mine[0].0;
    let since: Vec<Step> = since
        .into_iter()
        .map(|(uid, act)| {
            let Act::Do(w, see, what) = act else { unreachable!() };
            // After a step of the interval, or before ann's.
            let see = match see {
                See::After(n) if n >= first_mine && n > last => See::Fresh,
                s => s,
            };
            (uid + 1000, Act::Do(w, see, what))
        })
        .collect();
    let mut a = World::new(base);
    before.iter().chain(&mine).for_each(|s| drop(a.run(s)));
    a.e.hide("hum", Target::Branch("a".into())).unwrap();
    since.iter().for_each(|s| drop(a.run(s)));
    let away = a.merged();
    a.e.unhide("hum", Target::Branch("a".into())).unwrap();
    let mut b = World::new(base);
    before.iter().chain(&since).chain(&mine).for_each(|s| drop(b.run(s)));
    let made = |w: &World| {
        w.made.iter().map(|(k, v)| (*k, v.len())).filter(|x| x.1 > 0).collect::<Vec<_>>()
    };
    if made(&a) != made(&b) {
        return Ok(());
    }
    // Inserts at one place keep their id order, which is documented; a deletion made meanwhile
    // stays, where the same work written now would beat it, which is decided.
    let deletes = |w: &World| {
        w.e.log().iter().any(|ev| matches!(ev, Event::Edit(x) if x.kind == Kind::Delete))
    };
    let bag = |t: Tree| -> Vec<(String, Vec<String>)> {
        t.into_iter()
            .map(|(p, c)| {
                let mut l: Vec<_> =
                    String::from_utf8(c).unwrap().split('\n').map(String::from).collect();
                l.sort();
                (p, l)
            })
            .collect()
    };
    if bag(a.merged()) != bag(b.merged()) && !deletes(&a) {
        return Err(format!(
            "unhide gives {:?}, the same work written now {:?}; while away {:?}; clashes {:?} / {:?}\nUNHIDE\n{}NEW\n{}",
            readable(&a.merged()),
            readable(&b.merged()),
            readable(&away),
            losers(&a),
            losers(&b),
            story(&a),
            story(&b)
        ));
    }
    Ok(())
}

/// A write only takes text out of merged that its author was shown by their last read, or a clash
/// says so. Lines that count as put back are left out here: finding 1.
fn removed_text_was_read((base, steps): &Case) -> Result<(), String> {
    let mut w = World::new(base);
    let lines = |w: &World, at: &At| -> BTreeMap<(FileId, LineRef), BTreeSet<Id>> {
        let mut out = BTreeMap::new();
        for (p, f) in w.e.files(at) {
            for l in w.e.blame(at, &p).unwrap() {
                out.insert((f, l.line), [l.edit].into_iter().chain(l.also).collect());
            }
        }
        out
    };
    for s in steps {
        let before = lines(&w, &w.now());
        let Some(x) = w.run(s) else { continue };
        let Some(&id) = x.written.edits.first() else { continue };
        let after = lines(&w, &w.now());
        // Their copy can hold more than that after a delete, which is the point.
        let read = At::new(x.seen.view.clone(), x.seen.pos);
        let files: BTreeSet<FileId> = w.e.files(&read).into_values().collect();
        let put_back = |l: &LineRef| {
            let edits = (1..id).filter_map(|i| w.e.edit(i));
            edits.flat_map(|e| &e.ops).any(|o| o.restores.iter().any(|r| r.line == *l))
        };
        for ((f, l), by) in before.iter().filter(|(l, _)| !after.contains_key(l)) {
            // Including a line they wrote themselves, in the same words as somebody else.
            let own = x.seen.plus.iter().flat_map(|&i| &w.e.edit(i).unwrap().ops);
            let own: BTreeSet<Id> = own.filter_map(|o| o.same.map(|s| s.edit)).collect();
            let shown = |i: &Id| {
                x.seen.plus.contains(i)
                    || own.contains(i)
                    || files.contains(f)
                        && (*i == 0 || w.e.status(&read, *i).unwrap().contains(&Status::Applied))
            };
            if !by.iter().any(shown) && x.written.clashes.is_empty() && !put_back(l) {
                let who = WHO[x.who].0;
                return Err(format!(
                    "edit {id} by {who} removes {l:?} by {by:?}, unread and untold"
                ));
            }
        }
    }
    Ok(())
}

/// An agent's write leaves other people's files where they are, even if it says otherwise.
fn agents_do_not_displace_files((base, steps): &Case) -> Result<(), String> {
    let mut w = World::new(base);
    for s in steps {
        let before = w.e.files(&w.now());
        let Some(x) = w.run(s) else { continue };
        let touched: BTreeSet<FileId> =
            x.written.edits.iter().map(|&i| w.e.edit(i).unwrap().file).collect();
        let after = w.e.files(&w.now());
        for (p, f) in &before {
            if !touched.contains(f) && after.get(p) != Some(f) && !after.values().any(|g| g == f) {
                return Err(format!(
                    "{}'s step {} puts {f:?} out of {p}; fresh {}; clashes {:?}",
                    WHO[x.who].0,
                    s.0,
                    x.fresh,
                    x.written.clashes.iter().map(|c| (c.loser, &c.winners)).collect::<Vec<_>>()
                ));
            }
        }
    }
    Ok(())
}

fn changed_is_exact((base, steps): &Case) -> Result<(), String> {
    let w = run(&(base.clone(), steps.clone()));
    let head = w.e.head();
    for view in [View::Merged, View::Branch("a".into()), View::Branch("b".into())] {
        for from in 0..=head {
            for to in [head, (from + 1).min(head)] {
                let a = tree(&w.e, &At::new(view.clone(), from));
                let b = tree(&w.e, &At::new(view.clone(), to));
                let all: BTreeSet<_> = a.keys().chain(b.keys()).cloned().collect();
                let want: Vec<_> = all.into_iter().filter(|p| a.get(p) != b.get(p)).collect();
                let got = w.e.changed(&view, from, to);
                if got != want {
                    return Err(format!(
                        "changed({view:?}, {from}, {to}) = {got:?}, bytes say {want:?}"
                    ));
                }
            }
        }
    }
    Ok(())
}

/// The names of files are only names: renaming them all in advance renames the result.
fn names_do_not_matter((base, steps): &Case) -> Result<(), String> {
    // Turn the log's paths around so that their order is reversed.
    let swap = |p: &str| -> String {
        p.split('/')
            .map(|s| s.chars().map(|c| char::from(b'z' - (c as u8 - b'a'))).collect::<String>())
            .collect::<Vec<_>>()
            .join("/")
    };
    let w = run(&(base.clone(), steps.clone()));
    if base.len() > 1 {
        return Ok(()); // base files are numbered by path
    }
    let mut log = w.e.log().to_vec();
    for ev in &mut log {
        if let Event::Edit(x) = ev
            && matches!(x.kind, Kind::Create | Kind::Rename)
        {
            let p = String::from_utf8(x.ops[0].insert[0].to_vec()).unwrap();
            x.ops[0].insert[0] = swap(&p).into_bytes().into();
        }
    }
    let renamed: Vec<_> = w.base.iter().map(|(p, c)| (swap(p), c.clone())).collect();
    let other = Engine::replay(renamed, log).map_err(|e| e.to_string())?;
    let want: Tree = w.merged().into_iter().map(|(p, c)| (swap(&p), c)).collect();
    let got = tree(&other, &w.now());
    if got != want {
        return Err(format!(
            "with other names {:?}, expected {:?}",
            readable(&got),
            readable(&want)
        ));
    }
    Ok(())
}

/// A log from before the read evidence was recorded, or whose evidence was dropped, replays.
fn replay_without_evidence((base, steps): &Case) -> Result<(), String> {
    let w = run(&(base.clone(), steps.clone()));
    let mut json: serde_json::Value = serde_json::to_value(w.e.log()).unwrap();
    for ev in json.as_array_mut().unwrap() {
        if let Some(ops) = ev.get_mut("Edit").and_then(|e| e.get_mut("ops")) {
            for op in ops.as_array_mut().unwrap() {
                if op.get("restores").is_some() {
                    return Ok(()); // such an op has lost its place and cannot be old
                }
                for k in ["context", "same"] {
                    op.as_object_mut().unwrap().remove(k);
                }
            }
        }
    }
    let log: Vec<Event> = serde_json::from_value(json).unwrap();
    let other = Engine::replay(w.base.clone(), log).map_err(|e| format!("replay: {e}"))?;
    let got = tree(&other, &w.now());
    if got != w.merged() || other.clashes(&w.now()) != w.e.clashes(&w.now()) {
        return Err(format!(
            "without evidence {:?}, with {:?}",
            readable(&got),
            readable(&w.merged())
        ));
    }
    if other.log() != w.e.log() {
        return Err("the evidence is not the same when recorded again".into());
    }
    Ok(())
}

/// One author alone, never reading again, has a branch view equal to their copy.
fn branch_view_is_the_lone_authors_copy((base, steps): &Case) -> Result<(), String> {
    let mut w = World::new(base);
    for (uid, act) in steps {
        if let Act::Do(who, _, what) = act {
            let see = if *who == 0 { See::Own } else { See::Fresh };
            w.run(&(*uid, Act::Do(*who, see, what.clone())));
        }
    }
    let view = tree(&w.e, &At::branch("a", w.e.head()));
    if view != w.disk[0] {
        return Err(format!(
            "ann's branch view {:?}, her copy {:?}",
            readable(&view),
            readable(&w.disk[0])
        ));
    }
    Ok(())
}

#[test]
fn writing_content_leaves_the_rest_of_the_copy_alone() {
    explore(|c| copy_is_a_disk(c, false), &[CONTENT, MOVES], 3000);
}
#[test]
fn writing_content_to_what_was_just_read_changes_nothing_else() {
    explore(|c| fresh_write_changes_only_its_target(c, false), &[CONTENT, MOVES], 3000);
}
#[test]
fn applied_text_shows_unless_it_was_put_back() {
    explore(|c| applied_text_shows(c, false), &[CONTENT, MOVES], 3000);
}
/// The audit of merged complains about nothing but lines that were put back.
#[test]
fn the_audit_raises_no_false_alarm() {
    fn check(case: &Case) -> Result<(), String> {
        let w = run(case);
        let put_back =
            w.e.log().iter().any(
                |ev| matches!(ev, Event::Edit(x) if x.ops.iter().any(|o| !o.restores.is_empty())),
            );
        match &audit::merged(&w.e)[..] {
            [first, ..] if !put_back => Err(first.clone()),
            _ => Ok(()),
        }
    }
    explore(check, &[CONTENT, MOVES], 3000);
}
#[test]
fn hides_that_cancel_out_leave_no_trace() {
    explore(switching_back_and_forth_restores, &[CONTENT, MOVES], 3000);
}
#[test]
fn changed_names_the_paths_whose_bytes_differ() {
    explore(changed_is_exact, &[CONTENT, MOVES], 3000);
}
#[test]
fn file_names_have_no_influence() {
    explore(names_do_not_matter, &[CONTENT, MOVES], 3000);
}
#[test]
fn old_logs_replay_the_same() {
    explore(replay_without_evidence, &[CONTENT, MOVES], 3000);
}
#[test]
fn a_lone_authors_branch_view_is_their_copy() {
    explore(branch_view_is_the_lone_authors_copy, &[CONTENT, MOVES], 3000);
}

#[test]
fn incremental_audit_checks_each_write_against_the_authors_disk() {
    fn check((base, steps): &Case) -> Result<(), String> {
        let mut world = World::new(base);
        for step in steps {
            if let Some(w) = world.run(step) {
                let issues = world.e.audit_write(&w.written, &world.disk[w.who]);
                if !issues.is_empty() {
                    return Err(format!("step {}: {issues:?}", step.0));
                }
            }
        }
        Ok(())
    }
    explore(check, &[CONTENT, MOVES], 3000);
}

// Longer runs for the original review findings.

#[test]
fn applied_text_shows_in_merged() {
    explore(|c| applied_text_shows(c, true), &[CONTENT, MOVES], 20000);
}
#[test]
fn a_write_removes_only_what_its_author_read() {
    explore(removed_text_was_read, &[CONTENT, MOVES], 50000);
}
#[test]
fn unhidden_work_is_like_work_written_now() {
    explore(returning_work_counts_as_new, &[AGENTS_TEXT, AGENTS], 200000);
}
#[test]
fn deleting_or_moving_leaves_the_other_files_of_the_copy() {
    explore(|c| copy_is_a_disk(c, true), &[MOVES], 200000);
}
#[test]
fn deleting_or_moving_what_was_just_read_loses_no_other_file() {
    explore(|c| fresh_write_changes_only_its_target(c, true), &[MOVES], 200000);
}
#[test]
fn an_agents_write_puts_no_other_file_out_of_merged() {
    explore(agents_do_not_displace_files, &[AGENTS], 50000);
}
#[test]
fn hiding_unread_work_is_as_if_it_had_never_been() {
    explore(hiding_unread_work_is_the_session_without_it, &[CONTENT, MOVES], 200000);
}

// ---- logs that are not what they should be ----

fn numbers<'a>(v: &'a mut serde_json::Value, out: &mut Vec<&'a mut serde_json::Value>) {
    match v {
        serde_json::Value::Number(_) => out.push(v),
        serde_json::Value::Array(a) => a.iter_mut().for_each(|x| numbers(x, out)),
        serde_json::Value::Object(o) => o.values_mut().for_each(|x| numbers(x, out)),
        _ => {}
    }
}

/// Everything a daemon would ask of a log it has just loaded.
fn interrogate(e: &mut Engine) {
    let head = e.head();
    for at in [
        At::merged(head),
        At::merged(head / 2),
        At::branch("a", head),
        At::set((1..=head).step_by(2), head),
    ] {
        for p in e.files(&at).into_keys() {
            e.render(&at, &p);
            e.blame(&at, &p);
        }
        e.clashes(&at);
        for id in 1..=head {
            let _ = e.status(&at, id);
        }
    }
    for id in 1..=head {
        let _ = (e.as_written(id), e.dependencies(id), e.dependents(id));
    }
    e.changed(&View::Merged, 0, head);
    e.would_hide(&Target::Branch("a".into()));
    let by = Actor { author: "z".into(), role: Role::Agent, branch: "z".into() };
    let at = At::merged(head);
    let _ = e.write(&by, "f", b"fresh\n2", Some(&at));
    let _ = e.rename(&by, "f", "g", Some(&at));
    let _ = e.hide("z", Target::Branch("a".into()));
    let _ = e.unhide("z", Target::Branch("a".into()));
    e.clashes(&At::merged(e.head()));
}

/// Damages a log in one or two places. Replaying it may be refused but must not panic.
fn damaged_logs_do_not_panic(case: &Case, old: bool) -> Result<(), String> {
    let w = run(case);
    let seed = case.1.len() as u64 * 1000 + w.e.head();
    let good = serde_json::to_value(w.e.log()).unwrap();
    for k in 0..12 {
        let mut r = Rng::new(seed * 131 + k);
        let mut json = good.clone();
        let mut what = String::new();
        if old {
            // As an engine from before the evidence was recorded would have left it.
            for ev in json.as_array_mut().unwrap() {
                for op in
                    ev.pointer_mut("/Edit/ops").and_then(|o| o.as_array_mut()).into_iter().flatten()
                {
                    for k in ["context", "same", "restores"] {
                        op.as_object_mut().unwrap().remove(k);
                    }
                }
            }
        }
        match r.below(4) {
            0 => {
                let a = json.as_array_mut().unwrap();
                if a.len() > 1 {
                    let i = r.below(a.len());
                    a.remove(i);
                    what = format!("event {} missing", i + 1);
                }
            }
            1 => {
                let a = json.as_array_mut().unwrap();
                if a.len() > 1 {
                    let i = r.below(a.len() - 1);
                    a.swap(i, i + 1);
                    what = format!("events {} and {} swapped", i + 1, i + 2);
                }
            }
            _ => {
                let mut all = Vec::new();
                numbers(&mut json, &mut all);
                if !all.is_empty() {
                    let i = r.below(all.len());
                    let old = all[i].clone();
                    let new = [0u64, 1, 2, 3, 7, 4_000_000_000][r.below(6)];
                    *all[i] = new.into();
                    what = format!("number {i} was {old}, is {new}");
                }
            }
        }
        let Ok(log) = serde_json::from_value::<Vec<Event>>(json) else { continue };
        let base = w.base.clone();
        let text = format!("{log:?}");
        let result = catch_unwind(AssertUnwindSafe(|| {
            if let Ok(mut e) = Engine::replay(base, log) {
                interrogate(&mut e);
            }
        }));
        if let Err(p) = result {
            let s = p
                .downcast_ref::<String>()
                .cloned()
                .or_else(|| p.downcast_ref::<&str>().map(|s| s.to_string()));
            return Err(format!("{what}: PANIC {}\n{text}", s.unwrap_or_default()));
        }
    }
    Ok(())
}
#[test]
fn damaged_logs_are_refused_or_load() {
    explore(|c| damaged_logs_do_not_panic(c, false), &[CONTENT, MOVES], 500);
}
#[test]
fn damaged_old_logs_are_refused_or_load() {
    explore(|c| damaged_logs_do_not_panic(c, true), &[CONTENT, MOVES], 2000);
}
