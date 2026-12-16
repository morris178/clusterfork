//! What somebody's work needs of others' without building on their lines, and whose lines a failed
//! command is about. In the languages that `follow` knows, it is what the code refers to. In all
//! others, names that are the same.

use crate::code::kind;
use crate::commands::{Reply, say};
use crate::core::{Core, UNATTRIBUTED};
use crate::follow::Project;
use crate::found::{Have, Hit, Line, Theirs, is_door, reaches};
use crate::health::location;
use crate::missing::{Missing, missing};
use crate::model::is_below;
use crate::names;
use crate::uses::asked;
use crate::util;
use anyhow::{Context, Result};
use cfork_core::{At, Id, View};
use serde_json::{Value, json};
use std::collections::{BTreeMap, BTreeSet};
use std::path::Path;
use std::process::{Command, ExitStatus};

/// Of the output of a failed command, how many places are told.
const PLACES: usize = 40;

/// Work of others by author and file, with the names it is needed for.
pub type Works = BTreeMap<(String, String), BTreeSet<String>>;

#[derive(Default)]
pub struct Needs {
    /// Everything there was, what it needs of finished work, and what that builds on.
    pub all: BTreeSet<Id>,
    pub with: Works,
    /// Not in there, as whoever makes it is still at work.
    pub lacks: Works,
    /// Of both, what isn't there at all without it: a name or a file. The rest was there before
    /// and is only different now.
    pub must: Works,
}

impl Core {
    /// The uncommitted lines of files as a view has them.
    pub fn lines_in(&self, at: &At, paths: &BTreeSet<String>) -> Vec<Line> {
        let mut out = Vec::new();
        for path in paths {
            let Some(text) = self.model.content(at, path).filter(|t| !t.contains(&0)) else {
                continue;
            };
            let mut part_of = None;
            // The definitions around a line, with their depth and whether others can't see inside.
            let mut around: Vec<(usize, bool, String)> = Vec::new();
            let blame = self.model.blame(at, path);
            for (n, (line, why)) in util::lines(&text).into_iter().zip(blame).enumerate() {
                if line.len() > 2000 {
                    continue;
                }
                let depth = line.iter().take_while(|c| c.is_ascii_whitespace()).count();
                let goes_on = |c: &u8| matches!(c, b'{' | b'}' | b')' | b']');
                let first = line.get(depth);
                if first.is_some_and(|c| !goes_on(c)) {
                    around.retain(|a| a.0 < depth);
                }
                if let Some(name) = names::defines(path, line) {
                    around.push((depth, !has_parts(line), name));
                }
                if first.is_none_or(|c| !goes_on(c)) {
                    // A function within a function is nobody else's.
                    let seen = around.iter().find(|a| a.1).or(around.last());
                    part_of = seen.filter(|_| first.is_some()).map(|a| a.2.clone());
                }
                if why.edit == 0 || self.model.landed.contains(&why.edit) {
                    continue;
                }
                let text = String::from_utf8_lossy(line).into_owned();
                let (path, part_of) = (path.clone(), part_of.clone());
                out.push(Line { path, at: n, edit: why.edit, part_of, text });
            }
        }
        out
    }

    /// Whether nobody is in the middle of making an edit, as `me` sees it: what an agent wrote
    /// before it started a helper is there for that helper.
    pub fn is_finished(&self, edit: Id, me: &str) -> bool {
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

    pub fn text_at(&self, at: &At, path: &str) -> Option<String> {
        self.model.content(at, path).map(|t| String::from_utf8_lossy(&t).into_owned())
    }

    /// All files there are, in a view or in the folder. Where an import leads is the same for
    /// everybody, whoever has the file already.
    pub fn project(&self, at: &At) -> Project<'_> {
        let (merged, at) = (self.model.merged(), at.clone());
        let mut files = self.model.files(&merged);
        files.extend(self.model.files(&at));
        let read =
            move |path: &str| self.text_at(&merged, path).or_else(|| self.text_at(&at, path));
        Project::new(files, Box::new(read))
    }

