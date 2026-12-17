//! Who uses what from which file: whether an agent's own work imports a name or a file, or sees it
//! without an import in a language that allows that. A note about a name that only looks the same
//! costs more than a missing one, so when in doubt it is no use.

use crate::code::{self, What, kind, tokens};
use crate::core::Core;
use crate::follow::{Files, Found, Place, Project, Scans, Step, dir_of};
use crate::found::module;
use crate::imports::{Import, Mod, Name, scan, uses};
use crate::missing::is_from;
use crate::model::Reader;
use crate::names;
use crate::uses::asked_about;
use cfork_core::{At, Edit, Event, FileId, Id, Kind, Why};
use std::cell::{RefCell, RefMut};
use std::collections::{BTreeMap, BTreeSet, HashMap, HashSet};
use std::sync::Arc;

#[derive(Default)]
pub struct Users {
    /// Words in the lines each branch wrote, by file. Most questions end here.
    words: BTreeMap<String, BTreeMap<FileId, BTreeSet<String>>>,
    /// Names defined by edits: in which file, by which branch.
    defs: BTreeMap<String, BTreeSet<(FileId, String)>>,
    /// Wherever an edit was made, also where there is no file any more.
    paths: BTreeSet<String>,
    answers: RefCell<Answers>,
    imports: RefCell<Imports>,
    /// What was found in the files as everybody has them. Goes with `imports`.
    scans: Scans,
}

/// The last position, and how much has landed: a hidden branch sees that, too.
type Now = (Id, usize);

/// What was found out and holds until something changes. One edit brings the same question for
/// every agent, and again when they are told.
#[derive(Default)]
struct Answers {
    at: Now,
    /// By file, name and whether it was there before: for each branch whether it uses that.
    uses: HashMap<(String, String, bool), BTreeMap<String, bool>>,
    /// Where the files of hidden branches are.
    hidden: HashMap<String, HashMap<FileId, String>>,
}

/// What the files that agents work on import. One is read again only after a change of it.
#[derive(Default)]
struct Imports {
    at: Now,
    /// For each view it was read in: a hidden branch has its own.
    of: HashMap<FileId, HashMap<Option<String>, Own>>,
    /// Where the files are. Most edits leave that as it is.
    files: Option<Arc<Files>>,
    /// The same with those that are gone, and only those.
    before: Option<(Arc<Files>, Arc<Files>)>,
}

struct Own {
    imports: Vec<Import>,
    mods: Vec<Mod>,
    /// Where they lead, once somebody asks. Files that are gone are in there as well.
    places: Option<HashSet<Place>>,
}

impl Own {
    /// Whether an import could be what gives a word its meaning. To read the file takes longer, and
    /// it has most words of its own. What sees other files without an import is always read.
    fn may_have(&self, kind: Option<code::Kind>, words: &BTreeSet<String>, word: &str) -> bool {
        match kind {
            Some(code::Kind::Js) if self.imports.is_empty() => return true,
            Some(code::Kind::Js | code::Kind::Python) => {}
            _ => return true,
        }
        self.imports.iter().any(|i| {
            let has = |n: &Name| match &n.of[..] {
                "*" => n.local.is_empty() || words.contains(&n.local),
                of => of == word || n.local == word,
            };
            i.names.is_empty() || i.names.iter().any(has)
        })
    }
}

/// What is asked about: names that a file defines, or did.
struct Question<'a> {
    path: &'a str,
    names: &'a BTreeSet<String>,
    /// What it calls them for others, as in `export default Cart`.
    given: Vec<(String, String)>,
    /// In a page, all scripts see each other's names.
    is_script: bool,
}

/// A file as a branch has it.
struct Mine<'a> {
    branch: &'a str,
    file: FileId,
    path: &'a str,
    text: &'a str,
    /// Those the branch wrote.
    lines: Vec<(usize, &'a str)>,
    /// Those of them with one of the names, or with what the file calls it.
    naming: BTreeSet<usize>,
    words: BTreeSet<String>,
}

