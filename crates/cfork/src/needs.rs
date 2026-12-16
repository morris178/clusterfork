//! What somebody's work needs of others' without building on their lines, found by names, and
//! whose lines a failed command is about.

use crate::commands::{Reply, say};
use crate::core::{Core, UNATTRIBUTED};
use crate::dev::clean;
use crate::health::location;
use crate::model::is_below;
use crate::names;
use crate::util;
use anyhow::{Context, Result};
use cfork_core::{At, Id, View};
use serde_json::{Value, json};
use std::collections::{BTreeMap, BTreeSet, VecDeque};
use std::io::{Read, Write};
use std::path::Path;
use std::process::{Command, ExitStatus, Stdio};
use std::sync::atomic::{AtomicU64, Ordering::Relaxed};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

/// Of the output of a failed command, how many lines are looked at and how many places told.
const LINES: usize = 10_000;
const PLACES: usize = 40;

/// An uncommitted line and the definition it is, or is a part of.
struct Line {
    path: String,
    edit: Id,
    part_of: Option<String>,
    text: String,
}

/// Work of others by author and file, with the names it is needed for.
pub type Works = BTreeMap<(String, String), BTreeSet<String>>;

#[derive(Default)]
pub struct Needs {
    /// Everything there was, what it needs of finished work, and what that builds on.
    pub all: BTreeSet<Id>,
    pub with: Works,
    /// Not in there, as whoever makes it is still at work.
    pub lacks: Works,
}

impl Core {
    /// The uncommitted lines of files as a view has them.
    fn lines_in(&self, at: &At, paths: &BTreeSet<String>) -> Vec<Line> {
        let mut out = Vec::new();
        for path in paths {
            let Some(text) = self.model.content(at, path).filter(|t| !t.contains(&0)) else {
                continue;
            };
            let mut part_of = None;
            // The definitions around a line, with their depth and whether others can't see inside.
            let mut around: Vec<(usize, bool, String)> = Vec::new();
            for (line, why) in util::lines(&text).into_iter().zip(self.model.blame(at, path)) {
                if line.len() > 2000 {
                    continue;
                }
                let depth = line.iter().take_while(|c| c.is_ascii_whitespace()).count();
                let goes_on = |c: &u8| matches!(c, b'{' | b')' | b']');
                if line.get(depth).is_some_and(|c| !goes_on(c)) {
                    around.retain(|a| a.0 < depth);
                }
                if let Some(name) = names::defines(path, line) {
                    around.push((depth, !has_parts(line), name));
                    // A function within a function is nobody else's.
                    let seen = around.iter().find(|a| a.1).or(around.last());
                    part_of = seen.map(|a| a.2.clone());
                }
                if why.edit == 0 || self.model.landed.contains(&why.edit) {
                    continue;
                }
                let text = String::from_utf8_lossy(line).into_owned();
                let (path, part_of) = (path.clone(), part_of.clone());
                out.push(Line { path, edit: why.edit, part_of, text });
            }
        }
        out
    }

    /// Whether nobody is in the middle of making an edit, as `me` sees it: what an agent wrote
    /// before it started a helper is there for that helper.
    fn is_finished(&self, edit: Id, me: &str) -> bool {
        let Some((e, meta)) = self.model.edit(edit) else { return true };
        let one = [e.by.author.clone()];
        let names = if e.by.author == UNATTRIBUTED { &meta.may[..] } else { &one };
        let before = || {
            let me = self.agents.values().find(|a| a.name == me);
            me.is_some_and(|a| meta.time < a.since)
        };
        !self.agents.values().any(|a| a.busy() && names.contains(&a.name))
            || names.iter().all(|n| is_below(me, n)) && before()
    }