    /// Adds to edits what they need of others' finished work. An agent whose work uses a function
    /// that another one has just added could not run it without.
    pub fn needs(&self, own: BTreeSet<Id>, me: &str) -> Needs {
        let open = self.model.branches().filter(|b| !self.model.is_hidden(b));
        let open: BTreeSet<Id> = open.flat_map(|b| self.model.unlanded(b)).collect();
        let paths = |of: &BTreeSet<Id>| of.iter().map(|&e| self.model.path_of_edit(e)).collect();
        let others: BTreeSet<Id> = open.difference(&own).copied().collect();
        let mut needs = Needs { all: own.clone(), ..Needs::default() };
        if others.is_empty() || own.is_empty() {
            return needs;
        }
        let by: BTreeMap<Id, (String, bool)> =
            others.iter().map(|&e| (e, (self.author_of(e), self.is_finished(e, me)))).collect();
        let merged = self.model.merged();
        let mut theirs = self.lines_in(&merged, &paths(&others));
        theirs.retain(|l| others.contains(&l.edit));
        let theirs = Theirs::new(theirs);
        let view = |needs: &Needs| {
            let landed = self.model.landed.iter().copied();
            At::set(landed.chain(needs.all.iter().copied()), self.model.pos())
        };
        let mut at = view(&needs);
        let mut files = self.model.files(&at);
        let project = self.project(&at);
        let mut lacks: BTreeMap<Id, (String, BTreeSet<String>)> = BTreeMap::new();
        let mut must: BTreeSet<(String, String)> = BTreeSet::new();
        let mut new = own;
        while !new.is_empty() {
            let mut lines = self.lines_in(&at, &paths(&new));
            lines.retain(|l| new.contains(&l.edit));
            let mut by_path: BTreeMap<&str, Vec<&Line>> = BTreeMap::new();
            for line in &lines {
                by_path.entry(&line.path).or_default().push(line);
            }
            let own_text = |path: &str| self.text_at(&at, path);
            let mut have = Have::new(&files, &own_text, &project, &theirs, &needs.all);
            let mut hits: BTreeSet<Hit> = BTreeSet::new();
            for (path, lines) in by_path {
                let text = own_text(path).unwrap_or_default();
                let numbers = lines.iter().map(|l| l.at).collect();
                match asked(&project, path, &text, &numbers) {
                    Some(asked) => hits.extend(have.answer(path, &asked)),
                    None => hits.extend(have.by_name(path, &text, &lines)),
                }
            }
            // Whose work in which file, and single lines.
            let mut wanted: BTreeSet<(&str, &str)> = BTreeSet::new();
            let mut along: BTreeSet<Id> = BTreeSet::new();
            for hit in hits {
                let line = &theirs.lines[hit.line];
                let (author, finished) = &by[&line.edit];
                let names = if *finished {
                    if hit.whole {
                        wanted.insert((author, &line.path));
                    }
                    along.insert(line.edit);
                    needs.with.entry((author.clone(), line.path.clone())).or_default()
                } else {
                    let entry = lacks.entry(line.edit);
                    &mut entry.or_insert_with(|| (line.path.clone(), BTreeSet::new())).1
                };
                if hit.must {
                    must.insert((author.clone(), line.path.clone()));
                }
                names.extend(Some(hit.name).filter(|n| !n.is_empty()));
            }
            // All they did there, such as its imports, and how it is made known.
            along.extend(theirs.lines.iter().filter_map(|l| {
                let (author, finished) = &by[&l.edit];
                // Where imports are followed, so are the files that pass something on.
                let is_door = || {
                    let of =
                        |(a, path): &(&str, &str)| a == author && is_door(&l.path, &l.text, path);
                    kind(&l.path).is_none() && wanted.iter().any(of)
                };
                let along = wanted.contains(&(&author[..], &l.path[..])) || is_door();
                (*finished && along).then_some(l.edit)
            }));
            let all = needs.all.iter().copied().chain(along).collect();
            let all = self.model.land_set_of(all);
            new = all.difference(&needs.all).copied().collect();
            needs.all = all;
            at = view(&needs);
            for path in new.iter().map(|&e| self.model.path_of_edit(e)) {
                if let Some(file) = project.file(&path) {
                    files.insert(path, file);
                }
            }
        }
        for (edit, (path, names)) in lacks {
            if !needs.all.contains(&edit) {
                needs.lacks.entry((by[&edit].0.clone(), path)).or_default().extend(names);
            }
        }
        for (whose, names) in needs.with.iter().chain(&needs.lacks) {
            if must.contains(whose) {
                needs.must.entry(whose.clone()).or_default().extend(names.iter().cloned());
            }
        }
        needs
    }

