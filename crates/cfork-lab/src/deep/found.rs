//! Which of others' uncommitted lines some work needs: those that define what it refers to, or pass
//! it on, and that it doesn't have.

use crate::deep::code::{Kind, What, kind, tokens};
use crate::deep::follow::{Project, Step};
use crate::deep::imports::{Scan, scan};
use crate::deep::known::plain;
use crate::deep::outline::{Lines, Outline, Type};
use crate::deep::types::is_for;
use crate::deep::uses::{Asked, Member, is_usual};
use crate::found::Line;
use crate::kinds::is_lock;
use crate::names;
use cfork_core::{FileId, Id};
use std::cell::OnceCell;
use std::collections::{BTreeMap, BTreeSet, HashMap, HashSet};
use std::rc::Rc;

/// In more files than this nobody looks for what type has a method.
const REACH: usize = 400;

/// Others' uncommitted lines, by what one may look for.
pub struct Theirs {
    pub lines: Vec<Line>,
    /// The lines of a file, in order.
    by_path: HashMap<String, Vec<usize>>,
    by_name: HashMap<String, Vec<usize>>,
    /// Those that give a type a method or a field, by its name.
    members: OnceCell<HashMap<String, Vec<usize>>>,
}

/// One of those lines that is needed.
#[derive(Clone, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub struct Hit {
    pub line: usize,
    pub name: String,
    /// With all that its author did in the file.
    pub whole: bool,
    /// Without it the name or the file isn't there at all.
    pub must: bool,
    /// The code says that this one is meant. Otherwise only the name is the same, as the type of
    /// what is before the dot is unknown, or an import is put together while the program runs.
    pub sure: bool,
}

/// A file as the work has it.
#[derive(Default)]
struct Own {
    text: String,
    scan: Scan,
    words: HashSet<String>,
}

/// What the work has so far, and what it asks for.
pub struct Have<'a> {
    files: &'a BTreeMap<String, FileId>,
    pub read: &'a dyn Fn(&str) -> Option<String>,
    pub project: &'a Project<'a>,
    pub theirs: &'a Theirs,
    taken: &'a BTreeSet<Id>,
    known: HashMap<String, Rc<Own>>,
    outlines: HashMap<String, Rc<Outline>>,
    asked: HashMap<Step, Rc<Vec<Hit>>>,
}

impl Theirs {
    pub fn new(lines: Vec<Line>) -> Theirs {
        let (mut by_path, mut by_name) = (HashMap::new(), HashMap::new());
        for (n, line) in lines.iter().enumerate() {
            by_path.entry(line.path.clone()).or_insert_with(Vec::new).push(n);
            if let Some(name) = &line.part_of {
                by_name.entry(name.clone()).or_insert_with(Vec::new).push(n);
            }
        }
        Theirs { lines, by_path, by_name, members: OnceCell::new() }
    }

    pub fn paths(&self) -> impl Iterator<Item = &str> {
        self.by_path.keys().map(|p| &p[..])
    }

    fn members(&self, project: &Project) -> &HashMap<String, Vec<usize>> {
        self.members.get_or_init(|| {
            let mut out: HashMap<String, Vec<usize>> = HashMap::new();
            for (path, all) in &self.by_path {
                let at: HashMap<usize, usize> =
                    all.iter().map(|&n| (self.lines[n].at, n)).collect();
                let text = project.text(path);
                let text: Vec<&str> = text.lines().collect();
                for (lines, name) in project.outline(path).members() {
                    let line = line_of(&text, lines, name);
                    if let Some(n) = line.and_then(|l| at.get(&l)) {
                        out.entry(name.into()).or_default().push(*n);
                    }
                }
            }
            out.values_mut().for_each(|all| {
                all.sort_unstable();
                all.dedup();
            });
            out
        })
    }
}

/// The line that has the name, of all that belong to what it defines.
fn line_of(text: &[&str], lines: Lines, name: &str) -> Option<usize> {
    (lines.0..=lines.1.min(lines.0 + 50)).find(|&n| text.get(n).is_some_and(|l| has_name(l, name)))
}