impl Core {
    /// Those of some names defined in a file that a branch's own work uses from there. `old` is
    /// the file as it was before, for names that are gone.
    pub fn uses(
        &self,
        branch: &str,
        path: &str,
        names: &BTreeSet<String>,
        old: Option<&str>,
    ) -> BTreeSet<String> {
        let mut out = BTreeSet::new();
        if names.is_empty() || is_text(path) || self.mentions(branch, path, names).is_empty() {
            return out;
        }
        let key = |name: &String| {
            let was = old.is_some_and(|o| o.contains(&name[..]));
            (path.to_string(), name.clone(), was)
        };
        let mut new = BTreeSet::new();
        {
            let answers = self.answers();
            for name in names {
                let to = match answers.uses.get(&key(name)).and_then(|known| known.get(branch)) {
                    Some(false) => continue,
                    Some(true) => &mut out,
                    None => &mut new,
                };
                to.insert(name.clone());
            }
        }
        if new.is_empty() {
            return out;
        }
        // The others will be asked about next.
        let mut branches = self.live_branches();
        branches.insert(branch.into());
        let found = self.find_users(&branches, path, &new, old);
        let mut answers = self.answers();
        for name in new {
            let known = answers.uses.entry(key(&name)).or_default();
            let users = found.get(&name);
            known.extend(
                branches.iter().map(|b| (b.clone(), users.is_some_and(|all| all.contains(b)))),
            );
            if known[branch] {
                out.insert(name);
            }
        }
        out
    }

    /// The branches whose own files import a file, also if it has just been moved or deleted. Of
    /// agents that are still there.
    pub fn importers(&self, path: &str) -> BTreeSet<String> {
        let mut branches = self.live_branches();
        self.follow_imports(&branches);
        let is_go = kind(path) == Some(code::Kind::Go);
        let is_it = |place: &Place| match place {
            Place::File(file) => file == path,
            // In Go it is the whole package.
            Place::Dir(dir) => is_go && dir == dir_of(path),
        };
        branches.retain(|b| self.leads(b, is_it));
        branches
    }

    /// Whether a branch's own files import anything that is directly in a folder. The top is "".
    pub fn imports_from(&self, branch: &str, dir: &str) -> bool {
        self.follow_imports(&BTreeSet::from([branch.to_string()]));
        self.leads(branch, |place| match place {
            Place::File(file) => dir_of(file) == dir,
            Place::Dir(of) => of == dir,
        })
    }

    /// The files of the project that a file has something from: those it imports, those that define
    /// what others pass on to it, and those it sees without an import.
    pub fn imports_of(&self, path: &str) -> BTreeSet<String> {
        let mut out = BTreeSet::new();
        let Some(kind) = kind(path) else { return out };
        let files = self.all_files();
        let Some(&file) = files.get(path) else { return out };
        self.refresh_imports();
        let is_package = matches!(kind, code::Kind::Go | code::Kind::Rust);
        if !is_package && self.own(file, &None, path, |own| own.imports.is_empty()) {
            return out;
        }
        let project = self.project_of(&None);
        let mut add = |step: &Step| {
            if let Step::Name(file, _) | Step::File(file) = step {
                out.insert(file.clone());
            }
        };
        let is_rust = kind == code::Kind::Rust;
        let named = |parts: &[&str], depth: usize, add: &mut dyn FnMut(&Step)| {
            let Some((file, rest)) = project.rust_path(path, depth, parts, 0) else { return };
            if let Some(name) = rest.first() {
                project.look(&Place::File(file.clone()), name).1.iter().for_each(&mut *add);
            }
            add(&Step::File(file));
        };
        self.own(file, &None, path, |own| {
            for import in &own.imports {
                if is_rust && !import.from.starts_with("./") {
                    for name in &import.names {
                        named(&rust_parts(import, &name.of), import.depth, &mut add);
                    }
                    continue;
                }
                let Found::Here(place) = project.resolve(path, import) else { continue };
                for name in import.names.iter().filter(|n| n.of != "*") {
                    project.look(&place, &name.of).1.iter().for_each(&mut add);
                }
                project.files_at(&place).into_iter().for_each(|f| add(&Step::File(f)));
            }
        });
        if is_rust {
            // `crate::cart::total()`
            let text = project.text(path);
            for used in uses(kind, &tokens(path, &text)).iter().filter(|u| u.path.len() > 1) {
                named(&used.path, used.depth, &mut add);
            }
        }
        if kind == code::Kind::Go {
            project.in_dir(dir_of(path), kind).for_each(|f| add(&Step::File(f.into())));
        }
        out.remove(path);
        out
    }