    pub fn author_of(&self, edit: Id) -> String {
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
        let missing: Vec<Missing> = serde_json::from_value(args["missing"].clone())?;
        let again: Vec<String> = serde_json::from_value(args["again"].clone())?;
        let missing = self.who_has(&at, &missing, &again, me);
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
        let (changed, absent) = (Theirs::new(changed), Theirs::new(absent));
        let project = self.project(&at);
        let own_text = |path: &str| self.text_at(&at, path);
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
            let asked = asked(&project, &path, &whole, &BTreeSet::from([number]));
            let used: BTreeSet<&str> = names::used(&path, &code).collect();
            let named = |theirs: &Theirs, also: &dyn Fn(&Line) -> bool| {
                let found = |line: &Line, name: &str| {
                    let fits = !name.is_empty() && also(line);
                    fits.then(|| (name.to_string(), line.path.clone(), line.edit))
                };
                if let Some(asked) = &asked {
                    let none = BTreeSet::new();
                    let mut have = Have::new(&files, &own_text, &project, theirs, &none);
                    let hits = have.answer(&path, asked);
                    return hits.iter().find_map(|h| found(&theirs.lines[h.line], &h.name));
                }
                theirs.lines.iter().find_map(|l| {
                    let name = l.part_of.as_ref().filter(|n| used.contains(&n[..]))?;
                    found(l, name).filter(|_| reaches(&path, &whole, &l.path, name))
                })
            };
            let here = |l: &Line| changed.lines.iter().any(|c| c.part_of == l.part_of);
            let lacks = named(&absent, &|l| l.part_of.is_none() || !here(l));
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
            return say(missing);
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
        if !missing.is_empty() {
            out.push_str(&format!("\n{missing}"));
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

/// Whether a line defines something whose parts others can use, such as the methods of a class.
fn has_parts(line: &[u8]) -> bool {
    let line = String::from_utf8_lossy(line);
    ["class", "struct", "trait", "interface", "enum", "mod", "module"]
        .iter()
        .any(|w| line.split_whitespace().take(4).any(|l| l == *w))
}

// ---- in the command's own process ----

/// What the output of a failed command says.
#[derive(Default)]
pub struct Failure {
    /// The places in files that it names.
    places: Vec<(String, usize)>,
    missing: Vec<Missing>,
}

/// Runs something in a copy.
pub fn run(dir: &Path, command: &mut Command) -> Result<(ExitStatus, Failure)> {
    crate::builds::environment(command, dir);
    let (status, lines) = crate::output::run(command.current_dir(dir))?;
    if status.success() {
        return Ok((status, Failure::default()));
    }
    let root = format!("{}/", dir.display());
    let has = |p: &str| dir.join(p).is_file() && !p.starts_with('/');
    let place = |line: &str| {
        let line = line.replace(&root, "");
        let found = crate::health::complaint(&line, &has)
            .or_else(|| location(&line, &has).map(|(p, n)| (p.to_string(), n)));
        found.map(|(p, n)| (p.trim_start_matches("./").to_string(), n))
    };
    let missing = missing(&lines, place);
    Ok((status, Failure { places: places(dir, lines.iter()), missing }))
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

/// Asks whose lines those are, and who has what is missing, and says it. `again` is the command as
/// far as its `--`, if one could ask for more there, and what it ran.
pub fn tell_whose(repo: &crate::repo::Repo, view: &Value, failure: &Failure, again: &[String]) {
    let Failure { places, missing } = failure;
    if places.is_empty() && missing.is_empty() {
        return;
    }
    let args = json!({ "at": view["at"], "log": view["log"], "places": places,
        "missing": missing, "again": again });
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