impl<'a> Have<'a> {
    pub fn new(
        files: &'a BTreeMap<String, FileId>,
        read: &'a dyn Fn(&str) -> Option<String>,
        project: &'a Project<'a>,
        theirs: &'a Theirs,
        taken: &'a BTreeSet<Id>,
    ) -> Self {
        Have {
            files,
            read,
            project,
            theirs,
            taken,
            known: HashMap::new(),
            outlines: HashMap::new(),
            asked: HashMap::new(),
        }
    }

    /// What a file says about types, as the work has it.
    fn outline(&mut self, path: &str) -> Rc<Outline> {
        if let Some(known) = self.outlines.get(path) {
            return known.clone();
        }
        let own = self.own(path);
        let new = if *self.project.text(path) == own.text[..] {
            self.project.outline(path)
        } else {
            Rc::new(self.project.outline_of(path, &own.text, &BTreeSet::new()).0)
        };
        self.outlines.insert(path.into(), new.clone());
        new
    }

    /// Whether some type in a file has something of this name, as the work has it.
    fn has_member(&mut self, path: &str, name: &str) -> bool {
        self.outline(path).members().any(|m| m.1 == name)
    }

    fn own(&mut self, path: &str) -> Rc<Own> {
        if let Some(known) = self.known.get(path) {
            return known.clone();
        }
        let text = (self.read)(path).unwrap_or_default();
        let names = tokens(path, &text);
        let names = names.iter().filter(|t| t.what == What::Name);
        let words = names.map(|t| t.text.to_string()).collect();
        let new = Rc::new(Own { scan: scan(path, &text), words, text });
        self.known.insert(path.into(), new.clone());
        new
    }

    /// Others' lines in a file that the work doesn't have.
    fn lines(&self, path: &str) -> Vec<usize> {
        let all = self.theirs.by_path.get(path).into_iter().flatten().copied();
        all.filter(|&n| !self.taken.contains(&self.theirs.lines[n].edit)).collect()
    }

    /// The lines that answer what some lines of a file ask for.
    pub fn answer(&mut self, path: &str, asked: &Asked) -> Vec<Hit> {
        let mut out: Vec<Hit> = Vec::new();
        if path.ends_with(".rs") {
            // Without that it would not even be compiled.
            out.extend(self.declared(path).into_iter().map(|h| Hit { must: false, ..h }));
        }
        for step in &asked.steps {
            if let Step::Part(file, of, name) = step
                && file.is_empty()
            {
                out.extend(self.extension(path, of, name));
            }
            for hit in self.step(step).iter() {
                // A module in Rust is only there if those above it know of it.
                let file = &self.theirs.lines[hit.line].path;
                let up = if file.ends_with(".rs") { self.declared(file) } else { vec![] };
                out.extend(up);
                out.push(Hit { name: hit.name.clone(), ..*hit });
            }
        }
        for member in &asked.members {
            out.extend(self.member(path, member, &asked.direct));
        }
        for name in &asked.packages {
            out.extend(self.package(path, name));
        }
        for (from, name) in &asked.unclear {
            out.extend(self.unclear(from, name));
        }
        for file in &asked.maybe {
            out.extend(self.whole(file).into_iter().map(|h| Hit { sure: false, ..h }));
        }
        out
    }

    pub fn step(&mut self, step: &Step) -> Rc<Vec<Hit>> {
        if let Some(known) = self.asked.get(step) {
            return known.clone();
        }
        let hits = match step {
            Step::File(path) => self.whole(path),
            Step::Name(path, name) => self.named(path, name),
            Step::Lines(path, lines, called) => self.passing(path, *lines, called),
            Step::Part(path, of, name) => self.part(path, of, name),
        };
        let hits = Rc::new(hits);
        self.asked.insert(step.clone(), hits.clone());
        hits
    }

