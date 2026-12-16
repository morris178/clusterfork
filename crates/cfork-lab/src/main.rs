//! Checks cfork against a closer look at the same code. Goes through the commits of any repository
//! as if each file in one were the work of another agent, and compares what both say.
//!
//! This is for working on cfork. Nothing here is in a release, and cfork uses none of it.

// What cfork itself asks, from the very files that it is built of.
#[allow(dead_code)]
#[path = "../../cfork/src/code.rs"]
mod code;
#[allow(dead_code)]
#[path = "../../cfork/src/follow.rs"]
mod follow;
#[allow(dead_code)]
#[path = "../../cfork/src/found.rs"]
mod found;
#[allow(dead_code)]
#[path = "../../cfork/src/imports.rs"]
mod imports;
#[allow(dead_code)]
#[path = "../../cfork/src/kinds.rs"]
mod kinds;
#[allow(dead_code)]
#[path = "../../cfork/src/names.rs"]
mod names;
#[allow(dead_code)]
#[path = "../../cfork/src/uses.rs"]
mod uses;
#[allow(dead_code)]
#[path = "../../cfork/src/util.rs"]
mod util;

// Not all of it is asked.
#[allow(dead_code)]
mod deep;
mod history;

use anyhow::{Result, bail};
use cfork_core::FileId;
use deep::changed::{Side, misfits};
use history::{Change, History};
use std::collections::{BTreeMap, BTreeSet};
use std::rc::Rc;

const HELP: &str = "\
cargo run --release -p cfork-lab -- needs <repository> [commits]
    Which files of a commit its others need: cfork's answer, and that of a closer look.
cargo run --release -p cfork-lab -- fits <repository> [commits]
    Places that a change of one file breaks elsewhere. cfork doesn't look for them, so this says
    what only a check finds.
With --show, each difference and each place.";

/// Larger commits are mostly moves and formatting.
const MOST: usize = 40;

fn main() -> Result<()> {
    let mut args: Vec<String> = std::env::args().skip(1).collect();
    let show = args.iter().position(|a| a == "--show").map(|n| args.remove(n)).is_some();
    let (what, repo, count) = match &args[..] {
        [what, repo] => (what, repo, 300),
        [what, repo, count] => (what, repo, count.parse()?),
        _ => bail!("{HELP}"),
    };
    let history = History::new(repo)?;
    let commits = history.commits(count)?;
    match &what[..] {
        "needs" => needs(&history, &commits, show),
        "fits" => fits(&history, &commits, show),
        _ => bail!("{HELP}"),
    }
}

/// What one file needs of the others: for sure, and perhaps.
type Answer = BTreeMap<String, (bool, BTreeSet<String>)>;

macro_rules! ask {
    ($follow:path, $found:path, $asked:path, $change:expr, $history:expr) => {{
        use $follow as follow;
        use $found as found;
        let (change, history): (&Change, &History) = ($change, $history);
        let read = |path: &str| history.text(change.after.get(path)?);
        let files: BTreeMap<String, FileId> = history::numbered(&change.after);
        let project = follow::Project::new(files, Box::new(read));
        let mut out: Vec<(String, Answer)> = Vec::new();
        for (path, new) in &change.files {
            let Some(text) = read(path) else { continue };
            let mut own = change.before.clone();
            own.insert(path.clone(), change.after[path].clone());
            let own_files = history::numbered(&own);
            let own_text = |path: &str| history.text(own.get(path)?);
            let theirs = found::Theirs::new(change.lines_without(history, path));
            let none = BTreeSet::new();
            let mut have = found::Have::new(&own_files, &own_text, &project, &theirs, &none);
            let Some(asked) = $asked(&project, path, &text, new) else { continue };
            let mut answer = Answer::new();
            for hit in have.answer(path, &asked).into_iter().filter(|h| h.must) {
                let one = answer.entry(theirs.lines[hit.line].path.clone()).or_default();
                one.0 |= hit.sure;
                one.1.extend(Some(hit.name).filter(|n| !n.is_empty()));
            }
            out.push((path.clone(), answer));
        }
        out
    }};
}

