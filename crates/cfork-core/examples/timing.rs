//! Timings on synthetic logs: `cargo run --release --example timing`.

use cfork_core::*;
use std::time::{Duration, Instant};

/// Small deterministic generator; quality does not matter here.
struct Rng(u64);
impl Rng {
    fn below(&mut self, n: usize) -> usize {
        self.0 ^= self.0 << 13;
        self.0 ^= self.0 >> 7;
        self.0 ^= self.0 << 17;
        (self.0 % n as u64) as usize
    }
}

fn path(i: usize) -> String {
    format!("src/dir{}/file{i}.rs", i % 17)
}

fn agent(n: usize) -> Actor {
    let name = format!("agent{n}");
    Actor { author: name.clone(), role: Role::Agent, branch: name }
}

/// Changes 1 to 3 places in the file the agent read, up to `stale` events ago.
fn one_edit(e: &mut Engine, rng: &mut Rng, files: usize, stale: usize) -> (String, bool) {
    let path = path(rng.below(files));
    let at = At::merged(e.head().saturating_sub(rng.below(stale + 1) as u64));
    let mut lines: Vec<String> = String::from_utf8(e.render(&at, &path).unwrap())
        .unwrap()
        .split('\n')
        .map(String::from)
        .collect();
    for _ in 0..1 + rng.below(3) {
        let at = rng.below(lines.len() - 1);
        match rng.below(5) {
            0 | 1 => lines[at] = format!("    let changed = {};", rng.below(1 << 30)),
            2 | 3 => lines.insert(at, format!("    let added = {};", rng.below(1 << 30))),
            _ => drop(lines.remove(at)),
        }
    }
    let who = agent(rng.below(8));
    let w = e.write(&who, &path, lines.join("\n").as_bytes(), Some(&at)).unwrap();
    (path, !w.clashes.is_empty())
}

fn percentile(times: &mut [Duration], p: usize) -> Duration {
    times.sort();
    times[(times.len() - 1) * p / 100]
}

fn run(edits: usize, files: usize, lines: usize) {
    let mut rng = Rng(0x9e3779b97f4a7c15);
    let text =
        |i: usize| (0..lines).map(|l| format!("    line {l} of file {i}\n")).collect::<String>();
    let base: Vec<_> = (0..files).map(|i| (path(i), text(i).into_bytes())).collect();
    let mut e = Engine::new(base.clone());
    let start = Instant::now();
    let mut clashed = 0;
    for _ in 0..edits {
        clashed += usize::from(one_edit(&mut e, &mut rng, files, 200).1);
    }
    let built = start.elapsed();

    // With the log full: append one edit, then render its file in merged.
    let (mut append, mut render, mut changed) = (Vec::new(), Vec::new(), Vec::new());
    for _ in 0..200 {
        let path = path(rng.below(files));
        let at = At::merged(e.head());
        let mut content = e.render(&at, &path).unwrap();
        let end = content.iter().rposition(|&b| b == b'\n').unwrap_or(0);
        content.splice(end..end, format!("\n    let x = {};", rng.below(1 << 30)).into_bytes());
        let t = Instant::now();
        e.write(&agent(0), &path, &content, Some(&at)).unwrap();
        append.push(t.elapsed());
        let t = Instant::now();
        let now = e.render(&At::merged(e.head()), &path).unwrap();
        render.push(t.elapsed());
        assert_eq!(now, content);
        let t = Instant::now();
        assert_eq!(e.changed(&View::Merged, at.pos, e.head()), [path]);
        changed.push(t.elapsed());
    }
    let t = Instant::now();
    let open = e.clashes(&At::merged(e.head())).len();
    let clashes = t.elapsed();
    let t = Instant::now();
    e.would_hide(&Target::Branch("agent3".into()));
    let hide = t.elapsed();
    let log = e.log().to_vec();
    let t = Instant::now();
    Engine::replay(base, log).unwrap();
    let replay = t.elapsed();
    println!(
        "{edits:>6} edits {files:>5} files {lines:>5} lines | append p50 {:>7.1?} p95 {:>7.1?} | \
         render p50 {:>7.1?} p95 {:>7.1?} | changed {:>7.1?} | all clashes {clashes:>7.1?} ({open}) | \
         hide preview {hide:>7.1?} | replay {replay:>7.1?} | build {built:>7.1?}, {}% clashed",
        percentile(&mut append, 50),
        percentile(&mut append, 95),
        percentile(&mut render, 50),
        percentile(&mut render, 95),
        percentile(&mut changed, 50),
        clashed * 100 / edits,
    );
}

/// Every view has to settle who holds each disputed path, so these slow down all of them.
fn disputed_paths(n: usize) {
    let mut e = Engine::new([("f".to_string(), b"a\n".to_vec())]);
    for i in 0..n {
        for who in 0..2 {
            let content = format!("{who}\n");
            e.write(&agent(who), &path(i), content.as_bytes(), Some(&At::merged(0))).unwrap();
        }
    }
    let mut append = |path: &str| {
        let mut times = Vec::new();
        for i in 0..50 {
            let (at, t) = (At::merged(e.head()), Instant::now());
            e.write(&agent(0), path, format!("{i}\n").as_bytes(), Some(&at)).unwrap();
            times.push(t.elapsed());
        }
        percentile(&mut times, 50)
    };
    println!(
        "{n:>6} paths created twice | append to another file p50 {:.1?}, to one of them {:.1?}",
        append("f"),
        append(&path(0)),
    );
}

fn main() {
    println!("the case asked for:");
    run(10_000, 200, 300);
    println!("more files:");
    run(10_000, 10_000, 300);
    println!("the same log on fewer, hotter files:");
    run(10_000, 20, 300);
    println!("one file, growing log:");
    for edits in [300, 1_000, 3_000] {
        run(edits, 1, 300);
    }
    println!("disputed paths:");
    for n in [10, 100, 300] {
        disputed_paths(n);
    }
}