    /// All of a file, if it isn't there.
    fn whole(&self, path: &str) -> Vec<Hit> {
        if self.files.contains_key(path) {
            return vec![];
        }
        let hit = |line| Hit { line, name: String::new(), whole: true, must: true, sure: true };
        self.lines(path).into_iter().map(hit).collect()
    }

    /// The lines in a file that make a name there.
    fn named(&mut self, path: &str, name: &str) -> Vec<Hit> {
        let all = self.lines(path);
        if all.is_empty() {
            return vec![];
        }
        let lines = &self.theirs.lines;
        let part = |n: &usize| lines[*n].part_of.as_deref() == Some(name);
        let hit = |line, must| Hit { line, name: name.into(), whole: true, must, sure: true };
        let own = self.own(path);
        let there = self.files.contains_key(path);
        if name == "default" {
            // `export default {` gives it no name of its own.
            let has = |text: &str| text.contains("export default") || text.contains("as default");
            let found = all.iter().filter(|n| has(&lines[**n].text));
            let must = !has(&own.text);
            let hits = found.map(|&n| Hit { name: String::new(), ..hit(n, must) }).collect();
            return if there { hits } else { self.whole(path) };
        }
        let defined = own.scan.defines.contains(name)
            || own
                .text
                .lines()
                .any(|l| names::defines(path, l.as_bytes()).as_deref() == Some(name))
            || self.is_made(path, name);
        let mut found: Vec<usize> = if own.words.contains(name) {
            all.iter().filter(|n| part(n)).copied().collect()
        } else {
            // It can only be from them, whatever the line looks like that makes it.
            let here = self.project.lines_with(path);
            let here = here.get(name).map_or(&[][..], |h| h);
            all.iter().filter(|n| part(n) || here.contains(&lines[**n].at)).copied().collect()
        };
        if !defined {
            let made = self.made(path, name);
            found.extend(all.iter().filter(|n| made.contains(&lines[**n].at)));
            found.sort_unstable();
        }
        if found.is_empty() && !there {
            return self.whole(path);
        }
        found.dedup();
        found.into_iter().map(|n| hit(n, !defined)).collect()
    }

    /// Whether a macro makes this name in a file, as the work has it.
    fn is_made(&mut self, path: &str, name: &str) -> bool {
        kind(path) == Some(Kind::Rust) && self.outline(path).made.iter().any(|m| m.name == name)
    }

    /// Where a macro makes it in all that there is.
    fn made(&self, path: &str, name: &str) -> Vec<usize> {
        if kind(path) != Some(Kind::Rust) {
            return vec![];
        }
        let outline = self.project.outline(path);
        outline.made.iter().filter(|m| m.name == name).map(|m| m.line).collect()
    }

    /// The lines in a file that give a type something.
    fn part(&mut self, path: &str, of: &str, name: &str) -> Vec<Hit> {
        let mut found = self.lines(path);
        if found.is_empty() {
            return vec![];
        }
        let places = self.project.outline(path).places(of, name);
        let is_there = |line: &usize| places.iter().any(|p| (p.0..=p.1).contains(line));
        found.retain(|n| is_there(&self.theirs.lines[*n].at));
        if found.is_empty() {
            return vec![];
        }
        let must = self.outline(path).places(of, name).is_empty() && !self.moved(path, of, name);
        let hit = |line| Hit { line, name: name.into(), whole: true, must, sure: true };
        found.into_iter().map(hit).collect()
    }

    /// Whether the work has in another file what others have in this one. In Rust and Go what a
    /// type can do may be anywhere.
    fn moved(&mut self, path: &str, of: &str, name: &str) -> bool {
        let kind = kind(path);
        if !matches!(kind, Some(Kind::Rust | Kind::Go)) {
            return false;
        }
        let files =
            self.theirs.paths().filter(|p| *p != path && crate::deep::code::kind(p) == kind);
        let files: Vec<&str> = files.collect();
        files.into_iter().any(|file| {
            let own = self.own(file);
            own.words.contains(of)
                && own.words.contains(name)
                && !self.outline(file).places(of, name).is_empty()
        })
    }