    /// Adds to edits what they need by name of others' finished work. An agent whose work uses a
    /// function that another one has just added could not run it without.
    pub fn needs(&self, own: BTreeSet<Id>, me: &str) -> Needs {
        let open = self.model.branches().filter(|b| !self.model.is_hidden(b));
        let open: BTreeSet<Id> = open.flat_map(|b| self.model.unlanded(b)).collect();
        let paths = |of: &BTreeSet<Id>| of.iter().map(|&e| self.model.path_of_edit(e)).collect();
        let merged = self.model.merged();
        let others: BTreeSet<Id> = open.difference(&own).copied().collect();
        let by: BTreeMap<Id, (String, bool)> =
            others.iter().map(|&e| (e, (self.author_of(e), self.is_finished(e, me)))).collect();
        let mut theirs = self.lines_in(&merged, &paths(&others));
        theirs.retain(|l| others.contains(&l.edit));
        let mut needs = Needs { all: own.clone(), ..Needs::default() };
        let mut lacks: BTreeMap<Id, (String, BTreeSet<String>)> = BTreeMap::new();
        let mut new = own;
        while !new.is_empty() && !theirs.is_empty() {
            let landed = self.model.landed.iter().copied();
            let at = At::set(landed.chain(needs.all.iter().copied()), self.model.pos());
            let mut lines = self.lines_in(&at, &paths(&new));
            lines.retain(|l| new.contains(&l.edit));
            let files = self.model.files(&at);
            let absent: BTreeSet<&str> = theirs.iter().map(|l| &l.path[..]).collect();
            let absent: Vec<&str> =
                absent.into_iter().filter(|p| !files.contains_key(*p)).collect();
            let mut by_path: BTreeMap<&str, Vec<&Line>> = BTreeMap::new();
            for line in &lines {
                by_path.entry(&line.path).or_default().push(line);
            }
            // Whose work in which file.
            let mut wanted: BTreeSet<(&str, &str)> = BTreeSet::new();
            for (path, lines) in by_path {
                let text = self.model.content(&at, path).unwrap_or_default();
                let text = String::from_utf8_lossy(&text);
                let defined = text.lines().filter_map(|l| names::defines(path, l.as_bytes()));
                let defined: BTreeSet<String> = defined.collect();
                let used: BTreeSet<&str> =
                    lines.iter().flat_map(|l| names::used(path, &l.text)).collect();
                // A file that is imported and not there, whatever it defines.
                let lines: Vec<&str> =
                    lines.iter().map(|l| &l.text[..]).filter(|l| is_import(l)).collect();
                let imported: BTreeSet<&str> = absent
                    .iter()
                    .copied()
                    .filter(|p| lines.iter().any(|l| has_name(l, module(p))))
                    .collect();
                let mut reached: BTreeMap<(&str, &str), bool> = BTreeMap::new();
                for their in &theirs {
                    let name = match &their.part_of {
                        Some(n) if used.contains(&n[..]) && !defined.contains(n) => &n[..],
                        _ if imported.contains(&their.path[..]) => "",
                        _ => continue,
                    };
                    let known = reached.entry((&their.path, name));
                    if !*known.or_insert_with(|| reaches(path, &text, &their.path, name)) {
                        continue;
                    }
                    let (author, finished) = &by[&their.edit];
                    let names = if *finished {
                        wanted.insert((author, &their.path));
                        needs.with.entry((author.clone(), their.path.clone())).or_default()
                    } else {
                        let entry = lacks.entry(their.edit);
                        &mut entry.or_insert_with(|| (their.path.clone(), BTreeSet::new())).1
                    };
                    if !name.is_empty() && !names.contains(name) {
                        names.insert(name.into());
                    }
                }
            }
            // All they did there, such as its imports, and how it is made known.
            let along = theirs.iter().filter(|l| {
                let (author, finished) = &by[&l.edit];
                let of = |(a, path): &(&str, &str)| {
                    a == author && (l.path == *path || is_door(&l.path, &l.text, path))
                };
                *finished && wanted.iter().any(of)
            });
            let all = needs.all.iter().copied().chain(along.map(|l| l.edit)).collect();
            let all = self.model.land_set_of(all);
            new = all.difference(&needs.all).copied().collect();
            theirs.retain(|l| !all.contains(&l.edit));
            needs.all = all;
        }
        for (edit, (path, names)) in lacks {
            if !needs.all.contains(&edit) {
                needs.lacks.entry((by[&edit].0.clone(), path)).or_default().extend(names);
            }
        }
        needs
    }

