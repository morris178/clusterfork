//! Work that was taken out of the folder, with `cfork hide` or `cfork try`: what uses it, who took
//! it out, and who may put it back.

use crate::core::Core;
use crate::follow::{Project, Step};
use crate::found::{Have, Hit, Line, Theirs};
use crate::lacking::some;
use crate::missing::Missing;
use crate::model::is_below;
use crate::needs::{Lack, Need};
use crate::relay::CFORK;
use crate::uses::{Asked, asked};
use cfork_core::{At, Event, FileId, Id, Target, View};
use std::collections::{BTreeMap, BTreeSet};

/// A `cfork hide` or `cfork try` that still holds.
#[derive(Clone, Debug)]
pub struct Hide {
    pub target: Target,
    /// Who did it, by the name they have now.
    pub by: String,
    /// It was hidden before there was anything, so nobody else has ever seen it.
    pub private: bool,
}

/// Work that was taken out together, as its authors have it.
struct Away {
    at: At,
    files: BTreeMap<String, FileId>,
    lines: Vec<Line>,
    edits: BTreeMap<String, BTreeSet<Id>>,
    private: bool,
}

/// What somebody needs of it.
#[derive(Default)]
struct Found {
    hits: Vec<Hit>,
    /// Files that are asked for and not there.
    absent: BTreeSet<String>,
}

impl Core {
    /// What is hidden now, and by whom.
    pub fn hides(&self) -> Vec<Hide> {
        let mut out: BTreeMap<Target, Hide> = BTreeMap::new();
        let mut seen: BTreeSet<&str> = BTreeSet::new();
        for pos in 1..=self.model.pos() {
            match self.model.event(pos) {
                Some((Event::Edit(e), _)) => _ = seen.insert(&e.by.branch),
                Some((Event::Hide { by, target }, _)) => {
                    let private = matches!(target, Target::Branch(b) if !seen.contains(&b[..]));
                    let hide = Hide { target: target.clone(), by: self.called_now(by), private };
                    out.insert(target.clone(), hide);
                }
                Some((Event::Unhide { target, .. }, _)) => {
                    out.remove(target);
                    if let Target::Branch(b) = target {
                        seen.insert(b);
                    }
                }
                _ => {}
            }
        }
        out.into_values().collect()
    }

    /// Agents get another name once they have a title.
    fn called_now(&self, name: &str) -> String {
        let there = self.agents.values().any(|a| a.name == name);
        let now = self.agents.values().find(|a| !there && a.was.contains(name));
        now.map_or_else(|| name.to_string(), |a| a.name.clone())
    }

    /// Whether it is for `me` to put this back. What the person took out, no agent is to put back
    /// by itself.
    pub fn may_unhide(&self, hide: &Hide, me: &str) -> bool {
        me == self.human || hide.by == me || is_below(&hide.by, me)
    }

    fn hides_among(&self, targets: &BTreeSet<Target>) -> Vec<Hide> {
        let mut all = if targets.is_empty() { vec![] } else { self.hides() };
        all.retain(|h| targets.contains(&h.target));
        all
    }

    /// Whether all of this is for `me` to put back.
    pub fn may_unhide_all(&self, targets: &BTreeSet<Target>, me: &str) -> bool {
        self.hides_among(targets).iter().all(|h| self.may_unhide(h, me))
    }