    /// What somebody's trait gives a type from elsewhere, or any type. It only counts where the
    /// trait is brought in, so the file has to name it.
    fn extension(&mut self, path: &str, of: &str, name: &str) -> Vec<Hit> {
        if kind(path) != Some(Kind::Rust) {
            return vec![];
        }
        let (theirs, own) = (self.theirs, self.own(path));
        let globs = own.scan.imports.iter().any(|i| i.names.iter().any(|n| n.of == "*"));
        let is_it = |t: &Type| match t {
            Type::Named(path, _) => path.last().is_some_and(|l| plain(Kind::Rust, l) == of),
            Type::Param(..) => true,
            _ => false,
        };
        let mut out = Vec::new();
        for file in theirs.paths().filter(|p| kind(p) == Some(Kind::Rust)) {
            if !self.project.text(file).contains(name) {
                continue;
            }
            let outline = self.project.outline(file);
            for one in outline.impls.iter().filter(|i| is_it(&i.of)) {
                let Some(Type::Named(by, _)) = &one.by else { continue };
                let Some(by) = by.last() else { continue };
                let sees = file == path || own.words.contains(by);
                if !sees && !globs {
                    continue;
                }
                // The trait says what it has, also if it does it by itself.
                let gives = |o: &Outline| !o.places(by, name).is_empty();
                if !one.parts.iter().any(|p| p.name == name) && !gives(&outline) {
                    continue;
                }
                let all = self.lines(file);
                let found = all.iter().filter(|n| {
                    let at = theirs.lines[**n].at;
                    (one.lines.0..=one.lines.1).contains(&at)
                });
                let found: Vec<usize> = found.copied().collect();
                let has = self
                    .outline(file)
                    .impls
                    .iter()
                    .any(|i| is_it(&i.of) && i.by.as_ref().is_some_and(|b| is_for(b, by)));
                let hit =
                    |line| Hit { line, name: name.into(), whole: true, must: !has, sure: sees };
                out.extend(found.into_iter().map(hit));
            }
        }
        out
    }

    /// The lines that pass a name on, or bring it in.
    fn passing(&mut self, path: &str, (first, last): (usize, usize), called: &str) -> Vec<Hit> {
        let mut all = self.lines(path);
        all.retain(|n| (first..=last).contains(&self.theirs.lines[*n].at));
        if all.is_empty() {
            return vec![];
        }
        let own = self.own(path);
        let mut imports = own.scan.imports.iter();
        let has = imports.any(|i| {
            i.names.iter().any(|n| n.local == called || n.local.is_empty() && i.from == called)
        }) || own.scan.mods.iter().any(|m| m.name == called);
        if has {
            return vec![];
        }
        // "./total" is no name.
        let name =
            if called.contains(|c: char| !c.is_alphanumeric() && c != '_') { "" } else { called };
        let hit = |line| Hit { line, name: name.into(), whole: false, must: true, sure: true };
        all.into_iter().map(hit).collect()
    }

    /// `mod cart;` and the like in the modules above a file.
    fn declared(&mut self, path: &str) -> Vec<Hit> {
        let mut out = Vec::new();
        let mut path = path.to_string();
        for _ in 0..20 {
            let Some((parent, line, name)) = self.project.rust_parent(&path) else { break };
            out.extend(
                self.step(&Step::Lines(parent.clone(), (line, line), name))
                    .iter()
                    .map(|hit| Hit { name: String::new(), ..*hit }),
            );
            path = parent;
        }
        out
    }