    fn author_of(&self, edit: Id) -> String {
        self.model.edit(edit).map_or_else(String::new, |(e, meta)| match &e.by.author[..] {
            UNATTRIBUTED if !meta.may.is_empty() => meta.may.join(" or "),
            author => author.to_string(),
        })
    }

    // ---- whose a failure is ----

    /// What a command needs to ask about later, when the log has gone on.
    pub fn view_told(&self, at: &At) -> Value {
        json!({ "at": at, "log": self.model.label(1) })
    }

    /// Whose lines these are, in words.
    pub fn whose(&self, args: &Value, me: &str) -> Result<Reply> {
        let places: Vec<(String, usize)> = serde_json::from_value(args["places"].clone())?;
        // Everything was committed since, and a new log counts anew.
        if args["log"] != self.model.label(1) {
            return say("");
        }
        let at: At = serde_json::from_value(args["at"].clone())?;
        let files = self.model.files(&at);
        let has = |e: &Id| match &at.view {
            View::Set(all) => all.contains(e),
            _ => true,
        };
        let shown = self.model.branches().filter(|b| !self.model.is_hidden(b));
        let open: BTreeSet<Id> = shown.flat_map(|b| self.model.unlanded(b)).collect();
        let paths = |of: &mut dyn Iterator<Item = &Id>| {
            of.map(|&e| self.model.path_of_edit(e)).collect::<BTreeSet<_>>()
        };
        let changed = self.lines_in(&at, &paths(&mut open.iter().filter(|e| has(e))));
        let mut absent =
            self.lines_in(&self.model.merged(), &paths(&mut open.iter().filter(|e| !has(e))));
        absent.retain(|l| !has(&l.edit));
        let person = |edit: Id| {
            let found = self.model.edit(edit);
            let mine = found.is_some_and(|(e, meta)| {
                e.by.author == me || e.by.branch == me || meta.may.iter().any(|m| m == me)
            });
            if mine { None } else { Some(self.author_of(edit)) }
        };
        let state = |edit: Id| match self.is_finished(edit, me) {
            true => "",
            false => ", who is still at work",
        };
        // In the order in which the command named them.
        let mut groups: Vec<(String, Vec<String>)> = Vec::new();
        let (mut waits, mut concerned) = (false, false);
        for (path, line) in places {
            let Some(number) = line.checked_sub(1).filter(|_| files.contains_key(&path)) else {
                continue;
            };
            let blame = self.model.blame(&at, &path);
            let text = self.model.content(&at, &path).unwrap_or_default();
            let (Some(why), Some(code)) =
                (blame.get(number), util::lines(&text).get(number).copied())
            else {
                continue;
            };
            let open = why.edit != 0 && !self.model.landed.contains(&why.edit);
            let owner = open.then(|| person(why.edit));
            let (whole, code) = (String::from_utf8_lossy(&text), String::from_utf8_lossy(code));
            let used: BTreeSet<&str> = names::used(&path, &code).collect();
            let named = |lines: &[Line], also: &dyn Fn(&Line) -> bool| {
                lines.iter().find_map(|l| {
                    let name = l.part_of.as_ref().filter(|n| used.contains(&n[..]))?;
                    (also(l) && reaches(&path, &whole, &l.path, name))
                        .then(|| (name.clone(), l.path.clone(), l.edit))
                })
            };
            let lacks = named(&absent, &|l| !changed.iter().any(|c| c.part_of == l.part_of));
            let uses = named(&changed, &|l| owner.as_ref() != Some(&person(l.edit)));
            let mut what = match &owner {
                None => "committed before".to_string(),
                Some(None) => "yours".into(),
                Some(Some(name)) => format!("by {name}{}", state(why.edit)),
            };
            if let Some((name, at, edit)) = lacks {
                let who = person(edit).unwrap_or_else(|| "you".into());
                let unfinished = !self.is_finished(edit, me);
                what.push_str(&if unfinished {
                    format!(", but uses `{name}`, which {who} is still working on ({at})")
                } else {
                    format!(", but uses `{name}` of {who}, which is not in here ({at})")
                });
                waits |= unfinished;
            } else if let Some((name, at, edit)) = uses {
                let who = person(edit);
                concerned |= who.is_none() || owner == Some(None);
                let who = who.unwrap_or_else(|| "you".into());
                what.push_str(&format!(", but uses `{name}`, which {who} changed ({at})"));
            } else {
                match &owner {
                    Some(Some(_)) => waits |= !self.is_finished(why.edit, me),
                    _ => concerned = true,
                }
            }
            let place = format!("{path}:{line}");
            match groups.iter_mut().find(|g| g.0 == what) {
                Some(group) => group.1.push(place),
                None => groups.push((what, vec![place])),
            }
        }
        if groups.is_empty() {
            return say("");
        }
        let mut out = "whose lines these are:".to_string();
        for (what, places) in groups {
            let more = match places.len().saturating_sub(6) {
                0 => String::new(),
                n => format!(" and {n} more"),
            };
            let places = places[..places.len().min(6)].join(", ");
            out.push_str(&format!("\n  {places}{more}: {what}"));
        }
        if waits && !concerned {
            out.push_str("\nNothing for you to do there: it is not finished yet.");
        }
        say(out)
    }
}

