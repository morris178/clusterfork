//! Every author writes whole functions and whole blocks, so every buffer is balanced. How often is
//! merged not, and how often without a clash to say so? And does the audit notice?
mod audit;
use cfork_core::*;

struct Rng(u64);
impl Rng {
    fn below(&mut self, n: usize) -> usize {
        self.0 ^= self.0 << 13;
        self.0 ^= self.0 >> 7;
        self.0 ^= self.0 << 17;
        (self.0.wrapping_mul(0x2545_f491_4f6c_dd1d) >> 20) as usize % n
    }
}

fn balanced(text: &str) -> bool {
    let mut depth = 0;
    for l in text.lines() {
        let l = l.trim();
        if depth == 0 && !l.is_empty() && !l.starts_with("fn ") {
            return false; // a statement outside any function
        }
        if l == "}" {
            depth -= 1;
        }
        if l.starts_with("fn ") && depth != 0 {
            return false;
        }
        if l.ends_with('{') {
            depth += 1;
        }
    }
    depth == 0
}

fn block(r: &mut Rng, n: &mut usize) -> Vec<String> {
    *n += 1;
    match r.below(3) {
        0 => vec!["    if ready() {".into(), format!("        step{n}();"), "    }".into()],
        1 => vec!["    if err {".into(), "        return;".into(), "    }".into()],
        _ => vec![format!("    step{n}();")],
    }
}
fn function(r: &mut Rng, n: &mut usize) -> Vec<String> {
    *n += 1;
    let mut f = vec![format!("fn f{n}() {{")];
    for _ in 0..1 + r.below(3) {
        f.extend(block(r, n));
    }
    f.extend(["}".into(), "".into()]);
    f
}
/// Top-level functions, as ranges of lines, each with the empty line after it.
fn functions(t: &[String]) -> Vec<(usize, usize)> {
    let mut out = Vec::new();
    let mut start = None;
    for (i, l) in t.iter().enumerate() {
        if l.starts_with("fn ") {
            start = Some(i);
        }
        if l == "}"
            && let Some(s) = start.take()
        {
            out.push((s, (i + 2).min(t.len())));
        }
    }
    out
}

fn change(t: &mut Vec<String>, r: &mut Rng, n: &mut usize) {
    let fs = functions(t);
    if fs.is_empty() {
        t.splice(0..0, function(r, n));
        return;
    }
    let (a, b) = fs[r.below(fs.len())];
    // Statements of that function at its top level.
    let mut units = Vec::new();
    let mut i = a + 1;
    while i < b && t[i] != "}" {
        let end = if t[i].ends_with('{') {
            (i..b).find(|&j| t[j] == "    }").map_or(i + 1, |j| j + 1)
        } else {
            i + 1
        };
        units.push((i, end));
        i = end;
    }
    match r.below(12) {
        0..2 => drop(t.splice(a..a, function(r, n))),
        2..4 => drop(t.drain(a..b)),
        4 => {
            let f: Vec<_> = t.drain(a..b).collect();
            let fs = functions(t);
            let to = if fs.is_empty() { 0 } else { fs[r.below(fs.len())].0 };
            t.splice(to..to, f);
        }
        5 => drop(t.splice(a..b, function(r, n))),
        6..9 => {
            let at = if units.is_empty() { a + 1 } else { units[r.below(units.len())].0 };
            t.splice(at..at, block(r, n));
        }
        9..11 if units.len() > 1 => {
            let (x, y) = units[r.below(units.len())];
            t.drain(x..y);
        }
        _ if !units.is_empty() => {
            let (x, y) = units[r.below(units.len())];
            t.splice(x..y, block(r, n));
        }
        _ => {}
    }
}

#[derive(Default, Debug)]
struct Count {
    writes: usize,
    silent: usize,
    reported: usize,
    hides: usize,
    hide_silent: usize,
    hide_reported: usize,
    sessions: usize,
    sessions_silent: usize,
    silent_and_audited: usize,
    hide_silent_and_audited: usize,
    hide_fine_but_audited: usize,
}

fn session(
    seed: u64,
    agents: usize,
    writes: usize,
    stale: usize,
    c: &mut Count,
    shown: &mut usize,
) {
    let mut r = Rng(seed.wrapping_mul(0x9e37_79b9_7f4a_7c15) | 1);
    let mut n = 0;
    let base: Vec<String> = (0..6).flat_map(|_| function(&mut r, &mut n)).collect();
    let mut e = Engine::new([("f".to_string(), base.join("\n").into_bytes())]);
    c.sessions += 1;
    let get =
        |e: &Engine, at: &At| String::from_utf8(e.render(at, "f").unwrap_or_default()).unwrap();
    for _ in 0..writes {
        let who = format!("agent{}", r.below(agents));
        let by = Actor { author: who.clone(), role: Role::Agent, branch: who };
        let back = if r.below(100) < stale { r.below(6) as u64 } else { 0 };
        let at = At::merged(e.head().saturating_sub(back));
        let mut t: Vec<String> = get(&e, &at).split('\n').map(String::from).collect();
        change(&mut t, &mut r, &mut n);
        if !balanced(&t.join("\n")) {
            return; // a merge nested one block in another, which `change` does not understand
        }
        let before = get(&e, &At::merged(e.head()));
        let w = e.write(&by, "f", t.join("\n").as_bytes(), Some(&at)).unwrap();
        c.writes += 1;
        let now = At::merged(e.head());
        if !balanced(&get(&e, &now)) {
            if w.clashes.is_empty() {
                c.silent += 1;
                c.silent_and_audited += !audit::merged(&e).is_empty() as usize;
                c.sessions_silent += 1;
                if *shown > 0 {
                    *shown -= 1;
                    println!(
                        "--- before\n{before}\n--- the author wrote (from {back} events ago)\n{}\n--- merged, no clash\n{}",
                        t.join("\n"),
                        get(&e, &now)
                    );
                }
            } else {
                c.reported += 1;
            }
            return; // whoever reads merged now works on broken code; count sessions once
        }
        for a in 0..agents {
            let target = Target::Branch(format!("agent{a}"));
            let mut other =
                Engine::replay([("f".to_string(), base.join("\n").into_bytes())], e.log().to_vec())
                    .unwrap();
            let open = other.clashes(&now).len();
            other.hide("hum", target).unwrap();
            c.hides += 1;
            let now = At::merged(other.head());
            let found = !audit::returned(&other, e.head()).is_empty() as usize;
            if balanced(&get(&other, &now)) {
                c.hide_fine_but_audited += found;
            } else if other.clashes(&now).len() <= open {
                c.hide_silent += 1;
                c.hide_silent_and_audited += found;
            } else {
                c.hide_reported += 1
            }
        }
    }
}

#[test]
#[ignore = "measures"]
fn how_often_is_merged_unbalanced() {
    let mut shown = std::env::var("SHOW").map_or(0, |s| s.parse().unwrap());
    let sessions = std::env::var("SESSIONS").map_or(2000, |s| s.parse().unwrap());
    for (agents, stale) in [(1, 0), (3, 0), (3, 30), (4, 60)] {
        let mut c = Count::default();
        for seed in 1..=sessions {
            session(seed, agents, 25, stale, &mut c, &mut shown);
        }
        println!("{agents} agents, {stale}% of writes from a copy up to 5 events old: {c:?}");
    }
}