    /// How this gets back into the folder, or whose decision that is.
    pub fn way_back(&self, targets: &BTreeSet<Target>, me: &str) -> String {
        let hides = self.hides_among(targets);
        let list = |of: &[&Hide], start: &str| {
            let one = |h: &&Hide| format!("{start}{}", self.target_name(&h.target));
            of.iter().map(one).collect::<Vec<_>>()
        };
        let unhide = format!("`{CFORK} unhide ");
        let (mine, others): (Vec<&Hide>, Vec<&Hide>) =
            hides.iter().partition(|h| self.may_unhide(h, me));
        if others.is_empty() {
            let all = list(&mine, &unhide).join("` and ");
            return format!("Put it back into the folder: {all}`.");
        }
        let mut by: BTreeMap<&str, Vec<&Hide>> = BTreeMap::new();
        for hide in others {
            let there = hide.by != self.human && !self.is_gone(&hide.by, me);
            by.entry(if there { &hide.by } else { "" }).or_default().push(hide);
        }
        let ask = |(who, of): (&str, Vec<&Hide>)| {
            let names = list(&of, "").join(" and ");
            let what = match of.iter().all(|h| h.private) {
                true => format!("{names} is a private attempt, not for others to use"),
                false if who.is_empty() && of.iter().any(|h| h.by != self.human) => {
                    let by: BTreeSet<&str> = of.iter().map(|h| &h.by[..]).collect();
                    let by = by.into_iter().collect::<Vec<_>>().join(" and ");
                    format!("{by} hid {names}, and is not there any more")
                }
                false if who.is_empty() => format!("{}, the person here, hid {names}", self.human),
                false => format!("{who} hid {names}"),
            };
            if who.is_empty() {
                let commands = list(&of, &unhide).join("` and ");
                format!(
                    "{what}. Whether it comes back is for {} to decide: ask, and don't run \
                     {commands}` by yourself.",
                    self.human
                )
            } else {
                format!(
                    "{what}. Whether it comes back is for {who} to decide: `{CFORK} tell {who} \
                     \"...\"`."
                )
            }
        };
        by.into_iter().map(ask).collect::<Vec<_>>().join("\n")
    }

    /// Why nothing of a hidden branch is committed.
    pub fn refuse_hidden(&self, branch: &str, again: &str, me: &str) -> String {
        let targets = BTreeSet::from([Target::Branch(branch.into())]);
        let then = match self.may_unhide_all(&targets, me) {
            true => format!(" Then `{again}`."),
            false => String::new(),
        };
        format!(
            "{branch} is not in the folder{}, and only what is there can land. {}{then}",
            hidden_by(&self.hides(), &targets, me),
            self.way_back(&targets, me)
        )
    }

    /// What keeps an edit out of the folder: itself, its branch, or the like of what it builds on.
    pub fn kept_by(&self, edit: Id, hides: &[Hide]) -> BTreeSet<Target> {
        let mut on = self.model.builds_on(edit);
        on.insert(edit);
        let holds = |t: &Target| match t {
            Target::Edit(e) => on.contains(e),
            Target::Branch(b) => {
                let of = |e: &Id| self.model.edit(*e).is_some_and(|(e, _)| e.by.branch == *b);
                on.iter().any(of)
            }
        };
        hides.iter().map(|h| &h.target).filter(|t| holds(t)).cloned().collect()
    }