    /// Takes note of what an edit wrote. For every edit, before anybody is told of it.
    pub fn learn_words(&mut self, edit: Id, path: &str) {
        let Some((e, _)) = self.model.edit(edit) else { return };
        let users = &mut self.users;
        // An answer from before this does not know of it.
        *users.answers.get_mut() = Answers::default();
        if users.paths.insert(path.into()) {
            users.imports.get_mut().before = None;
        }
        let words = users.words.entry(e.by.branch.clone()).or_default().entry(e.file).or_default();
        if is_text(path) {
            return;
        }
        for line in e.ops.iter().flat_map(|o| &o.insert).filter(|l| l.len() < 2000) {
            if let Some(name) = names::defines(path, line) {
                users.defs.entry(name).or_default().insert((e.file, e.by.branch.clone()));
            }
            let text = String::from_utf8_lossy(line);
            words.extend(names::used(path, &text).map(String::from));
        }
    }

    // ---- what there is now ----

    fn now(&self) -> Now {
        (self.model.pos(), self.model.landed.len())
    }

    fn answers(&self) -> RefMut<'_, Answers> {
        let at = self.now();
        let mut answers = self.users.answers.borrow_mut();
        if answers.at != at {
            *answers = Answers { at, ..Answers::default() };
        }
        answers
    }

    fn all_files(&self) -> Arc<Files> {
        self.refresh_imports();
        let mut all = self.users.imports.borrow_mut();
        let files = || Arc::new(self.model.files(&self.model.merged()));
        all.files.get_or_insert_with(files).clone()
    }

    /// All files there are or have been, and those that are gone.
    fn files_before(&self) -> (Arc<Files>, Arc<Files>) {
        let files = self.all_files();
        let mut all = self.users.imports.borrow_mut();
        let before = all.before.get_or_insert_with(|| {
            let base = self.model.files(&At::merged(0)).into_iter();
            let edited = self.users.paths.iter().map(|p| (p.clone(), FileId(u32::MAX)));
            let mut gone: Files = base.chain(edited).collect();
            gone.retain(|path, _| !files.contains_key(path));
            let mut every = files.clone();
            if !gone.is_empty() {
                Arc::make_mut(&mut every).extend(gone.clone());
            }
            (every, Arc::new(gone))
        });
        before.clone()
    }

    fn project_over(&self, files: Arc<Files>) -> Project<'_> {
        let reader = self.model.reader(&self.model.merged());
        let read = Box::new(move |path: &str| reader.text(path));
        Project::over(files, read).sharing(&self.users.scans)
    }

    fn live_branches(&self) -> BTreeSet<String> {
        self.agents.values().filter(|a| a.live()).map(|a| a.branch.clone()).collect()
    }

    /// The branch, if it works in a view of its own.
    fn hidden(&self, branch: &str) -> Option<String> {
        self.model.is_hidden(branch).then(|| branch.to_string())
    }

    fn view_of(&self, hidden: &Option<String>) -> At {
        hidden.as_ref().map_or_else(|| self.model.merged(), |b| self.model.home(b))
    }

    fn project_of(&self, hidden: &Option<String>) -> Project<'_> {
        if hidden.is_some() {
            return self.project(&self.view_of(hidden));
        }
        self.project_over(self.all_files())
    }

    /// Where a file is in that view.
    fn path_there(&self, hidden: &Option<String>, file: FileId) -> Option<String> {
        let Some(branch) = hidden else { return self.model.path_of(file) };
        let mut answers = self.answers();
        let files = answers.hidden.entry(branch.clone()).or_insert_with(|| {
            let files = self.model.files(&self.view_of(hidden));
            files.into_iter().map(|(path, file)| (file, path)).collect()
        });
        files.get(&file).cloned()
    }

    // ---- what own files import ----

    /// Forgets what is another by now. Where imports lead may change with every new file.
    fn refresh_imports(&self) {
        let at = self.now();
        let mut all = self.users.imports.borrow_mut();
        if all.at == at {
            return;
        }
        let mut scans = self.users.scans.borrow_mut();
        for pos in all.at.0 + 1..=at.0 {
            match self.model.event(pos) {
                Some((Event::Edit(e), _)) => {
                    match self.model.path_of(e.file) {
                        Some(path) if e.kind != Kind::Rename => drop(scans.remove(&path)),
                        _ => scans.clear(),
                    }
                    if !matches!(e.kind, Kind::Text | Kind::Binary) {
                        (all.files, all.before) = (None, None);
                    }
                    all.of.remove(&e.file);
                    if let Some(new) = self.moves_imports(e) {
                        let own = all.of.values_mut().flat_map(|v| v.values_mut());
                        let moved = own.filter(|o| {
                            new.is_empty() || o.imports.iter().any(|i| may_lead(&i.from, &new))
                        });
                        moved.for_each(|o| o.places = None);
                    }
                }
                // Hidden or shown again, and so may be any line.
                _ => {
                    scans.clear();
                    *all = Imports::default();
                }
            }
        }
        if all.at.1 != at.1 {
            all.of.values_mut().for_each(|views| views.retain(|hidden, _| hidden.is_none()));
        }
        all.at = at;
    }

    /// Whether imports in other files may lead elsewhere after an edit: those that may lead to the
    /// file with this path, or all if it is empty.
    fn moves_imports(&self, edit: &Edit) -> Option<String> {
        let path = self.model.path_of(edit.file).unwrap_or_default();
        let name = path.rsplit('/').next().unwrap_or(&path);
        let is_config = matches!(name, "package.json" | "go.mod" | "Cargo.toml")
            || name.ends_with(".json") && (name.contains("tsconfig") || name.contains("jsconfig"));
        let mut lines = edit.ops.iter().flat_map(|o| &o.insert);
        let all = Some(String::new());
        match edit.kind {
            _ if is_config => all,
            Kind::Text | Kind::Binary => {
                let mut has_mod = || lines.any(|l| memchr::memmem::find(l, b"mod ").is_some());
                all.filter(|_| name.ends_with(".rs") && has_mod())
            }
            Kind::Create if matches!(kind(&path), None | Some(code::Kind::Js)) => Some(path),
            _ => all,
        }
    }

    /// What a file imports in a view. After `refresh_imports`.
    fn own<T>(
        &self,
        file: FileId,
        hidden: &Option<String>,
        path: &str,
        then: impl FnOnce(&mut Own) -> T,
    ) -> T {
        let mut all = self.users.imports.borrow_mut();
        let views = all.of.entry(file).or_default();
        then(views.entry(hidden.clone()).or_insert_with(|| {
            let text = self.text_at(&self.view_of(hidden), path).unwrap_or_default();
            let scan = scan(path, &text);
            Own { imports: scan.imports, mods: scan.mods, places: None }
        }))
    }

    /// Finds out where the imports of these branches' own files lead, as far as it isn't known.
    fn follow_imports(&self, branches: &BTreeSet<String>) {
        self.refresh_imports();
        let mut todo: BTreeMap<Option<String>, BTreeMap<FileId, String>> = BTreeMap::new();
        for branch in branches {
            let hidden = self.hidden(branch);
            for &file in self.users.words.get(branch).into_iter().flat_map(|w| w.keys()) {
                let path = self.path_there(&hidden, file).filter(|p| kind(p).is_some());
                let Some(path) = path else { continue };
                if self.own(file, &hidden, &path, |own| own.places.is_none()) {
                    todo.entry(hidden.clone()).or_default().insert(file, path);
                }
            }
        }
        if todo.is_empty() {
            return;
        }
        let (every, gone) = self.files_before();
        let before = (!gone.is_empty()).then(|| (self.project_over(every), gone));
        for (hidden, files) in todo {
            let project = self.project_of(&hidden);
            for (file, path) in files {
                self.own(file, &hidden, &path, |own| {
                    own.places = Some(places(&project, before.as_ref(), &path, own));
                });
            }
        }
    }

    /// Whether an import in a branch's own files leads to such a place. After `follow_imports`.
    fn leads(&self, branch: &str, is_it: impl Fn(&Place) -> bool) -> bool {
        let hidden = self.hidden(branch);
        let all = self.users.imports.borrow();
        let files = self.users.words.get(branch).into_iter().flat_map(|w| w.keys());
        let mut own = files.filter_map(|f| all.of.get(f)?.get(&hidden)?.places.as_ref());
        own.any(|places| places.iter().any(&is_it))
    }

    // ---- who uses a name ----

    /// The own files of a branch with lines that may have to do with these names, and what to look
    /// for there: the names, and what the file calls them if it imports them under another one.
    fn mentions(
        &self,
        branch: &str,
        path: &str,
        names: &BTreeSet<String>,
    ) -> Vec<(FileId, String, BTreeSet<String>)> {
        let Some(files) = self.users.words.get(branch) else { return vec![] };
        self.refresh_imports();
        let (hidden, target) = (self.hidden(branch), kind(path));
        let mut out = Vec::new();
        for (&file, words) in files.iter().filter(|(_, words)| !words.is_empty()) {
            let found = names.iter().filter(|n| words.contains(*n));
            let mut found: BTreeSet<String> = found.cloned().collect();
            if found.is_empty() && target.is_none() {
                continue;
            }
            let Some(own) = self.path_there(&hidden, file) else { continue };
            if target.is_some() && kind(&own) == target {
                let is_same = own == path;
                self.own(file, &hidden, &own, |own| {
                    found.retain(|n| is_same || own.may_have(target, words, n));
                    let from = own.imports.iter().filter(|i| is_from(&i.from, path));
                    let other = from.flat_map(|i| &i.names).filter(|n| n.of != n.local);
                    let other = other.filter(|n| n.of != "*" && words.contains(&n.local));
                    found.extend(other.map(|n| n.local.clone()));
                });
            }
            if !found.is_empty() && fits(&own, path) {
                out.push((file, own, found));
            }
        }
        out
    }

    /// By name, the branches that use it.
    fn find_users(
        &self,
        branches: &BTreeSet<String>,
        path: &str,
        names: &BTreeSet<String>,
        old: Option<&str>,
    ) -> BTreeMap<String, BTreeSet<String>> {
        let mut out: BTreeMap<String, BTreeSet<String>> = BTreeMap::new();
        let text = self.text_at(&self.model.merged(), path);
        let Some(now) = text.as_deref().or(old) else { return out };
        let mut given = scan(path, now).given;
        given.extend(old.into_iter().flat_map(|old| scan(path, old).given));
        let question = Question { path, names, given, is_script: is_script(path, now) };
        // What most of them have in front of them is the same.
        let mut views: BTreeMap<Option<String>, (Reader<'_>, Project<'_>)> = BTreeMap::new();
        for branch in branches {
            let mentions = self.mentions(branch, path, names);
            if mentions.is_empty() {
                continue;
            }
            let hidden = self.hidden(branch);
            let (reader, project) = views.entry(hidden.clone()).or_insert_with(|| {
                let reader = self.model.reader(&self.view_of(&hidden));
                (reader, self.project_of(&hidden).about(path, old))
            });
            let is_own = |why: &Why| {
                let mut edits = std::iter::once(&why.edit).chain(&why.also);
                edits.any(|&e| self.model.edit(e).is_some_and(|(e, _)| e.by.branch == *branch))
            };
            for (file, own, words) in mentions {
                let found = reader.blame(&own).filter(|f| !f.0.contains(&0));
                let Some((text, blame)) = found else { continue };
                let text = String::from_utf8_lossy(&text);
                let lines = text.split('\n').enumerate().filter(|(_, l)| l.len() < 2000);
                let lines: Vec<(usize, &str)> =
                    lines.filter(|(n, _)| blame.get(*n).is_some_and(is_own)).collect();
                let has_one = |line: &str| names::words(line).any(|w| words.contains(w));
                let naming: BTreeSet<usize> =
                    lines.iter().filter(|(_, l)| has_one(l)).map(|(n, _)| *n).collect();
                if naming.is_empty() {
                    continue;
                }
                let mine = Mine { branch, file, path: &own, text: &text, lines, naming, words };
                for name in self.names_taken(&question, project, &mine) {
                    out.entry(name.clone()).or_default().insert(branch.clone());
                }
            }
        }
        out
    }

    /// The names that a branch's lines in one file have from the file in question.
    fn names_taken<'a>(
        &self,
        question: &Question<'a>,
        project: &Project,
        mine: &Mine,
    ) -> Vec<&'a String> {
        let names = question.names.iter();
        if mine.path == question.path {
            // Whoever wrote it knows what it is.
            let wrote = |name: &String| {
                let defs = self.users.defs.get(name);
                defs.is_some_and(|d| d.contains(&(mine.file, mine.branch.to_string())))
            };
            return names.filter(|n| !wrote(n) && uses_here(mine, n)).collect();
        }
        let (own, target) = (kind(mine.path), kind(question.path));
        if own.is_none() || target.is_none() {
            return names.filter(|n| self.seems_used(question, mine, n)).collect();
        }
        let names_of = Some(&mine.words);
        let Some(asked) = asked_about(project, mine.path, mine.text, &mine.naming, names_of) else {
            return vec![];
        };
        let takes = |name: &str| {
            let step = Step::Name(question.path.into(), name.into());
            let is_it = |u: &(String, String)| u.1 == name && is_from(&u.0, question.path);
            asked.steps.contains(&step) || asked.unclear.iter().any(is_it)
        };
        // "default" may be anything, unless the file says what.
        let also = |name: &String| question.given.iter().any(|g| g.1 == *name && takes(&g.0));
        let scripts = question.is_script && is_script(mine.path, mine.text);
        let is_used = |name: &&String| {
            takes(name) || also(name) || scripts && self.seems_used(question, mine, name)
        };
        names.filter(is_used).collect()
    }

    /// The same where nobody can follow the imports: the name is only defined there, as far as we
    /// know, and either it is no ordinary word or the lines name the file as well.
    fn seems_used(&self, question: &Question, mine: &Mine, name: &str) -> bool {
        let is_only = self.users.defs.get(name).is_none_or(|at| {
            let files: BTreeSet<FileId> = at.iter().map(|d| d.0).collect();
            files.len() < 2 && at.iter().all(|d| d.1 != mine.branch)
        });
        let stem = module(question.path);
        let says_file = || {
            let is_plain = names::words(stem).next() == Some(stem);
            mine.lines.iter().any(|(_, line)| match is_plain {
                true => names::words(line).any(|w| w == stem),
                false => !stem.is_empty() && line.contains(stem),
            })
        };
        is_only && is_used(mine, name) && (!names::is_word(name) || says_file())
    }
}