/// Works in words: "src/a.ts of shop (`total`)".
pub fn told(works: &Works) -> String {
    let one = |((author, path), names): (&(String, String), &BTreeSet<String>)| {
        let names: Vec<String> = names.iter().take(3).map(|n| format!("`{n}`")).collect();
        let names =
            if names.is_empty() { names.join("") } else { format!(" ({})", names.join(", ")) };
        format!("{path} of {author}{names}")
    };
    let all: Vec<String> = works.iter().take(6).map(one).collect();
    let more = match works.len().saturating_sub(6) {
        0 => String::new(),
        n => format!(" and {n} more"),
    };
    format!("{}{more}", all.join(", "))
}

/// The name a file is imported by. "cart/index.ts" is "cart".
fn module(path: &str) -> &str {
    let (dir, file) = path.rsplit_once('/').unwrap_or(("", path));
    let name = file.split('.').next().unwrap_or(file);
    if is_generic(name) { dir.rsplit('/').next().unwrap_or(dir) } else { name }
}

fn is_generic(name: &str) -> bool {
    matches!(name, "index" | "mod" | "lib" | "main" | "__init__")
}

/// Whether a text has this name, and not only as a part of another one.
fn has_name(text: &str, name: &str) -> bool {
    let inside = |c: char| c.is_alphanumeric() || c == '_';
    !name.is_empty()
        && text.match_indices(name).any(|(i, _)| {
            !text[..i].ends_with(inside) && !text[i + name.len()..].starts_with(inside)
        })
}

/// Whether a line brings something in from a file.
fn is_import(line: &str) -> bool {
    let start = line.trim_start().trim_start_matches("pub ");
    let words = ["import ", "from ", "use ", "mod ", "#include ", "require", "@import "];
    let has = [" from ", "import(", "require("].iter().any(|w| line.contains(w));
    has || words.iter().any(|w| start.starts_with(w))
}

/// Whether a line of a file that stands for its directory passes on what another one there has:
/// `export * from "./total"` in an index.
fn is_door(path: &str, line: &str, to: &str) -> bool {
    let (dir, file) = path.rsplit_once('/').unwrap_or(("", path));
    if !is_generic(file.split('.').next().unwrap_or(file)) {
        return false;
    }
    let around = to.strip_prefix(dir).is_some_and(|rest| dir.is_empty() || rest.starts_with('/'));
    around && path != to && has_name(line, module(to))
}