    /// All uncommitted work that the folder doesn't show. A hidden branch is as its agent has it,
    /// as several may have a file of the same name. Single edits are as they were among the rest.
    fn away(&self, hides: &[Hide]) -> Vec<Away> {
        let mut rest = self.model.away();
        if rest.is_empty() {
            return vec![];
        }
        let mut out = Vec::new();
        let mut add = |at: At, edits: BTreeSet<Id>, private| {
            let files = self.model.files(&at);
            let mut by_file: BTreeMap<FileId, BTreeSet<Id>> = BTreeMap::new();
            for &e in &edits {
                if let Some((edit, _)) = self.model.edit(e) {
                    by_file.entry(edit.file).or_default().insert(e);
                }
            }
            let of =
                |(path, file): (&String, &FileId)| Some((path.clone(), by_file.get(file)?.clone()));
            let by_path: BTreeMap<String, BTreeSet<Id>> = files.iter().filter_map(of).collect();
            let mut lines = self.lines_in(&at, &by_path.keys().cloned().collect());
            lines.retain(|l| edits.contains(&l.edit));
            out.push(Away { at, files, lines, edits: by_path, private });
        };
        // Branches that have no file in common are looked at in one go.
        let mut groups: Vec<(BTreeSet<String>, BTreeSet<Id>, bool)> = Vec::new();
        for hide in hides {
            let Target::Branch(branch) = &hide.target else { continue };
            let edits: BTreeSet<Id> =
                self.model.unlanded(branch).intersection(&rest).copied().collect();
            if edits.is_empty() {
                continue;
            }
            rest.retain(|e| !edits.contains(e));
            let all = self.model.land_set_of(edits.clone());
            let paths: BTreeSet<String> = all.iter().map(|&e| self.model.path_of_edit(e)).collect();
            let fits = |g: &&mut (BTreeSet<String>, BTreeSet<Id>, bool)| {
                g.2 == hide.private && g.0.is_disjoint(&paths)
            };
            if let Some(group) = groups.iter_mut().find(fits) {
                group.0.extend(paths);
                group.1.extend(edits);
            } else {
                groups.push((paths, edits, hide.private));
            }
        }
        let landed = |more: BTreeSet<Id>| {
            At::set(self.model.landed.iter().copied().chain(more), self.model.pos())
        };
        for (_, edits, private) in groups {
            add(landed(self.model.land_set_of(edits.clone())), edits, private);
        }
        if !rest.is_empty() {
            let shown = self.model.branches().filter(|b| !self.model.is_hidden(b));
            let shown = shown.flat_map(|b| self.model.unlanded(b)).collect();
            let all = self.model.land_set_of(shown);
            add(landed(all), rest, false);
        }
        out
    }