/// Whether one of the lines has a name as code, other than to define it.
fn is_used(mine: &Mine, name: &str) -> bool {
    let mut naming = mine.lines.iter().filter(|(n, _)| mine.naming.contains(n));
    naming.any(|(_, line)| {
        names::used(mine.path, line).any(|w| w == name)
            && names::defines(mine.path, line.as_bytes()).as_deref() != Some(name)
    })
}

/// Whether lines of a file use what the same file defines.
fn uses_here(mine: &Mine, name: &str) -> bool {
    let Some(kind) = kind(mine.path) else { return is_used(mine, name) };
    let all: Vec<&str> = mine.text.split('\n').collect();
    let mut found = false;
    for used in uses(kind, &tokens(mine.path, mine.text)) {
        let is_own = used.path.first().is_some_and(|f| matches!(*f, "self" | "this" | "Self"));
        let part = used.path.get(1).or(used.members.first());
        if used.path.first() == Some(&name) {
            let line = all.get(used.line).map_or(&b""[..], |l| l.as_bytes());
            if used.is_new && names::defines(mine.path, line).as_deref() != Some(name) {
                // Something else has the same name in there.
                return false;
            }
            found |= !used.is_new && mine.naming.contains(&used.line);
        } else if is_own && part == Some(&name) {
            found |= mine.naming.contains(&used.line);
        }
    }
    found
}