#[derive(Default)]
struct Count {
    both: usize,
    /// cfork is sure, and the closer look finds nothing.
    only_cfork: usize,
    /// The closer look is sure, and cfork finds nothing.
    only_lab: usize,
    /// The closer look is sure, and cfork only says "perhaps".
    unsure: usize,
    /// cfork says "perhaps", and the closer look finds nothing.
    perhaps: usize,
}

fn needs(history: &History, commits: &[String], show: bool) -> Result<()> {
    let mut all: BTreeMap<String, Count> = BTreeMap::new();
    for commit in commits {
        let Some(change) = history.change(commit)?.filter(|c| (2..=MOST).contains(&c.files.len()))
        else {
            continue;
        };
        let cfork = ask!(crate::follow, crate::found, uses::asked, &change, history);
        let lab = ask!(deep::follow, deep::found, deep::uses::asked, &change, history);
        for ((path, cfork), (_, lab)) in cfork.iter().zip(&lab) {
            let count = all.entry(history::ending(path).into()).or_default();
            for file in cfork.keys().chain(lab.keys()).collect::<BTreeSet<_>>() {
                let what = match (cfork.get(file), lab.get(file)) {
                    (Some((true, _)), Some(_)) => {
                        count.both += 1;
                        continue;
                    }
                    (Some((true, _)), None) => {
                        count.only_cfork += 1;
                        "only cfork"
                    }
                    (None, Some((true, _))) => {
                        count.only_lab += 1;
                        "only the lab"
                    }
                    (Some((false, _)), Some((true, _))) => {
                        count.unsure += 1;
                        "cfork unsure"
                    }
                    (Some((false, _)), None) => {
                        count.perhaps += 1;
                        "cfork perhaps"
                    }
                    _ => continue,
                };
                if show {
                    let names = cfork.get(file).or(lab.get(file)).map(|a| &a.1);
                    let names: Vec<&str> =
                        names.into_iter().flatten().take(4).map(String::as_str).collect();
                    println!("{:.8} {what}: {path} needs {file} ({})", commit, names.join(", "));
                }
            }
        }
    }
    println!(
        "{:<6} {:>7} {:>11} {:>13} {:>13} {:>14}",
        "", "both", "only cfork", "only the lab", "cfork unsure", "cfork perhaps"
    );
    for (ending, c) in all {
        println!(
            "{ending:<6} {:>7} {:>11} {:>13} {:>13} {:>14}",
            c.both, c.only_cfork, c.only_lab, c.unsure, c.perhaps
        );
    }
    Ok(())
}

fn fits(history: &History, commits: &[String], show: bool) -> Result<()> {
    // By how sure it is: those in a file that the commit changed as well, and the others.
    let mut all = [(0, 0); 2];
    for commit in commits {
        let Some(change) = history.change(commit)?.filter(|c| c.files.len() <= MOST) else {
            continue;
        };
        for path in change.files.keys() {
            let mut own = change.before.clone();
            own.insert(path.clone(), change.after[path].clone());
            let side = |of: BTreeMap<String, String>| {
                let files = history::numbered(&of);
                Side { files, read: Rc::new(move |path| history.text(of.get(path)?)) }
            };
            let paths = BTreeSet::from([path.clone()]);
            for one in misfits(side(change.before.clone()), side(own), paths) {
                if one.path == *path {
                    continue;
                }
                let fitted = change.after.get(&one.path) != change.before.get(&one.path);
                let count = &mut all[usize::from(!one.sure)];
                *(if fitted { &mut count.0 } else { &mut count.1 }) += 1;
                if show {
                    println!(
                        "{commit:.8} {path} breaks {}:{} `{}`: {}{}{}",
                        one.path,
                        one.line,
                        one.name,
                        one.why,
                        if one.sure { "" } else { ", perhaps" },
                        if fitted { "" } else { ", and the commit left it" },
                    );
                }
            }
        }
    }
    for (what, (fitted, left)) in ["certain", "perhaps"].iter().zip(all) {
        println!("{what}: {fitted} in files the same commit changed, {left} in others");
    }
    Ok(())
}