/// Whether a line defines something whose parts others can use, such as the methods of a class.
fn has_parts(line: &[u8]) -> bool {
    let line = String::from_utf8_lossy(line);
    ["class", "struct", "trait", "interface", "enum", "mod", "module"]
        .iter()
        .any(|w| line.split_whitespace().take(4).any(|l| l == *w))
}

/// Whether a text takes a name from a directory, whose index passes it on:
/// `import { total } from "./cart"`, `from cart import total`, `cart.total()`.
fn takes_from(text: &str, dir: &str, name: &str) -> bool {
    let inside = |c: char| c.is_alphanumeric() || c == '_';
    !dir.is_empty()
        && text.match_indices(dir).any(|(i, _)| {
            let rest = &text[i + dir.len()..];
            let part = ["::", ".", "/"].iter().find_map(|s| rest.strip_prefix(s));
            let part = part.map(|p| p.trim_start_matches('{'));
            let this =
                part.and_then(|p| p.strip_prefix(name)).is_some_and(|r| !r.starts_with(inside));
            let list = rest
                .strip_prefix("::{")
                .is_some_and(|r| has_name(r.split('}').next().unwrap_or(r), name));
            !text[..i].ends_with(inside)
                && (this
                    || list
                    || rest.starts_with(['"', '\'', '`'])
                    || rest.starts_with(" import"))
        })
}

/// Whether code in one file can mean a name that another one defines. Names alone are no proof:
/// half the files of a project have a `title`.
fn reaches(from: &str, text: &str, to: &str, name: &str) -> bool {
    let split = |path: &str| {
        let (dir, file) = path.rsplit_once('/').unwrap_or(("", path));
        let (name, kind) = file.split_once('.').unwrap_or((file, ""));
        (dir.to_string(), name.to_string(), kind.to_string())
    };
    let ((from_dir, _, from_kind), (dir, file, kind)) = (split(from), split(to));
    let above = |dir: &str| {
        dir.is_empty()
            || from_dir.strip_prefix(dir).is_some_and(|r| r.is_empty() || r.starts_with('/'))
    };
    from == to
        // Files that see each other without an import.
        || kind == from_kind
            && (matches!(&kind[..], "java" | "kt" | "swift" | "cs" | "scala" | "rb" | "php")
                || kind == "go" && dir == from_dir)
        // `super::` and `from ".."`.
        || is_generic(&file) && above(&dir)
        || kind == "rs" && above(&format!("{dir}/{file}"))
        || has_name(text, module(to))
        || takes_from(text, dir.rsplit('/').next().unwrap_or(&dir), name)
}

// ---- in the command's own process ----