/// The path that `use` gives one of its names.
fn rust_parts<'a>(import: &'a Import, of: &'a str) -> Vec<&'a str> {
    import.from.split("::").chain([of]).filter(|p| !matches!(*p, "" | "*")).collect()
}

/// Where an import leads, and whether that is all of it.
fn lead(project: &Project, path: &str, import: &Import) -> (Vec<Place>, bool) {
    let kind = kind(path);
    let (mut out, mut sure) = (Vec::new(), true);
    if kind == Some(code::Kind::Rust) && !import.from.starts_with("./") {
        for name in &import.names {
            match project.rust_path(path, import.depth, &rust_parts(import, &name.of), 0) {
                // With more than a name left, a module on the way is missing.
                Some((file, rest)) => {
                    sure &= rest.len() < 2;
                    out.push(Place::File(file));
                }
                None => sure = false,
            }
        }
        return (out, sure);
    }
    let Found::Here(place) = project.resolve(path, import) else { return (out, false) };
    out.extend(import.names.iter().filter_map(|n| project.module_in(&place, &n.of)));
    // A name that a package of Python doesn't have as a module may have been one.
    sure = kind != Some(code::Kind::Python) || out.len() == import.names.len();
    out.push(place);
    (out, sure)
}

/// Where all imports of a file lead. `before` has the files that are gone as well, and which those
/// are, for imports that lead nowhere any more.
fn places(
    project: &Project,
    before: Option<&(Project, Arc<Files>)>,
    path: &str,
    own: &Own,
) -> HashSet<Place> {
    let mut out = HashSet::new();
    for import in &own.imports {
        let (found, sure) = lead(project, path, import);
        out.extend(found);
        if let Some((before, gone)) = before.filter(|_| !sure) {
            let is_gone = |p: &Place| matches!(p, Place::File(file) if gone.contains_key(file));
            out.extend(lead(before, path, import).0.into_iter().filter(is_gone));
        }
    }
    for one in &own.mods {
        let was = || before.and_then(|(before, _)| before.rust_child(path, &one.name));
        out.extend(project.rust_child(path, &one.name).or_else(was).map(Place::File));
    }
    out.remove(&Place::File(path.into()));
    out
}