    /// The same if nothing says which type it is. Then it is for names that only one type has, as
    /// far as the file can know any, and nobody can be sure.
    fn member(&mut self, path: &str, member: &Member, direct: &BTreeSet<String>) -> Vec<Hit> {
        let Member { name, own } = member;
        if !own && is_usual(name) {
            return vec![];
        }
        let mut near: BTreeMap<&str, Vec<usize>> = BTreeMap::new();
        for &n in self.theirs.members(self.project).get(name).into_iter().flatten() {
            let line = &self.theirs.lines[n];
            if kind(&line.path) == kind(path) && !self.taken.contains(&line.edit) {
                near.entry(&line.path).or_default().push(n);
            }
        }
        if near.is_empty() {
            return vec![];
        }
        let reach = self.project.reach(path, REACH);
        // Others that have it: whose it is, nobody can tell.
        let others = reach.iter().flatten().filter(|f| !near.contains_key(&f[..]));
        let several = others.filter(|f| {
            self.project.text(f).contains(&name[..])
                && self.project.outline(f).members().any(|m| m.1 == name)
        });
        let clear = reach.is_some() && near.len() == 1 && several.count() == 0;
        let mut out = Vec::new();
        for (file, all) in near {
            let close = direct.contains(file) || file == path;
            let can = reach.as_ref().is_some_and(|r| r.contains(file));
            if !close && !(clear && can) {
                continue;
            }
            let there = self.has_member(file, name);
            if there && !close {
                continue;
            }
            let must = clear && !there && (close || *own);
            let hit = |line| Hit { line, name: name.clone(), whole: true, must, sure: false };
            out.extend(all.into_iter().map(hit));
        }
        out
    }

    /// The lines that say which package of that name is used, and what came of it in lock files.
    fn package(&mut self, path: &str, name: &str) -> Vec<Hit> {
        let plain = |text: &str| text.to_lowercase().replace('-', "_");
        let inside = |c: char| c.is_alphanumeric() || "@/.-_".contains(c);
        // "@shop/ui/button" is in "@shop/ui".
        let has = |line: &str| {
            line.split(|c| !inside(c)).any(|w| {
                w.len() > 1
                    && (plain(w) == plain(name)
                        || name.strip_prefix(w).is_some_and(|rest| rest.starts_with('/')))
            })
        };
        let mut out = Vec::new();
        let theirs = self.theirs;
        for file in theirs.paths() {
            let (dir, kind) = file.rsplit_once('/').unwrap_or(("", file));
            let above = |dir: &str| {
                dir.is_empty() || path.strip_prefix(dir).is_some_and(|r| r.starts_with('/'))
            };
            let says =
                ["package.json", "Cargo.toml", "go.mod", "pyproject.toml", "requirements.txt"];
            if !says.contains(&kind) || !above(dir) {
                continue;
            }
            let own = self.own(file);
            let bare = |line: &str| line.trim().trim_end_matches(',').to_string();
            // Only a comma more, for the line below.
            let same = |line: &str| own.text.lines().any(|l| bare(l) == bare(line));
            let mut found = self.lines(file);
            found.retain(|n| has(&theirs.lines[*n].text) && !same(&theirs.lines[*n].text));
            if found.is_empty() {
                continue;
            }
            let must = !own.text.lines().any(has);
            let hit = |line, must| Hit { line, name: name.into(), whole: false, must, sure: true };
            out.extend(found.into_iter().map(|n| hit(n, must)));
            let locks = theirs.paths().filter(|p| is_lock(p));
            let cargo = |p: &str| p.ends_with("Cargo.lock");
            let locks = locks.filter(|p| cargo(p) == (kind == "Cargo.toml"));
            let locks = locks.filter(|p| p.rsplit_once('/').is_none_or(|(d, _)| above(d)));
            for lock in locks {
                out.extend(self.lines(lock).into_iter().map(|n| hit(n, false)));
            }
        }
        out
    }