/// Runs something in a copy. If it fails, also the places in files that its output names. In a
/// terminal it writes there itself, and nobody reads along.
pub fn run(dir: &Path, command: &mut Command) -> Result<(ExitStatus, Vec<(String, usize)>)> {
    use std::io::IsTerminal;
    crate::builds::environment(command, dir);
    command.current_dir(dir);
    if std::io::stdout().is_terminal() || std::io::stderr().is_terminal() {
        return Ok((command.status()?, vec![]));
    }
    let same = match (rustix::fs::fstat(std::io::stdout()), rustix::fs::fstat(std::io::stderr())) {
        (Ok(a), Ok(b)) => (a.st_dev, a.st_ino) == (b.st_dev, b.st_ino),
        _ => false,
    };
    let tail: Arc<Mutex<VecDeque<String>>> = Arc::default();
    let read = Arc::new(AtomicU64::new(0));
    let mut copies = Vec::new();
    let mut follow = |mut from: std::io::PipeReader, mut to: Box<dyn Write + Send>| {
        let (tail, read) = (tail.clone(), read.clone());
        copies.push(std::thread::spawn(move || {
            let (mut buf, mut line) = ([0; 1 << 16], Vec::new());
            while let Ok(n @ 1..) = from.read(&mut buf) {
                // Whoever reads it has gone. Then the command is to notice, as it would have.
                if to.write_all(&buf[..n]).and_then(|_| to.flush()).is_err() {
                    return;
                }
                read.fetch_add(n as u64, Relaxed);
                for &b in &buf[..n] {
                    if b != b'\n' {
                        line.push(b);
                        continue;
                    }
                    if line.len() < 2000 {
                        let mut tail = tail.lock().expect("no panic");
                        tail.push_back(clean(&line));
                        if tail.len() > LINES {
                            tail.pop_front();
                        }
                    }
                    line.clear();
                }
            }
            if !line.is_empty() && line.len() < 2000 {
                tail.lock().expect("no panic").push_back(clean(&line));
            }
        }));
    };
    let (from, out) = std::io::pipe()?;
    // In one pipe, so that both stay in order.
    if same {
        command.stderr(out.try_clone()?);
    } else {
        let (from, err) = std::io::pipe()?;
        command.stderr(err);
        follow(from, Box::new(std::io::stderr()));
    }
    command.stdout(out);
    follow(from, Box::new(std::io::stdout()));
    let mut child = command.spawn()?;
    // Or its ends of the pipes stay open here.
    command.stdout(Stdio::null()).stderr(Stdio::null());
    let status = child.wait()?;
    // Something it left running may keep them open for ever.
    let (end, mut last) = (Instant::now() + Duration::from_secs(5), (0, Instant::now()));
    while !copies.iter().all(|c| c.is_finished()) && Instant::now() < end {
        let now = read.load(Relaxed);
        if now != last.0 {
            last = (now, Instant::now());
        } else if last.1.elapsed() > Duration::from_millis(300) {
            break;
        }
        std::thread::sleep(Duration::from_millis(5));
    }
    let lines = std::mem::take(&mut *tail.lock().expect("no panic"));
    let places = if status.success() { vec![] } else { places(dir, lines.iter()) };
    Ok((status, places))
}

/// The places in a directory that an output names, each once.
fn places<'a>(dir: &Path, lines: impl Iterator<Item = &'a String>) -> Vec<(String, usize)> {
    let root = format!("{}/", dir.display());
    let has = |p: &str| {
        !p.is_empty()
            && !p.starts_with('/')
            && !p.contains("node_modules/")
            && dir.join(p).is_file()
    };
    let mut out: Vec<(String, usize)> = Vec::new();
    // ESLint names a file once, and then "  3:14  error" for each place in it.
    let mut file = None;
    for line in lines {
        let line = line.replace(&root, "");
        if has(line.trim()) {
            file = Some(line.trim().to_string());
            continue;
        }
        let place = location(&line, &has).map(|(p, n)| (p.to_string(), n)).or_else(|| {
            // `a.ts(3,14): error` of TypeScript.
            crate::health::complaint(&line, &has).or_else(|| {
                let mut words = line.split_whitespace();
                let (row, column) = words.next()?.split_once(':')?;
                column.parse::<usize>().ok()?;
                let what = words.next()?;
                matches!(what, "error" | "warning")
                    .then(|| Some((file.clone()?, row.parse().ok()?)))
                    .flatten()
            })
        });
        let place = place.map(|(p, n)| (p.trim_start_matches("./").to_string(), n));
        if let Some(place) = place.filter(|p| !out.contains(p)) {
            out.push(place);
            if out.len() == PLACES {
                break;
            }
        }
    }
    out
}

