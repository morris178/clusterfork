//! Ordinary input in quantity, and logs that are not what they should be.
use cfork_core::*;
use std::time::Instant;

fn by(n: usize) -> Actor {
    let name = format!("agent{n}");
    Actor { author: name.clone(), role: Role::Agent, branch: name }
}
fn now(e: &Engine) -> At {
    At::merged(e.head())
}
fn source(lines: usize) -> Vec<u8> {
    (0..lines).map(|i| format!("    line {i};\n")).collect::<String>().into_bytes()
}
fn replace_line(text: &[u8], n: usize, with: &str) -> Vec<u8> {
    let s = String::from_utf8(text.to_vec()).unwrap();
    let mut l: Vec<&str> = s.split('\n').collect();
    let n = n % l.len();
    l[n] = with;
    l.join("\n").into_bytes()
}

#[test]
#[ignore = "measures"]
fn m1_one_file_many_fresh_edits() {
    for lines in [300, 2000] {
        let mut e = Engine::new([("f".to_string(), source(lines))]);
        let mut t = Instant::now();
        for i in 1..=10_000usize {
            let at = now(&e);
            let text = e.render(&at, "f").unwrap();
            let text = replace_line(&text, i * 7919, &format!("    edit {i};"));
            e.write(&by(i % 5), "f", &text, Some(&at)).unwrap();
            if [1000, 2000, 5000, 10000].contains(&i) {
                println!("{lines} lines, {i} edits: last batch {:?}", t.elapsed());
                let s = Instant::now();
                for _ in 0..20 {
                    let at = now(&e);
                    let text = e.render(&at, "f").unwrap();
                    e.write(
                        &by(9),
                        "f",
                        &replace_line(&text, i, &format!("x{:?}", s.elapsed())),
                        Some(&at),
                    )
                    .unwrap();
                }
                let w = s.elapsed() / 20;
                let s = Instant::now();
                e.clashes(&now(&e));
                let c = s.elapsed();
                println!(
                    "    read+write {w:?}, clashes {c:?}, log JSON {} kB",
                    serde_json::to_vec(e.log()).unwrap().len() / 1024
                );
                t = Instant::now();
            }
            if t.elapsed().as_secs() > 100 {
                println!("{lines} lines: gave up at {i}");
                break;
            }
        }
    }
}

#[test]
#[ignore = "measures"]
fn m2_repeated_hide_and_unhide() {
    for (files, edits) in [(1, 300), (50, 2000)] {
        let base = (0..files).map(|i| (format!("f{i}"), source(200)));
        let mut e = Engine::new(base);
        for i in 0..edits {
            let (at, p) = (now(&e), format!("f{}", i % files));
            let text = replace_line(&e.render(&at, &p).unwrap(), i * 31, &format!("    edit {i};"));
            e.write(&by(i % 5), &p, &text, Some(&at)).unwrap();
        }
        for n in [0usize, 1, 10, 50, 100, 200, 400] {
            while e.log().iter().filter(|x| matches!(x, Event::Unhide { .. })).count() < n {
                e.hide("hum", Target::Branch("agent3".into())).unwrap();
                e.unhide("hum", Target::Branch("agent3".into())).unwrap();
            }
            let (at, s) = (now(&e), Instant::now());
            let text = e.render(&at, "f0").unwrap();
            let r = s.elapsed();
            let s = Instant::now();
            e.write(&by(1), "f0", &replace_line(&text, n, &format!("    after {n};")), Some(&at))
                .unwrap();
            println!(
                "{files} files, {edits} edits, {n} hide+unhide pairs: render {r:?}, write {:?}",
                s.elapsed()
            );
        }
    }
}

#[test]
#[ignore = "measures"]
fn m3_files_created_twice() {
    for n in [100, 400, 1000] {
        let mut e = Engine::new([("f".to_string(), b"a\n".to_vec())]);
        let s = Instant::now();
        for i in 0..n {
            for who in 0..2 {
                e.write(
                    &by(who),
                    &format!("out/{i}.js"),
                    format!("{who}\n").as_bytes(),
                    Some(&At::merged(0)),
                )
                .unwrap();
            }
        }
        let built = s.elapsed();
        let (at, s) = (now(&e), Instant::now());
        e.write(&by(0), "f", b"b\n", Some(&at)).unwrap();
        println!(
            "{n} generated files written by two agents: built in {built:?}, then one write elsewhere {:?}",
            s.elapsed()
        );
    }
}

#[test]
#[ignore = "measures"]
fn m4_big_rewrites() {
    let mut e = Engine::new([("f".to_string(), source(20_000))]);
    for i in 0..30usize {
        let at = now(&e);
        let text = String::from_utf8(e.render(&at, "f").unwrap()).unwrap();
        // a formatter that touches every line
        let text = if i % 2 == 0 { text.replace("    ", "\t") } else { text.replace('\t', "    ") };
        let s = Instant::now();
        e.write(&by(i % 3), "f", text.as_bytes(), Some(&at)).unwrap();
        if i % 10 == 9 {
            println!(
                "formatter pass {i} over 20000 lines: {:?}, log {} MB",
                s.elapsed(),
                serde_json::to_vec(e.log()).unwrap().len() >> 20
            );
        }
    }
    // unrelated contents: the diff's worst case
    for n in [2000, 5000, 10000] {
        let text =
            |k: usize| (0..n).map(|i| format!("{}\n", i * 7919 % (n / 3) + k)).collect::<String>();
        let mut e = Engine::new([("g".to_string(), text(0).into_bytes())]);
        let s = Instant::now();
        e.write(&by(0), "g", text(n / 7).as_bytes(), Some(&At::merged(0))).unwrap();
        println!("{n} unrelated lines: {:?}", s.elapsed());
    }
}

#[test]
#[ignore = "measures"]
fn m5_own_copy_without_rereading() {
    // An agent that never reads again: `next` grows by one edit per write.
    let mut e = Engine::new([("f".to_string(), source(300))]);
    let mut at = At::merged(0);
    let mut t = Instant::now();
    for i in 1..=2000usize {
        let text = replace_line(&e.render(&at, "f").unwrap(), i * 7919, &format!("    edit {i};"));
        at = e.write(&by(0), "f", &text, Some(&at)).unwrap().next;
        if [250, 500, 1000, 2000].contains(&i) {
            println!(
                "{i} writes from one read: {:?} since last, plus has {}, log {} kB",
                t.elapsed(),
                at.plus.len(),
                serde_json::to_vec(e.log()).unwrap().len() >> 10
            );
            t = Instant::now();
        }
        if t.elapsed().as_secs() > 100 {
            println!("gave up at {i}");
            break;
        }
    }
}