/// Whether an import may lead to a file of JavaScript, going by its last part: `./cart`,
/// `./cart.js`, or `./cart` for `cart/index.ts`. With `..` nobody can tell from that.
fn may_lead(from: &str, path: &str) -> bool {
    let start = |part: &str| part.split('.').next().unwrap_or(part).to_string();
    let mut parts = path.rsplit('/');
    let (name, dir) = (parts.next().unwrap_or(path), parts.next().unwrap_or_default());
    let last = start(from.trim_end_matches('/').rsplit('/').next().unwrap_or(from));
    last.is_empty() || last == start(name) || last == start(dir)
}

fn extension(path: &str) -> &str {
    let name = path.rsplit('/').next().unwrap_or(path);
    name.rsplit_once('.').map_or("", |n| n.1)
}

/// Documents and data define nothing that anybody uses, and use nothing.
fn is_text(path: &str) -> bool {
    const TEXTS: &[&str] = &[
        "md", "markdown", "txt", "rst", "adoc", "json", "jsonc", "json5", "yaml", "yml", "toml",
        "lock", "csv", "tsv", "svg", "xml", "ini", "cfg", "conf", "log", "css", "scss", "less",
    ];
    TEXTS.contains(&&extension(path).to_ascii_lowercase()[..])
}

/// Whether code in one file can have to do with code in the other at all, going by their names.
fn fits(own: &str, path: &str) -> bool {
    const PAGES: &[&str] = &["html", "htm", "xhtml", "erb", "ejs", "hbs", "twig", "jinja", "j2"];
    if is_text(own) || is_text(path) {
        return false;
    }
    if own == path {
        return true;
    }
    let kinds = (kind(own), kind(path));
    if let (Some(a), Some(b)) = kinds {
        return a == b;
    }
    let (a, b) = (extension(own), extension(path));
    let is_page = |e: &str| PAGES.contains(&e) || e == "php";
    let js = Some(code::Kind::Js);
    // Two pages don't see each other's scripts.
    if PAGES.contains(&a) || PAGES.contains(&b) || js == kinds.0 || js == kinds.1 {
        return is_page(a) && js == kinds.1 || is_page(b) && js == kinds.0;
    }
    let family = |e: &str| match e {
        "c" | "h" | "cc" | "cpp" | "cxx" | "hh" | "hpp" | "hxx" | "m" | "mm" => "c".to_string(),
        "java" | "kt" | "kts" | "scala" | "groovy" => "java".to_string(),
        e => e.to_string(),
    };
    !a.is_empty() && family(a) == family(b)
}