    /// All files there are, with this work as it is out of the folder.
    fn project_with<'a>(
        &'a self,
        at: &'a At,
        away: &'a Away,
        paths: BTreeSet<String>,
    ) -> Project<'a> {
        let merged = self.model.merged();
        let mut files = away.files.clone();
        files.extend(self.model.files(&merged));
        files.extend(self.model.files(at));
        let read = [&away.at, &merged, at, &away.at].map(|at| self.model.reader(at));
        let read = move |path: &str| {
            let of = if paths.contains(path) { &read[..] } else { &read[1..] };
            of.iter().find_map(|r| r.text(path))
        };
        Project::new(files, Box::new(read))
    }

    /// Adds what some edits need of hidden work. `at` is what a commit or a check of them would
    /// have, and `lack` what it lacks of the folder. What is there is nobody's need of this.
    pub fn needs_hidden(&self, set: &BTreeSet<Id>, at: &At, lack: &mut Lack) {
        // Mostly nothing is, and then this is to cost nothing.
        if set.is_empty() || self.model.away().is_empty() {
            return;
        }
        let paths = set.iter().map(|&e| self.model.path_of_edit(e)).collect();
        let mut lines = self.lines_in(at, &paths);
        lines.retain(|l| set.contains(&l.edit));
        let mut by_path: BTreeMap<&str, Vec<&Line>> = BTreeMap::new();
        for line in &lines {
            by_path.entry(&line.path).or_default().push(line);
        }
        let own = self.model.reader(at);
        lack.extend(self.look_in(at, |have, away| {
            let mut out = Found::default();
            for (path, lines) in &by_path {
                let text = own.text(path).unwrap_or_default();
                let numbers = lines.iter().map(|l| l.at).collect();
                let Some(mut asked) = asked(have.project, path, &text, &numbers) else {
                    out.hits.extend(unsure_if(away.private, have.by_name(path, &text, lines)));
                    continue;
                };
                out.absent.extend(asked.steps.iter().filter_map(|step| match step {
                    Step::File(f) | Step::Name(f, _) => Some(f.clone()),
                    _ => None,
                }));
                // Nobody can mean a method that they have never seen.
                let members = std::mem::take(&mut asked.members);
                out.hits.extend(have.answer(path, &asked));
                let asked = Asked { members, direct: asked.direct, ..Asked::default() };
                out.hits.extend(unsure_if(away.private, have.answer(path, &asked)));
            }
            out
        }));
    }

    /// Which of what a command didn't find is in hidden work.
    fn missing_hidden(&self, at: &At, all: &[Missing]) -> Lack {
        if all.is_empty() || self.model.away().is_empty() {
            return Lack::new();
        }
        self.look_in(at, |have, _| {
            let hits = all.iter().flat_map(|one| have.missing(one)).collect();
            Found { hits, ..Found::default() }
        })
    }

    /// That in words, for after a failed command.
    pub fn who_hid(&self, at: &At, all: &[Missing], me: &str) -> String {
        let lack = self.missing_hidden(at, all);
        if lack.is_empty() {
            return String::new();
        }
        let lines = some(&self.told_lack(&lack, me), 6, "\n  ", "\n  ");
        let targets = lack.into_keys().flat_map(|n| n.hidden).collect();
        format!("missing there, but in hidden work:\n  {lines}\n{}", self.way_back(&targets, me))
    }

    /// Asks each of the hidden works, and puts down what it has and neither the view nor the
    /// folder.
    fn look_in(&self, at: &At, mut ask: impl FnMut(&mut Have, &Away) -> Found) -> Lack {
        let mut lack = Lack::new();
        let hides = self.hides();
        let merged = self.model.merged();
        let mut files = self.model.files(&merged);
        files.extend(self.model.files(at));
        let shown = [at, &merged].map(|at| self.model.reader(at));
        let mut kept: BTreeMap<Id, BTreeSet<Target>> = BTreeMap::new();
        for mut away in self.away(&hides) {
            let mut lines = std::mem::take(&mut away.lines);
            // It may be a hidden branch that asks.
            if let View::Set(has) = &at.view {
                lines.retain(|l| !has.contains(&l.edit));
                away.edits.values_mut().for_each(|of| of.retain(|e| !has.contains(e)));
                away.edits.retain(|_, of| !of.is_empty());
            }
            if away.edits.is_empty() {
                continue;
            }
            let theirs = Theirs::new(lines);
            let paths = away.edits.keys().cloned().collect();
            let project = self.project_with(at, &away, paths);
            let has = |path: &str| {
                let both: Vec<String> = shown.iter().filter_map(|r| r.text(path)).collect();
                (!both.is_empty()).then(|| both.join("\n"))
            };
            let none = BTreeSet::new();
            let mut have = Have::new(&files, &has, &project, &theirs, &none);
            let Found { hits, absent } = ask(&mut have, &away);
            let mut add = |path: &String, edit: Id, name: String, sure| {
                let hidden = kept.entry(edit).or_insert_with(|| self.kept_by(edit, &hides)).clone();
                let need = Need { author: self.author_of(edit), path: path.clone(), sure, hidden };
                let name = Some(name).filter(|n| !n.is_empty());
                lack.entry(need).or_default().extend(name);
            };
            for hit in hits.into_iter().filter(|h| h.must) {
                let Line { path, edit, .. } = &theirs.lines[hit.line];
                add(path, *edit, hit.name, hit.sure);
            }
            // One that was only moved, or that is empty, has no lines.
            for path in absent.iter().filter(|p| !files.contains_key(*p)) {
                if !theirs.paths().any(|p| p == path) {
                    for &e in away.edits.get(path).into_iter().flatten() {
                        add(path, e, String::new(), true);
                    }
                }
            }
        }
        lack
    }
}

fn unsure_if(yes: bool, hits: Vec<Hit>) -> Vec<Hit> {
    hits.into_iter().map(|h| Hit { sure: h.sure && !yes, ..h }).collect()
}

/// ", hidden by hana", for the end of a line about something. Empty if it isn't.
pub fn hidden_by(hides: &[Hide], targets: &BTreeSet<Target>, me: &str) -> String {
    let of: Vec<&Hide> = hides.iter().filter(|h| targets.contains(&h.target)).collect();
    if of.iter().any(|h| h.private) {
        return ", a private attempt".into();
    }
    let by = of.iter().map(|h| if h.by == me { "you" } else { &h.by[..] });
    let by: Vec<&str> = by.collect::<BTreeSet<_>>().into_iter().collect();
    if by.is_empty() { String::new() } else { format!(", hidden by {}", by.join(" and ")) }
}