/// Asks whose lines those are and says it.
pub fn tell_whose(repo: &crate::repo::Repo, view: &Value, places: &[(String, usize)]) {
    if places.is_empty() {
        return;
    }
    let args = json!({ "at": view["at"], "log": view["log"], "places": places });
    match crate::client::ask(repo, "whose", args).context("whose lines those are") {
        Ok(r) if r.text.is_empty() => {}
        Ok(r) => eprintln!("cfork: {}", r.text),
        Err(e) => eprintln!("cfork: {e:#}"),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn what_can_mean_what() {
        let yes = |from: &str, text: &str, to: &str| {
            assert!(reaches(from, text, to, "total"), "{from} {to}")
        };
        let no = |from: &str, text: &str, to: &str| {
            assert!(!reaches(from, text, to, "total"), "{from} {to}")
        };
        yes("src/a.ts", "import { total } from \"./cart\";", "src/cart.ts");
        yes("src/a.ts", "import { total } from \"@/price-list\";", "src/price-list.ts");
        yes("src/a.ts", "import { total } from \"../cart\";", "cart/index.ts");
        yes("src/a.ts", "import { total } from \"../utils\";", "utils/cart.ts");
        no("src/a.ts", "const title = 1;", "src/cart.ts");
        no("src/a.ts", "import { total } from \"./carts\";", "src/cart.ts");
        yes("cart.go", "Total()", "total.go");
        no("cart.go", "Total()", "shop/total.go");
        yes("src/cart/sum.rs", "super::total()", "src/cart/mod.rs");
        yes("src/cart/sum.rs", "super::total()", "src/cart.rs");
        yes("app/a.py", "from .cart import total", "app/cart.py");
        yes("app/a.py", "from shop import total", "shop/cart.py");
        yes("app/a.py", "import shop\nshop.total()", "shop/cart.py");
        yes("src/a.rs", "use crate::shop::{other, total};", "src/shop/cart.rs");
        no("shop/cli.py", "from shop.money import total", "shop/receipt.py");
        yes("A.java", "new Cart()", "shop/Cart.java");
    }

    #[test]
    fn what_brings_in_a_file() {
        let imports = |line: &str, path: &str| is_import(line) && has_name(line, module(path));
        assert!(imports("import Cart from \"./cart\";", "src/cart.tsx"));
        assert!(imports("const cart = await import(\"./cart\");", "src/cart.tsx"));
        assert!(imports("pub mod cart;", "src/cart.rs"));
        assert!(imports("from .cart import total", "app/cart.py"));
        assert!(!imports("the cart is empty", "src/cart.tsx"));
        assert!(is_door("src/index.ts", "export * from \"./cart\";", "src/cart.ts"));
        assert!(is_door("src/lib.rs", "mod cart;", "src/cart.rs"));
        assert!(!is_door("src/page.ts", "export * from \"./cart\";", "src/cart.ts"));
        assert!(!is_door("app/index.ts", "export * from \"./cart\";", "src/cart.ts"));
    }

    #[test]
    fn places_in_an_output() {
        let dir = tempfile::tempdir().unwrap();
        for path in ["a.ts", "b.py", "c.go", "d.rs"] {
            std::fs::write(dir.path().join(path), "x\n").unwrap();
        }
        let text = format!(
            "a.ts(3,14): error TS2304: Cannot find name 'total'.\n\
             a.ts:4:1 - error TS2304\n\
             \x20 File \"{0}/b.py\", line 5, in <module>\n\
             ./c.go:6:2: undefined: Total\n\
             \x20 --> d.rs:7:5\n\
             at Object.<anonymous> ({0}/a.ts:8:3)\n\
             {0}/a.ts\n\
             \x20 9:5  error  Unexpected any\n\
             at 12:30:45 nothing.ts:3:4\n\
             ./c.go:6:9: again",
            dir.path().display()
        );
        let lines: Vec<String> = text.lines().map(String::from).collect();
        let found: Vec<String> =
            places(dir.path(), lines.iter()).iter().map(|(p, n)| format!("{p}:{n}")).collect();
        let all = ["a.ts:3", "a.ts:4", "b.py:5", "c.go:6", "d.rs:7", "a.ts:8", "a.ts:9"];
        assert_eq!(found, all);
    }
}
