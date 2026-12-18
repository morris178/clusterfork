//! What somebody's work needs of others' without building on their lines, and whose lines a failed
//! command is about. In the languages that `follow` knows, it is what the code refers to. In all
//! others, names that are the same.

use crate::code::kind;
use crate::commands::{Reply, say};
use crate::core::{Core, UNATTRIBUTED};
use crate::follow::{Project, Step};
use crate::found::{Have, Hit, Line, Theirs, is_door, lines_of, reaches};
use crate::health::location;
use crate::missing::{Missing, missing};
use crate::model::is_below;
use crate::names;
use crate::uses::asked;
use crate::util;
use anyhow::{Context, Result};
use cfork_core::{At, Id, Target, View};
use serde_json::{Value, json};
use std::collections::{BTreeMap, BTreeSet};
use std::path::Path;
use std::process::{Command, ExitStatus};

/// Of the output of a failed command, how many places are told.
const PLACES: usize = 40;

/// Work of others by author and file, with the names it is needed for.
pub type Works = BTreeMap<(String, String), BTreeSet<String>>;

/// Something that work uses and a commit of it would not have.
#[derive(Clone, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub struct Need {
    pub author: String,
    pub path: String,
    /// It stops a landing. What is only likely is named.
    pub sure: bool,
    /// What was taken out of the folder with `cfork hide` and has it. Empty if the folder has it.
    pub hidden: BTreeSet<Target>,
}

/// With the names it is needed for.
pub type Lack = BTreeMap<Need, BTreeSet<String>>;

#[derive(Default)]
pub struct Needs {
    /// Everything there was, what it needs of finished work, and what that builds on.
    pub all: BTreeSet<Id>,
    pub with: Works,
    /// Not in there, as whoever makes it is still at work.
    pub lacks: Works,
    /// What would break a commit that has nothing of both. The rest was there before and is only
    /// different now.
    pub lack: Lack,
}

impl Core {
    /// The uncommitted lines of files as a view has them.
    pub fn lines_in(&self, at: &At, paths: &BTreeSet<String>) -> Vec<Line> {
        let (mut out, reader) = (Vec::new(), self.model.reader(at));
        for path in paths {
            let found = reader.blame(path).filter(|f| !f.0.contains(&0));
            let Some((text, blame)) = found else { continue };
            out.extend(lines_of(path, &text, |n| {
                let edit = blame.get(n)?.edit;
                (edit != 0 && !self.model.landed.contains(&edit)).then_some(edit)
            }));
        }
        out
    }

    /// Whether nobody is in the middle of making an edit, as `me` sees it: what an agent wrote
    /// before it started a helper is there for that helper.
    pub fn is_finished(&self, edit: Id, me: &str) -> bool {
        let Some((e, meta)) = self.model.edit(edit) else { return true };
        // Its author said so.
        if self.model.given_to(edit).is_some() {
            return true;
        }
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
        let (merged, at) = (self.model.reader(&merged), self.model.reader(&at));
        let read = move |path: &str| merged.text(path).or_else(|| at.text(path));
        Project::new(files, Box::new(read))
    }

    /// Adds to edits what they need of others' finished work. An agent whose work uses a function
    /// that another one has just added could not run it without.
    pub fn needs(&self, own: BTreeSet<Id>, me: &str) -> Needs {
        let at = At::set(self.model.landed.iter().chain(&own).copied(), self.model.pos());
        self.needs_in(&self.project(&at), own, me)
    }