/// A script that neither imports nor exports anything, as pages load them.
fn is_script(path: &str, text: &str) -> bool {
    let says = |t: &code::Token| {
        t.what == What::Name
            && matches!(t.text, "import" | "export" | "require" | "module" | "exports")
    };
    kind(path) == Some(code::Kind::Js) && !tokens(path, text).iter().any(says)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn list<'a>(paths: impl Iterator<Item = &'a str>) -> Files {
        paths.map(|p| (p.to_string(), FileId(0))).collect()
    }

    /// A project with some files gone, and what the imports of one of them lead to.
    fn led(files: &[(&str, &str)], gone: &[&str], path: &str) -> Vec<String> {
        let all: HashMap<String, String> =
            files.iter().map(|(p, t)| (p.to_string(), t.to_string())).collect();
        let names = || files.iter().map(|f| f.0);
        let read = || Box::new(|p: &str| all.get(p).cloned());
        let project = Project::new(list(names()), read());
        let every = list(names().chain(gone.iter().copied()));
        let before = (Project::new(every, read()), Arc::new(list(gone.iter().copied())));
        let scan = scan(path, &all[path]);
        let own = Own { imports: scan.imports, mods: scan.mods, places: None };
        let place = |place| match place {
            Place::File(file) => file,
            Place::Dir(dir) => format!("{dir}/"),
        };
        let found = places(&project, Some(&before), path, &own);
        found.into_iter().map(place).collect::<BTreeSet<_>>().into_iter().collect()
    }

    #[test]
    fn imports_lead_to_files_that_are_there_or_were() {
        let text = "import { a } from './a';\nimport b from './b';\nimport c from './c';\n";
        // What `./b` finds now is not what is gone.
        let files = [("src/page.ts", text), ("src/a.ts", ""), ("src/b/index.ts", "")];
        let found = led(&files, &["src/b.ts", "src/c.ts", "src/d.ts"], "src/page.ts");
        assert_eq!(found, ["src/a.ts", "src/b/index.ts", "src/c.ts"]);
        let files = [
            ("shop/page.py", "from shop import cart, price\nimport shop.tax\n"),
            ("shop/__init__.py", ""),
            ("shop/cart.py", ""),
        ];
        let found = led(&files, &["shop/price.py", "shop/tax.py", "shop/old.py"], "shop/page.py");
        assert_eq!(found, ["shop/__init__.py", "shop/cart.py", "shop/price.py", "shop/tax.py"]);
        let files = [
            ("Cargo.toml", "[package]\nname = \"shop\"\n"),
            ("src/lib.rs", "mod cart;\nmod page;\nmod price;\n"),
            ("src/page.rs", "use crate::cart::Cart;\nuse crate::price::total;\nuse std::fs;\n"),
            ("src/cart.rs", "pub struct Cart;\n"),
        ];
        let found = led(&files, &["src/price.rs"], "src/page.rs");
        assert_eq!(found, ["src/cart.rs", "src/lib.rs", "src/price.rs"]);
        let found = led(&files, &["src/price.rs"], "src/lib.rs");
        assert_eq!(found, ["src/cart.rs", "src/page.rs", "src/price.rs"]);
        let files = [
            ("go.mod", "module x.org/shop\n"),
            ("page/page.go", "package page\n\nimport \"x.org/shop/cart\"\n"),
            ("cart/cart.go", "package cart\n"),
        ];
        assert_eq!(led(&files, &[], "page/page.go"), ["cart/"]);
    }

    #[test]
    fn a_new_file_that_an_import_may_lead_to() {
        for (from, path) in [
            ("./cart", "src/cart.ts"),
            ("./cart.js", "src/cart.ts"),
            ("@/lib/cart.types", "src/lib/cart.types.ts"),
            ("../cart", "src/cart/index.ts"),
            ("..", "src/index.ts"),
            ("./", "src/index.ts"),
            ("@shop/cart", "packages/cart/index.ts"),
        ] {
            assert!(may_lead(from, path), "{from} {path}");
        }
        assert!(!may_lead("./cart", "src/price.ts"));
        assert!(!may_lead("react", "src/cart/index.ts"));
    }

    #[test]
    fn names_of_the_same_file() {
        let here = |path: &str, text: &str, lines: &[usize]| {
            let mine = Mine {
                branch: "ann",
                file: FileId(0),
                path,
                text,
                lines: text.split('\n').enumerate().filter(|l| lines.contains(&l.0)).collect(),
                naming: lines.iter().copied().collect(),
                words: BTreeSet::from(["total".into()]),
            };
            uses_here(&mine, "total")
        };
        assert!(here("a.py", "def total(a):\n    pass\nprint(total(1))", &[2]));
        assert!(!here("a.py", "def total(a):\n    pass\nprint(total(1))", &[0]));
        assert!(here("a.ts", "class A {\n  total() {}\n  b() {\n    this.total();\n", &[3]));
        assert!(!here("a.ts", "function total() {}\ncart.total();\n", &[1]));
        assert!(!here(
            "a.ts",
            "function total() {}\nfunction b() {\n  const total = 1;\n  c(total);\n}",
            &[3]
        ));
        assert!(here("a.rs", "fn total() {}\nfn b() {\n    total();\n}", &[2]));
        assert!(!here("a.rs", "// the total\nfn total() {}", &[0]));
        assert!(here("A.java", "int total() {}\nint b = total();", &[1]));
    }

    #[test]
    fn which_files_can_have_to_do_with_each_other() {
        for (own, path) in [
            ("a.ts", "b.vue"),
            ("a.html", "b.js"),
            ("a.js", "b.html"),
            ("a.cpp", "b.h"),
            ("A.kt", "B.java"),
            ("a.php", "b.php"),
            ("a.html", "a.html"),
        ] {
            assert!(fits(own, path), "{own} {path}");
        }
        for (own, path) in [
            ("a.py", "b.ts"),
            ("a.html", "b.html"),
            ("a.html", "b.py"),
            ("a.md", "b.md"),
            ("a.ts", "b.md"),
            ("a.php", "b.java"),
            ("Makefile", "Dockerfile"),
            ("a.yaml", "b.yaml"),
        ] {
            assert!(!fits(own, path), "{own} {path}");
        }
        assert!(is_script("a.js", "function a() {}\n// import\n"));
        assert!(!is_script("a.js", "export const a = 1;\n"));
        assert!(!is_script("a.js", "const a = require('a');\n"));
        assert!(!is_script("a.py", "a = 1\n"));
    }
}