    /// The lines that make a name which isn't there, in whatever file, or a type have it.
    pub fn makes(&mut self, name: &str) -> Vec<Hit> {
        let theirs = self.theirs;
        let mut out = Vec::new();
        for path in theirs.paths() {
            if self.project.scan(path).defines.contains(name) || !self.made(path, name).is_empty() {
                out.extend(self.named(path, name));
            }
        }
        let parts =
            theirs.by_name.get(name).into_iter().chain(theirs.members(self.project).get(name));
        for &line in parts.flatten() {
            let path = &theirs.lines[line].path;
            let own = self.own(path);
            let there = own.scan.defines.contains(name)
                || own
                    .text
                    .lines()
                    .any(|l| names::defines(path, l.as_bytes()).as_deref() == Some(name))
                || self.has_member(path, name);
            if !there && !self.taken.contains(&theirs.lines[line].edit) {
                out.push(Hit { line, name: name.into(), whole: true, must: true, sure: true });
            }
        }
        out.retain(|h| h.must);
        out.sort();
        out.dedup();
        out
    }

    /// What is taken from a place that could be anywhere: from files that are called like it.
    fn unclear(&mut self, from: &str, name: &str) -> Vec<Hit> {
        let mut out = Vec::new();
        for &n in self.theirs.by_name.get(name).into_iter().flatten() {
            let line = &self.theirs.lines[n];
            let dir = line.path.rsplit_once('/').map_or("", |p| p.0);
            let dir = dir.rsplit('/').next().unwrap_or(dir);
            let can =
                has_name(from, module(&line.path)) || takes_from(&format!("\"{from}\""), dir, name);
            if can && !self.taken.contains(&line.edit) {
                let path = line.path.clone();
                let there = self.own(&path).words.contains(name);
                out.push(Hit { line: n, name: name.into(), whole: true, must: !there, sure: true });
            }
        }
        let paths = self.theirs.by_path.keys().filter(|p| has_name(from, module(p)));
        let paths: Vec<&String> = paths.collect();
        out.extend(paths.into_iter().flat_map(|p| self.whole(p)));
        out
    }

    /// In a language whose imports nobody follows: lines that use a name and lines that define
    /// one, in files that can have to do with each other.
    pub fn by_name(&mut self, path: &str, text: &str, lines: &[&Line]) -> Vec<Hit> {
        let defined = text.lines().filter_map(|l| names::defines(path, l.as_bytes()));
        let defined: BTreeSet<String> = defined.collect();
        let used: BTreeSet<&str> = lines.iter().flat_map(|l| names::used(path, &l.text)).collect();
        let mut out = Vec::new();
        for name in used.into_iter().filter(|n| !defined.contains(*n)) {
            let mut can: HashMap<&str, bool> = HashMap::new();
            for &n in self.theirs.by_name.get(name).into_iter().flatten() {
                let line = &self.theirs.lines[n];
                let can = can.entry(&line.path);
                if *can.or_insert_with(|| reaches(path, text, &line.path, name))
                    && !self.taken.contains(&line.edit)
                {
                    let there = self.own(&line.path);
                    let there = there
                        .text
                        .lines()
                        .any(|l| names::defines(&line.path, l.as_bytes()).as_deref() == Some(name));
                    out.push(Hit {
                        line: n,
                        name: name.into(),
                        whole: true,
                        must: !there,
                        sure: true,
                    });
                }
            }
        }
        // A file that is imported and not there, whatever it defines.
        let imports: Vec<&str> =
            lines.iter().map(|l| &l.text[..]).filter(|l| is_import(l)).collect();
        for file in self.theirs.by_path.keys() {
            if imports.iter().any(|l| has_name(l, module(file))) {
                out.extend(self.whole(file));
            }
        }
        out
    }
}

/// The name a file is imported by. "cart/index.ts" is "cart".
pub fn module(path: &str) -> &str {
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
pub fn is_door(path: &str, line: &str, to: &str) -> bool {
    let (dir, file) = path.rsplit_once('/').unwrap_or(("", path));
    if !is_generic(file.split('.').next().unwrap_or(file)) {
        return false;
    }
    let around = to.strip_prefix(dir).is_some_and(|rest| dir.is_empty() || rest.starts_with('/'));
    around && path != to && has_name(line, module(to))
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
pub fn reaches(from: &str, text: &str, to: &str, name: &str) -> bool {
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
}