    /// The same with a project that knows the files of those edits.
    pub fn needs_in(&self, project: &Project, own: BTreeSet<Id>, me: &str) -> Needs {
        let open = self.model.branches().filter(|b| !self.model.is_hidden(b));
        let mut open: BTreeSet<Id> = open.flat_map(|b| self.model.unlanded(b)).collect();
        // Single edits may be hidden, too, and that is for `needs_hidden`.
        let away = self.model.away();
        open.retain(|e| !away.contains(e));
        let paths = |of: &BTreeSet<Id>| of.iter().map(|&e| self.model.path_of_edit(e)).collect();
        let others: BTreeSet<Id> = open.difference(&own).copied().collect();
        let mut needs = Needs { all: own.clone(), ..Needs::default() };
        if others.is_empty() || own.is_empty() {
            return needs;
        }
        let by: BTreeMap<Id, (String, bool)> =
            others.iter().map(|&e| (e, (self.author_of(e), self.is_finished(e, me)))).collect();
        let mut by_file: BTreeMap<(&str, String), BTreeSet<Id>> = BTreeMap::new();
        for (&e, (author, _)) in &by {
            by_file.entry((author, self.model.path_of_edit(e))).or_default().insert(e);
        }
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
        let mut lacks: BTreeMap<Id, (String, BTreeSet<String>)> = BTreeMap::new();
        let mut new = own;
        while !new.is_empty() {
            let mut along: BTreeSet<Id> = BTreeSet::new();
            let mut lines = self.lines_in(&at, &paths(&new));
            lines.retain(|l| new.contains(&l.edit));
            let mut by_path: BTreeMap<&str, Vec<&Line>> = BTreeMap::new();
            for line in &lines {
                by_path.entry(&line.path).or_default().push(line);
            }
            let reader = self.model.reader(&at);
            let own_text = |path: &str| reader.text(path);
            let mut have = Have::new(&files, &own_text, project, &theirs, &needs.all);
            let mut hits: BTreeSet<Hit> = BTreeSet::new();
            let mut absent: BTreeSet<String> = BTreeSet::new();
            for (path, lines) in by_path {
                let text = own_text(path).unwrap_or_default();
                let numbers = lines.iter().map(|l| l.at).collect();
                match asked(project, path, &text, &numbers) {
                    Some(asked) => {
                        hits.extend(have.answer(path, &asked));
                        absent.extend(asked.steps.iter().filter_map(|step| match step {
                            Step::File(f) | Step::Name(f, _) if !files.contains_key(f) => {
                                Some(f.clone())
                            }
                            _ => None,
                        }));
                    }
                    None => hits.extend(have.by_name(path, &text, &lines)),
                }
            }
            // A file that others only moved, or that is empty, has no lines of theirs.
            absent.retain(|path| !theirs.paths().any(|p| p == path));
            let unseen = by_file.iter().filter(|((_, path), _)| absent.contains(path));
            for ((author, path), edits) in unseen {
                let edits: BTreeSet<Id> = edits.difference(&needs.all).copied().collect();
                if edits.is_empty() {
                    continue;
                }
                let (author, path) = (author.to_string(), path.clone());
                if edits.iter().all(|e| by[e].1) {
                    needs.with.entry((author.clone(), path.clone())).or_default();
                    along.extend(edits);
                } else {
                    for edit in edits {
                        lacks.entry(edit).or_insert_with(|| (path.clone(), BTreeSet::new()));
                    }
                }
                let need = Need { author, path, sure: true, hidden: BTreeSet::new() };
                needs.lack.entry(need).or_default();
            }
            // Whose work in which file, and single lines.
            let mut wanted: BTreeSet<(&str, &str)> = BTreeSet::new();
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
                let name = Some(hit.name).filter(|n| !n.is_empty());
                names.extend(name.clone());
                if hit.must {
                    let need = Need {
                        author: author.clone(),
                        path: line.path.clone(),
                        sure: hit.sure,
                        hidden: BTreeSet::new(),
                    };
                    needs.lack.entry(need).or_default().extend(name);
                }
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
            // What they only took out there has no lines.
            let all = wanted.iter().filter_map(|&(a, path)| by_file.get(&(a, path.to_string())));
            along.extend(all.flatten().copied());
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
        needs
    }

    /// Whom to turn to about an edit: who wrote it, or got it to commit.
    pub fn author_of(&self, edit: Id) -> String {
        if let Some(to) = self.model.given_to(edit) {
            return to.into();
        }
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
        let hidden = self.who_hid(&at, &missing, me);
        let missing = [self.who_has(&at, &missing, &again, me), hidden];
        let missing = missing.into_iter().filter(|m| !m.is_empty()).collect::<Vec<_>>().join("\n");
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
                e.by.author == me
                    || self.model.branch_of(edit) == Some(me)
                    || meta.may.iter().any(|m| m == me)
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

// ---- in the command's own process ----

/// What the output of a failed command says.
#[derive(Default, serde::Serialize, serde::Deserialize)]
pub struct Failure {
    /// The places in files that it names.
    pub places: Vec<(String, usize)>,
    missing: Vec<Missing>,
}

/// Runs something in a copy.
pub fn run(
    dir: &Path,
    command: &mut Command,
    watch: Option<crate::output::Watch<'_>>,
) -> Result<(ExitStatus, Failure)> {
    crate::builds::environment(command, dir);
    let (status, lines) = crate::output::run(command.current_dir(dir), watch)?;
    if status.success() {
        return Ok((status, Failure::default()));
    }
    Ok((status, diagnose(dir, &lines)))
}

pub fn diagnose(dir: &Path, lines: &[String]) -> Failure {
    let root = format!("{}/", dir.display());
    let has = |p: &str| dir.join(p).is_file() && !p.starts_with('/');
    let place = |line: &str| {
        let line = line.replace(&root, "");
        let found = crate::health::complaint(&line, &has)
            .or_else(|| location(&line, &has).map(|(p, n)| (p.to_string(), n)));
        found.map(|(p, n)| (p.trim_start_matches("./").to_string(), n))
    };
    let missing = missing(lines, place);
    Failure { places: places(dir, lines.iter()), missing }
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
