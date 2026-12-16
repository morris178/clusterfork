//! Where the imports of a file lead, in JavaScript, Python, Go and Rust: to a file of the project,
//! to a package from elsewhere, or nobody knows. Only the files of a view are asked, never the
//! compiler, the disk or what is installed.

use crate::deep::built::{self, Built};
use crate::deep::code::{Kind, What, kind, tokens};
use crate::deep::imports::{Import, Mod, Scan, scan};
use crate::deep::macros::{Macro, macros};
use crate::deep::outline::{Access, Outline, outline};
use cfork_core::FileId;
use serde_json::Value;
use std::cell::{OnceCell, RefCell};
use std::collections::{BTreeMap, BTreeSet, HashMap};
use std::rc::Rc;

#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub enum Place {
    File(String),
    /// A package in Go, or one in Python without an `__init__.py`.
    Dir(String),
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Found {
    Here(Place),
    /// In a package from elsewhere, or nowhere.
    Elsewhere,
    Unknown,
}

/// On the way to a definition. Of lines that pass a name on: what they call it there, or what
/// they take it from if they don't name it.
#[derive(Clone, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum Step {
    /// This name in this file.
    Name(String, String),
    /// These lines of a file, which pass it on.
    Lines(String, (usize, usize), String),
    File(String),
    /// A method, a field or the like: the file of its type, what that is called there, and what
    /// it is called itself. Types from elsewhere have no file.
    Part(String, String, String),
}

/// The text of a file.
pub type Read<'a> = Box<dyn Fn(&str) -> Option<String> + 'a>;

/// What was found, by where and the name.
type Looked = HashMap<(Place, String), Rc<(bool, Vec<Step>)>>;

/// In which lines of a file each of its names is.
pub type Names = HashMap<String, Vec<usize>>;

/// What the macros that a file can see write, by their names.
type Macros = HashMap<String, Rc<Macro>>;

pub struct Project<'a> {
    files: BTreeMap<String, FileId>,
    read: Read<'a>,
    scans: RefCell<HashMap<String, Rc<Scan>>>,
    texts: RefCell<HashMap<String, Rc<str>>>,
    /// By the directory and what is imported there.
    found: RefCell<HashMap<(String, String), Found>>,
    dirs: OnceCell<BTreeSet<String>>,
    /// What `anywhere` found.
    tails: RefCell<HashMap<String, Option<String>>>,
    looked: RefCell<Looked>,
    aliases: RefCell<HashMap<String, Rc<Vec<Alias>>>>,
    /// Packages of the project by name, with their directory, and those they get from elsewhere.
    packages: OnceCell<(BTreeMap<String, String>, BTreeSet<String>)>,
    /// The same in Go and Rust: the module and its directory, the crate and its first file.
    modules: OnceCell<Vec<(String, String)>>,
    crates: OnceCell<BTreeMap<String, String>>,
    outlines: RefCell<HashMap<String, Rc<Outline>>>,
    names: RefCell<HashMap<String, Rc<Names>>>,
    /// Of the Rust files that have some: which macros.
    macros: RefCell<HashMap<String, Rc<Macros>>>,
    /// The files with a `macro_rules!`.
    with_macros: OnceCell<Vec<String>>,
    /// The files that have an `impl` for something of this name.
    impls: RefCell<HashMap<String, Rc<Vec<Rc<str>>>>>,
}

/// In no more files than this anybody looks for a macro or what a type can do.
const FILES: usize = 400;

/// One of the `paths` in a `tsconfig.json`, or its `baseUrl`.
struct Alias {
    before: String,
    /// `None` if it stands for one thing only.
    after: Option<String>,
    to: Vec<String>,
}

fn dir_of(path: &str) -> &str {
    path.rsplit_once('/').map_or("", |p| p.0)
}

fn name_of(path: &str) -> &str {
    path.rsplit('/').next().unwrap_or(path)
}

/// A path below a directory, with its dots worked out. `None` if it leads out of the project.
fn join(dir: &str, path: &str) -> Option<String> {
    let mut parts: Vec<&str> = dir.split('/').filter(|p| !p.is_empty()).collect();
    for part in path.split('/') {
        match part {
            "" | "." => {}
            ".." => drop(parts.pop()?),
            part => parts.push(part),
        }
    }
    Some(parts.join("/"))
}

/// A directory and all above it, the nearest first.
fn up(dir: &str) -> impl Iterator<Item = &str> {
    let mut next = Some(dir);
    std::iter::from_fn(move || {
        let now = next?;
        next = (!now.is_empty()).then(|| dir_of(now));
        Some(now)
    })
}

impl<'a> Project<'a> {
    pub fn new(files: BTreeMap<String, FileId>, read: Read<'a>) -> Self {
        Project {
            files,
            read,
            scans: RefCell::default(),
            texts: RefCell::default(),
            found: RefCell::default(),
            dirs: OnceCell::new(),
            tails: RefCell::default(),
            looked: RefCell::default(),
            aliases: RefCell::default(),
            packages: OnceCell::new(),
            modules: OnceCell::new(),
            crates: OnceCell::new(),
            outlines: RefCell::default(),
            names: RefCell::default(),
            macros: RefCell::default(),
            with_macros: OnceCell::new(),
            impls: RefCell::default(),
        }
    }

    pub fn file(&self, path: &str) -> Option<FileId> {
        self.files.get(path).copied()
    }

    fn has_file(&self, path: &str) -> bool {
        self.files.contains_key(path)
    }

    /// The files below a directory, at any depth.
    fn below<'s>(&'s self, dir: &str) -> impl Iterator<Item = &'s str> + use<'s> {
        let start = if dir.is_empty() { String::new() } else { format!("{dir}/") };
        let all = self.files.range(start.clone()..).map(|(p, _)| &p[..]);
        all.take_while(move |p| p.starts_with(&start))
    }

    /// The files in a directory that are of one kind.
    pub fn in_dir<'s>(&'s self, dir: &'s str, of: Kind) -> impl Iterator<Item = &'s str> {
        self.below(dir).filter(move |p| dir_of(p) == dir && kind(p) == Some(of))
    }

    pub fn of_kind(&self, of: Kind) -> impl Iterator<Item = &str> {
        self.files.keys().map(|p| &p[..]).filter(move |p| kind(p) == Some(of))
    }

    pub fn scan(&self, path: &str) -> Rc<Scan> {
        if let Some(known) = self.scans.borrow().get(path) {
            return known.clone();
        }
        let new = Rc::new(scan(path, &self.text(path)));
        self.scans.borrow_mut().insert(path.into(), new.clone());
        new
    }

    pub fn lines_with(&self, path: &str) -> Rc<Names> {
        if let Some(known) = self.names.borrow().get(path) {
            return known.clone();
        }
        let (mut new, text) = (Names::new(), self.text(path));
        for token in tokens(path, &text).iter().filter(|t| t.what == What::Name) {
            if let Some(lines) = new.get_mut(token.text) {
                lines.push(token.line);
            } else {
                new.insert(token.text.into(), vec![token.line]);
            }
        }
        let new = Rc::new(new);
        self.names.borrow_mut().insert(path.into(), new.clone());
        new
    }

    /// What a file says about types, as the project has it.
    pub fn outline(&self, path: &str) -> Rc<Outline> {
        if let Some(known) = self.outlines.borrow().get(path) {
            return known.clone();
        }
        let new = Rc::new(self.outline_of(path, &self.text(path), &BTreeSet::new()).0);
        self.outlines.borrow_mut().insert(path.into(), new.clone());
        new
    }

    /// The same of another version of it, with the methods and fields that some lines use.
    pub fn outline_of(
        &self,
        path: &str,
        text: &str,
        lines: &BTreeSet<usize>,
    ) -> (Outline, Vec<Access>) {
        let own: OnceCell<Macros> = OnceCell::new();
        let plain = |all: HashMap<String, Macro>| {
            all.into_iter().map(|(name, one)| (name, Rc::new(one))).collect()
        };
        let find = |name: &str| {
            let own = own.get_or_init(|| plain(macros(path, text)));
            own.get(name).cloned().or_else(|| self.macro_of(path, name))
        };
        outline(path, text, &find, lines)
    }

    /// A macro from another file. They need no import, so it is the one that is called so.
    fn macro_of(&self, path: &str, name: &str) -> Option<Rc<Macro>> {
        self.macro_at(path, name).map(|(_, found)| found)
    }

    /// The same with the file that has it.
    fn macro_at(&self, path: &str, name: &str) -> Option<(String, Rc<Macro>)> {
        let files = self.with_macros.get_or_init(|| {
            let all = self.of_kind(Kind::Rust).filter(|f| self.text(f).contains("macro_rules!"));
            all.take(FILES).map(String::from).collect()
        });
        files.iter().filter(|f| *f != path).find_map(|file| {
            let known = self.macros.borrow().get(file).cloned();
            let all = known.unwrap_or_else(|| {
                let all = macros(file, &self.text(file)).into_iter();
                let all = Rc::new(all.map(|(name, one)| (name, Rc::new(one))).collect());
                self.macros.borrow_mut().insert(file.clone(), Rc::clone(&all));
                all
            });
            all.get(name).map(|found| (file.clone(), Rc::clone(found)))
        })
    }

    /// Whether a file of Rust defines a name, also by a macro. Then what that is goes to `out`.
    fn rust_defines(&self, file: &str, name: &str, out: &mut Vec<Step>) -> bool {
        if self.scan(file).defines.contains(name) {
            return true;
        }
        let outline = self.outline(file);
        let Some(made) = outline.made.iter().find(|m| m.name == name) else { return false };
        if let Some(by) = &made.by {
            let own = self.scan(file).defines.contains(by);
            let at = if own { Some(file.into()) } else { self.macro_at(file, by).map(|m| m.0) };
            out.extend(at.map(|at| Step::Name(at, by.clone())));
        }
        true
    }

    /// The files in which something is written for a type of this name: an `impl` in Rust, and
    /// the methods in Go, which are in the same directory.
    pub fn impls(&self, file: &str, name: &str) -> Vec<Rc<str>> {
        let go = kind(file) == Some(Kind::Go);
        let dir = if go { dir_of(file) } else { "" };
        let key = format!("{dir}:{name}");
        if let Some(known) = self.impls.borrow().get(&key) {
            return known.to_vec();
        }
        let mut out: Vec<Rc<str>> = Vec::new();
        let has = |f: &&str| {
            let text = self.text(f);
            text.contains(name) && text.contains(if go { "func (" } else { "impl" })
        };
        if go {
            out.extend(self.in_dir(dir, Kind::Go).filter(has).map(Rc::from));
        } else {
            let last = name.split("::").next().unwrap_or(name);
            let is_for = |f: &&str| {
                self.outline(f).impls.iter().any(|i| crate::deep::types::is_for(&i.of, last))
            };
            let all = self.of_kind(Kind::Rust).take(FILES).filter(has);
            out.extend(all.filter(is_for).map(Rc::from));
        }
        self.impls.borrow_mut().insert(key, Rc::new(out.clone()));
        out
    }

    /// Where a name of a module is defined: in which file and how it is called there, or which
    /// module it is.
    pub fn home(&self, place: &Place, name: &str) -> Option<(Place, Option<String>)> {
        let found = self.look(place, name);
        if !found.0 {
            return None;
        }
        match found.1.last()? {
            Step::Name(file, name) => {
                let scan = self.scan(file);
                let given = scan.given.iter().find(|g| g.0 == *name);
                let name = given.map_or(name, |g| &g.1).clone();
                Some((Place::File(file.clone()), Some(name)))
            }
            Step::File(file) => Some((Place::File(file.clone()), None)),
            _ => None,
        }
    }

    pub fn text(&self, path: &str) -> Rc<str> {
        if let Some(known) = self.texts.borrow().get(path) {
            return known.clone();
        }
        let new: Rc<str> = (self.read)(path).unwrap_or_default().into();
        self.texts.borrow_mut().insert(path.into(), new.clone());
        new
    }

    // ---- where an import leads ----

    pub fn resolve(&self, path: &str, import: &Import) -> Found {
        if kind(path) == Some(Kind::Rust) {
            return self.rust(path, import);
        }
        let key = (dir_of(path).to_string(), import.from.clone());
        if let Some(known) = self.found.borrow().get(&key) {
            return known.clone();
        }
        let found = match kind(path) {
            // `//go:embed page.html`
            Some(Kind::Go) if import.from.starts_with("./") => {
                let file = join(&key.0, &key.1).filter(|p| self.has_file(p));
                file.map_or(Found::Elsewhere, |f| Found::Here(Place::File(f)))
            }
            Some(Kind::Js) => self.js(&key.0, &key.1),
            Some(Kind::Python) => self.python(&key.0, &key.1),
            Some(Kind::Go) => self.go(&key.1),
            _ => Found::Unknown,
        };
        self.found.borrow_mut().insert(key, found.clone());
        found
    }

    /// As bundlers and TypeScript find a file, which may be there under another extension.
    fn pick(&self, path: &str) -> Option<String> {
        const KINDS: [&str; 13] = [
            "ts", "tsx", "js", "jsx", "mjs", "cjs", "mts", "cts", "json", "d.ts", "vue", "svelte",
            "astro",
        ];
        if !path.is_empty() && self.has_file(path) {
            return Some(path.into());
        }
        let (bare, kinds): (_, &[&str]) = match path.rsplit_once('.') {
            Some((bare, "js")) => (bare, &["ts", "tsx", "d.ts"]),
            Some((bare, "jsx")) => (bare, &["tsx"]),
            Some((bare, "cjs")) => (bare, &["cts"]),
            Some((bare, "mjs")) => (bare, &["mts"]),
            _ => (path, &[]),
        };
        let source = kinds.iter().map(|k| format!("{bare}.{k}"));
        let file = KINDS.iter().map(|k| format!("{path}.{k}"));
        let index = KINDS.iter().filter_map(|k| join(path, &format!("index.{k}")));
        source.chain(file).chain(index).find(|p| self.has_file(p))
    }

    fn js(&self, dir: &str, from: &str) -> Found {
        let here = |file: String| Found::Here(Place::File(file));
        let from = from.split('?').next().unwrap_or(from);
        if from.starts_with("./") || from.starts_with("../") || matches!(from, "." | "..") {
            let file = join(dir, from).and_then(|p| self.pick(&p));
            return file.map_or(Found::Elsewhere, here);
        }
        for alias in self.aliases(dir).iter() {
            let middle = match &alias.after {
                None => (from == alias.before).then_some(""),
                Some(after) => {
                    from.strip_prefix(&alias.before[..]).and_then(|r| r.strip_suffix(&after[..]))
                }
            };
            let Some(middle) = middle else { continue };
            let to = alias.to.iter().filter_map(|t| join("", &t.replacen('*', middle, 1)));
            if let Some(file) = to.into_iter().find_map(|p| self.pick(&p)) {
                return here(file);
            }
        }
        let (ours, others) = self.packages();
        let mut names = from.splitn(3, '/');
        let first = names.next().unwrap_or_default();
        let name = match names.next().filter(|_| from.starts_with('@')) {
            Some(second) => format!("{first}/{second}"),
            None => first.to_string(),
        };
        if let Some(dir) = ours.get(&name) {
            let rest = from[name.len()..].trim_start_matches('/');
            return self.in_package(dir, rest).map_or(Found::Unknown, here);
        }
        if others.contains(&name) || from.starts_with("node:") || NODE.contains(&first) {
            return Found::Elsewhere;
        }
        // "@/cart/total" for "src/cart/total.ts", as the settings of a bundler may say.
        let tail = from.split_once('/').filter(|_| from.starts_with(['@', '~', '#', '$']));
        match tail.and_then(|(_, tail)| self.anywhere(tail)) {
            Some(file) => here(file),
            None => Found::Unknown,
        }
    }

    /// The nearest directory above that has a file of this name.
    fn near(&self, dir: &str, name: &str) -> Option<String> {
        up(dir).find(|d| join(d, name).is_some_and(|p| self.has_file(&p))).map(String::from)
    }

    /// The files that an import may mean of which only a part of the path is fixed.
    pub fn built(&self, path: &str, of: &Built) -> Vec<String> {
        let Some(kind) = kind(path) else { return vec![] };
        let Some((folder, rest)) = built::folder(kind, &of.path) else { return vec![] };
        let Some(folder) = self.folder(kind, dir_of(path), &folder) else { return vec![] };
        let fixed = |text: &str| if of.is_glob { text.to_string() } else { globset::escape(text) };
        let rest: Vec<String> = rest.split('*').map(fixed).collect();
        let glob = format!("{}/{}", globset::escape(&folder), rest.join("*"));
        let glob = globset::GlobBuilder::new(&glob).literal_separator(of.is_glob).build();
        let Ok(glob) = glob.map(|g| g.compile_matcher()) else { return vec![] };
        let bare = |file: &str| file.rsplit_once('.').map_or(file, |f| f.0).to_string();
        let fits = |file: &&str| match kind {
            _ if *file == path => false,
            Kind::Python => {
                let module = bare(file);
                let module = module.strip_suffix("/__init__").unwrap_or(&module);
                crate::deep::code::kind(file) == Some(kind) && glob.is_match(module)
            }
            Kind::Js if !of.is_glob && crate::deep::code::kind(file) == Some(kind) => {
                let module = bare(file);
                glob.is_match(file)
                    || glob.is_match(&module)
                    || module.strip_suffix("/index").is_some_and(|m| glob.is_match(m))
            }
            // Without a word on what it is, only code can be meant.
            Kind::Js if !of.is_glob && of.path.ends_with('*') => false,
            _ => glob.is_match(file),
        };
        self.below(&folder).filter(fits).map(String::from).collect()
    }

    /// The directory that the fixed part of such a path is.
    fn folder(&self, kind: Kind, dir: &str, folder: &str) -> Option<String> {
        let has = |d: &String| !d.is_empty() && self.below(d).next().is_some();
        if kind == Kind::Python {
            return match self.python(dir, folder) {
                Found::Here(Place::Dir(dir)) => Some(dir),
                Found::Here(Place::File(file)) => Some(dir_of(&file).into()),
                _ => None,
            }
            .filter(has);
        }
        if folder.starts_with('.') {
            return join(dir, folder).filter(has);
        }
        // From the root of the page in what Vite makes.
        if let Some(rest) = folder.strip_prefix('/') {
            return self.near(dir, "package.json").and_then(|d| join(&d, rest)).filter(has);
        }
        for alias in self.aliases(dir).iter().filter(|a| a.after.as_deref() == Some("")) {
            let Some(middle) =
                format!("{folder}/").strip_prefix(&alias.before[..]).map(String::from)
            else {
                continue;
            };
            let to = alias.to.iter().filter_map(|t| join("", &t.replacen('*', &middle, 1)));
            if let Some(found) = to.into_iter().find(|d| has(d)) {
                return Some(found);
            }
        }
        None
    }

    /// The one file that has this path below any of the directories.
    fn anywhere(&self, tail: &str) -> Option<String> {
        if let Some(known) = self.tails.borrow().get(tail) {
            return known.clone();
        }
        let bare = tail.rsplit_once('.').map_or(tail, |t| t.0);
        // Most directories have nothing that begins like that.
        let begins = |dir: &str| {
            let start = join(dir, bare)?;
            let next = self.files.range(start.clone()..).next()?;
            next.0.starts_with(&start).then_some(())
        };
        let found = self.only(|dir| begins(dir).and_then(|_| self.pick(&join(dir, tail)?)));
        self.tails.borrow_mut().insert(tail.into(), found.clone());
        found
    }

    /// The one file that something finds from any of the directories.
    fn only(&self, find: impl Fn(&str) -> Option<String>) -> Option<String> {
        let dirs = self.dirs.get_or_init(|| {
            self.files.keys().flat_map(|p| up(dir_of(p))).map(String::from).collect()
        });
        let mut found: BTreeSet<String> = dirs.iter().filter_map(|d| find(d)).collect();
        found.pop_first().filter(|_| found.is_empty())
    }

    /// What a package of the project gives under a name below its own.
    fn in_package(&self, dir: &str, rest: &str) -> Option<String> {
        let manifest = (self.read)(&join(dir, "package.json")?)?;
        let manifest: Value = serde_json::from_str(&manifest).ok()?;
        let key = if rest.is_empty() { ".".to_string() } else { format!("./{rest}") };
        let exports = &manifest["exports"];
        let mut named = vec![&exports[&key]];
        if rest.is_empty() {
            named.push(exports);
            named.extend(["source", "types", "module", "main"].map(|k| &manifest[k]));
        }
        let named: Vec<&str> = named.into_iter().flat_map(texts).collect();
        let usual = [rest.to_string(), format!("src/{rest}")];
        let all = named.iter().copied().chain(usual.iter().map(|u| &u[..]));
        all.filter_map(|p| join(dir, p)).find_map(|p| self.pick(&p))
    }

    fn packages(&self) -> &(BTreeMap<String, String>, BTreeSet<String>) {
        self.packages.get_or_init(|| {
            let (mut ours, mut others) = (BTreeMap::new(), BTreeSet::new());
            for path in self.files.keys().filter(|p| name_of(p) == "package.json") {
                let text = (self.read)(path).unwrap_or_default();
                let Ok(all) = serde_json::from_str::<Value>(&text) else { continue };
                if let Some(name) = all["name"].as_str() {
                    ours.insert(name.to_string(), dir_of(path).to_string());
                }
                let lists = ["dependencies", "devDependencies", "peerDependencies"];
                for list in lists.iter().filter_map(|l| all[*l].as_object()) {
                    others.extend(list.keys().cloned());
                }
            }
            (ours, others)
        })
    }

    /// The `paths` of the nearest `tsconfig.json`.
    fn aliases(&self, dir: &str) -> Rc<Vec<Alias>> {
        if let Some(known) = self.aliases.borrow().get(dir) {
            return known.clone();
        }
        let names = ["tsconfig.json", "jsconfig.json"];
        let mut near = up(dir).flat_map(|d| names.iter().filter_map(move |n| join(d, n)));
        let found = near.find(|p| self.has_file(p));
        let all = Rc::new(found.map(|p| self.read_aliases(&p, 0)).unwrap_or_default());
        self.aliases.borrow_mut().insert(dir.into(), all.clone());
        all
    }

    fn read_aliases(&self, path: &str, depth: usize) -> Vec<Alias> {
        let text = (self.read)(path).unwrap_or_default();
        let Ok(all) = serde_json::from_str::<Value>(&plain_json(&text)) else { return vec![] };
        let options = &all["compilerOptions"];
        let base = options["baseUrl"].as_str();
        let dir = join(dir_of(path), base.unwrap_or("."));
        if let (Some(paths), Some(dir)) = (options["paths"].as_object(), &dir) {
            let one = |(from, to): (&String, &Value)| {
                let (before, after) = match from.split_once('*') {
                    Some((a, b)) => (a, Some(b.to_string())),
                    None => (&from[..], None),
                };
                let to = texts(to).into_iter().filter_map(|t| join(dir, t)).collect();
                Alias { before: before.into(), after, to }
            };
            let mut out: Vec<Alias> = paths.iter().map(one).collect();
            out.sort_by_key(|a| (a.after.is_some(), std::cmp::Reverse(a.before.len())));
            return out;
        }
        if let Some(dir) = dir.filter(|_| base.is_some()) {
            let to = vec![join(&dir, "*").expect("it is below")];
            return vec![Alias { before: String::new(), after: Some(String::new()), to }];
        }
        let from = texts(&all["extends"]).into_iter().next_back();
        let from = from.filter(|f| f.starts_with('.') && depth < 5);
        let from = from.and_then(|f| join(dir_of(path), f));
        let from = from.into_iter().flat_map(|f| [format!("{f}.json"), f]);
        let from = from.into_iter().find(|f| self.has_file(f));
        from.map(|f| self.read_aliases(&f, depth + 1)).unwrap_or_default()
    }

    fn python(&self, dir: &str, from: &str) -> Found {
        let names = from.trim_start_matches('.');
        let dots = from.len() - names.len();
        let path = names.replace('.', "/");
        if dots > 0 {
            let Some(base) = up(dir).nth(dots - 1) else { return Found::Elsewhere };
            if path.is_empty() {
                let file = join(base, "__init__.py").filter(|f| self.has_file(f));
                return Found::Here(file.map_or(Place::Dir(base.into()), Place::File));
            }
            let found = join(base, &path).and_then(|p| self.py_module(&p, true));
            return found.map_or(Found::Elsewhere, Found::Here);
        }
        // What is in a package sees others only from above it.
        let is_package = |d: &str| join(d, "__init__.py").is_some_and(|p| self.has_file(&p));
        let outside = || up(dir).filter(|d| d.is_empty() || !is_package(d));
        for dirs in [false, true] {
            let found = outside().find_map(|root| {
                let at = ["", "src", "lib"].iter().filter_map(|s| join(root, s)?.into());
                at.into_iter().find_map(|at| self.py_module(&join(&at, &path)?, dirs))
            });
            let first = names.split('.').next().unwrap_or(names);
            if let Some(place) = found {
                return Found::Here(place);
            }
            if PYTHON.contains(&first) {
                return Found::Elsewhere;
            }
        }
        let file = |d: &str| match self.py_module(&join(d, &path)?, false)? {
            Place::File(file) => Some(file),
            Place::Dir(_) => None,
        };
        let found = path.contains('/').then(|| self.only(file)).flatten();
        found.map_or(Found::Unknown, |f| Found::Here(Place::File(f)))
    }

    fn py_module(&self, path: &str, dirs: bool) -> Option<Place> {
        if path.is_empty() {
            return None;
        }
        let files = ["/__init__.py", ".py", "/__init__.pyi", ".pyi"];
        let mut files = files.iter().map(|end| format!("{path}{end}"));
        if let Some(file) = files.find(|f| self.has_file(f)) {
            return Some(Place::File(file));
        }
        let has_code = || self.below(path).any(|p| kind(p) == Some(Kind::Python));
        (dirs && has_code()).then(|| Place::Dir(path.into()))
    }

    fn go(&self, from: &str) -> Found {
        let modules = self.modules.get_or_init(|| {
            let all = self.files.keys().filter(|p| name_of(p) == "go.mod");
            let one = |path: &String| {
                let text = (self.read)(path)?;
                let name = text.lines().find_map(|l| l.trim().strip_prefix("module "))?;
                Some((name.trim().trim_matches('"').to_string(), dir_of(path).to_string()))
            };
            let mut all: Vec<_> = all.filter_map(one).collect();
            all.sort_by_key(|m| std::cmp::Reverse(m.0.len()));
            all
        });
        if modules.is_empty() {
            return Found::Unknown;
        }
        let found = modules.iter().find_map(|(name, dir)| {
            let rest = from.strip_prefix(&name[..])?;
            (rest.is_empty() || rest.starts_with('/')).then(|| join(dir, rest)).flatten()
        });
        found.map_or(Found::Elsewhere, |dir| Found::Here(Place::Dir(dir)))
    }

    // ---- Rust ----

    fn rust(&self, path: &str, import: &Import) -> Found {
        let here = |file: String| Found::Here(Place::File(file));
        if let Some(rest) = import.from.strip_prefix(built::CRATE) {
            let dir = self.near(dir_of(path), "Cargo.toml");
            let file = dir.and_then(|d| join(&d, rest)).filter(|p| self.has_file(p));
            return file.map_or(Found::Elsewhere, here);
        }
        if import.from.starts_with("./") {
            let file = join(dir_of(path), &import.from).filter(|p| self.has_file(p));
            return file.map_or(Found::Elsewhere, here);
        }
        let path: Option<String> = self.rust_start(path, import).map(|(file, _)| file);
        path.map_or(Found::Elsewhere, here)
    }

    /// The module a `use` takes its names from, and what of its path is no module of its own.
    fn rust_start(&self, path: &str, import: &Import) -> Option<(String, Vec<String>)> {
        let parts: Vec<&str> = import.from.split("::").filter(|p| !p.is_empty()).collect();
        self.rust_path(path, import.depth, &parts, 0)
    }

    /// The file of the last module in a path as code in a file has it, and the names after that.
    pub fn rust_path(
        &self,
        from: &str,
        depth: usize,
        parts: &[&str],
        tries: usize,
    ) -> Option<(String, Vec<String>)> {
        let (mut file, mut at, mut depth) = (from.to_string(), 1, depth);
        match *parts.first()? {
            "crate" => file = self.rust_root(from),
            "self" => {}
            "super" => {
                at = parts.iter().take_while(|p| **p == "super").count();
                for _ in 0..at {
                    // Out of a module within the file.
                    if depth > 0 {
                        depth -= 1;
                    } else {
                        file = self.rust_parent(&file)?.0;
                    }
                }
            }
            first => {
                if self.rust_child(from, first).is_some() {
                    at = 0;
                } else if let Some(root) = self.crates().get(first) {
                    file = root.clone();
                } else {
                    let found = self.rust_used(from, first, &parts[1..], tries);
                    let here = self.rust_defines(from, first, &mut Vec::new());
                    let whole = || parts.iter().map(|p| p.to_string()).collect();
                    return found.or_else(|| here.then(|| (from.to_string(), whole())));
                }
            }
        }
        while let Some(part) = parts.get(at) {
            match self.rust_child(&file, part) {
                Some(child) => file = child,
                None => {
                    if let Some(found) = self.rust_used(&file, part, &parts[at + 1..], tries) {
                        return Some(found);
                    }
                    break;
                }
            }
            at += 1;
        }
        Some((file, parts[at..].iter().map(|p| p.to_string()).collect()))
    }

    /// The same if the first name is one that a `use` in the file brings in, and is a module.
    fn rust_used(
        &self,
        file: &str,
        name: &str,
        rest: &[&str],
        tries: usize,
    ) -> Option<(String, Vec<String>)> {
        if tries > 8 || rest.is_empty() {
            return None;
        }
        let scan = self.scan(file);
        let import = scan.imports.iter().find(|i| i.names.iter().any(|n| n.local == name))?;
        let of = &import.names.iter().find(|n| n.local == name)?.of;
        let parts: Vec<&str> =
            import.from.split("::").filter(|p| !p.is_empty()).chain([&of[..]]).collect();
        // `use cart;` of a crate from elsewhere leads nowhere.
        if parts == [name] {
            return None;
        }
        let whole: Vec<&str> = parts.iter().copied().chain(rest.iter().copied()).collect();
        self.rust_path(file, import.depth, &whole, tries + 1)
    }

    pub fn rust_child(&self, file: &str, name: &str) -> Option<String> {
        let scan = self.scan(file);
        let found = scan.mods.iter().find(|m| m.name == name)?;
        let dir = dir_of(file);
        if let Some(path) = &found.path {
            return join(dir, path).filter(|p| self.has_file(p));
        }
        let stem = name_of(file).trim_end_matches(".rs");
        let own = (!matches!(stem, "mod" | "lib" | "main")).then(|| join(dir, stem)).flatten();
        let dirs = own.into_iter().chain([dir.to_string()]);
        let files = dirs
            .flat_map(|d| [format!("{name}.rs"), format!("{name}/mod.rs")].map(|f| join(&d, &f)));
        files.flatten().find(|f| self.has_file(f))
    }

    /// The file that declares the module a file is, in which line and under what name.
    pub fn rust_parent(&self, file: &str) -> Option<(String, usize, String)> {
        let (dir, stem) = (dir_of(file), name_of(file).trim_end_matches(".rs"));
        let (dir, own) = match stem {
            "lib" | "main" => return None,
            "mod" => (dir_of(dir), name_of(dir)),
            _ => (dir, stem),
        };
        let usual = ["mod.rs", "lib.rs", "main.rs"].iter().filter_map(|f| join(dir, f));
        let usual = usual.chain((!dir.is_empty()).then(|| format!("{dir}.rs")));
        // Every file in `tests` is a crate.
        let roots = matches!(name_of(dir), "tests" | "examples" | "benches" | "bin");
        let roots = roots.then(|| self.in_dir(dir, Kind::Rust).map(String::from));
        let mut all = usual.chain(roots.into_iter().flatten());
        all.find_map(|p| {
            if p == file || !self.has_file(&p) {
                return None;
            }
            // To look up each of them takes long in a large project. Without a path of its own, a
            // module is in a file that is called like it.
            let may_be = |m: &&Mod| m.path.is_some() || m.name == own;
            self.scan(&p).mods.iter().filter(may_be).find_map(|m| {
                let same = self.rust_child(&p, &m.name).as_deref() == Some(file);
                same.then(|| (p.clone(), m.line, m.name.clone()))
            })
        })
    }

    fn rust_root(&self, file: &str) -> String {
        let mut file = file.to_string();
        for _ in 0..20 {
            match self.rust_parent(&file) {
                Some((parent, ..)) => file = parent,
                None => break,
            }
        }
        file
    }

    fn crates(&self) -> &BTreeMap<String, String> {
        self.crates.get_or_init(|| {
            let all = self.files.keys().filter(|p| name_of(p) == "Cargo.toml");
            let one = |path: &String| {
                let text = (self.read)(path)?;
                let (mut part, mut name, mut root) = ("", None, "src/lib.rs".to_string());
                for line in text.lines().map(str::trim) {
                    let value = || line.split('"').nth(1).map(String::from);
                    if line.starts_with('[') {
                        part = line;
                    } else if matches!(part, "[package]" | "[lib]") && line.starts_with("name") {
                        name = value();
                    } else if part == "[lib]" && line.starts_with("path") {
                        root = value()?;
                    }
                }
                let root = join(dir_of(path), &root).filter(|r| self.has_file(r))?;
                Some((name?.replace('-', "_"), root))
            };
            all.filter_map(one).collect()
        })
    }

    // ---- where a name in a module is from ----

    /// The steps to the definition of a name that something takes from a module, and whether it
    /// seems to be there at all.
    pub fn look(&self, place: &Place, name: &str) -> Rc<(bool, Vec<Step>)> {
        let key = (place.clone(), name.to_string());
        if let Some(known) = self.looked.borrow().get(&key) {
            return known.clone();
        }
        // Modules may pass on each other's names in a circle.
        self.looked.borrow_mut().insert(key.clone(), Rc::default());
        let mut out = Vec::new();
        let found = match place {
            Place::File(file) => match kind(file).filter(|_| name != "*") {
                Some(Kind::Js) => self.look_js(file, name, &mut out),
                Some(Kind::Python) => self.look_python(file, name, &mut out),
                Some(Kind::Rust) => self.look_rust(file, name, &mut out),
                _ => {
                    out.push(Step::File(file.clone()));
                    true
                }
            },
            Place::Dir(_) if name == "*" => true,
            Place::Dir(dir) => self.look_dir(dir, name, &mut out),
        };
        let found = Rc::new((found, out));
        self.looked.borrow_mut().insert(key, found.clone());
        found
    }

    /// Goes on to where an import in a file leads.
    fn go_on(
        &self,
        file: &str,
        import: &Import,
        of: &str,
        local: &str,
        out: &mut Vec<Step>,
    ) -> bool {
        let Found::Here(place) = self.resolve(file, import) else { return false };
        let next = self.look(&place, of);
        // Of `export * from "./cart"` nobody knows what it has.
        if local.is_empty() && !next.0 {
            return false;
        }
        let called = if local.is_empty() { &import.from } else { local };
        out.push(Step::Lines(file.into(), import.lines, called.into()));
        out.extend(next.1.iter().cloned());
        true
    }

    /// The same with those of its imports that take everything.
    fn go_all(&self, file: &str, name: &str, out: &mut Vec<Step>) -> bool {
        let scan = self.scan(file);
        let mut found = false;
        for import in scan.imports.iter().filter(|i| i.depth == 0) {
            if import.names.iter().any(|n| n.local.is_empty() && n.of == "*") {
                found |= self.go_on(file, import, name, "", out);
            }
        }
        found
    }

    fn look_js(&self, file: &str, name: &str, out: &mut Vec<Step>) -> bool {
        let scan = self.scan(file);
        // `import { a } from "./a"; export { a as name }`
        let given = scan.given.iter().find(|g| g.0 == name);
        let local = given.map_or(name, |g| &g.1);
        for import in scan.imports.iter().filter(|i| i.passes != given.is_some()) {
            for one in import.names.iter().filter(|n| n.local == local) {
                out.push(Step::Name(file.into(), name.into()));
                if self.go_on(file, import, &one.of, local, out) {
                    return true;
                }
            }
        }
        if local != name {
            out.push(Step::Name(file.into(), local.into()));
        }
        let here = given.is_some() || name == "default" || scan.defines.contains(name);
        if !here && self.go_all(file, name, out) {
            return true;
        }
        out.push(Step::Name(file.into(), name.into()));
        here
    }

    fn look_python(&self, file: &str, name: &str, out: &mut Vec<Step>) -> bool {
        let scan = self.scan(file);
        for import in &scan.imports {
            for one in import.names.iter().filter(|n| n.local == name) {
                if self.go_on(file, import, &one.of, name, out) {
                    return true;
                }
            }
        }
        let here = scan.defines.contains(name);
        let is_package = name_of(file).starts_with("__init__.");
        if !here
            && (is_package && self.look_dir(dir_of(file), name, out)
                || self.go_all(file, name, out))
        {
            return true;
        }
        out.push(Step::Name(file.into(), name.into()));
        here
    }

    fn look_rust(&self, file: &str, name: &str, out: &mut Vec<Step>) -> bool {
        if let Some(child) = self.rust_child(file, name) {
            out.push(Step::File(child));
            return true;
        }
        let scan = self.scan(file);
        for import in scan.imports.iter().filter(|i| i.depth == 0) {
            let Some(one) = import.names.iter().find(|n| n.local == name) else { continue };
            out.push(Step::Lines(file.into(), import.lines, name.into()));
            let Some((to, rest)) = self.rust_start(file, import) else { return true };
            // Of `use super::Kind::Late` the first name is the one to look for.
            let of = rest.first().unwrap_or(&one.of);
            if to != file {
                out.extend(self.look(&Place::File(to), of).1.iter().cloned());
            }
            return true;
        }
        let here = self.rust_defines(file, name, out);
        if !here && self.go_all(file, name, out) {
            return true;
        }
        out.push(Step::Name(file.into(), name.into()));
        here
    }

    /// In a package of Go any file may have it. In one of Python it is a module.
    fn look_dir(&self, dir: &str, name: &str, out: &mut Vec<Step>) -> bool {
        if let Some(place) = join(dir, name).and_then(|p| self.py_module(&p, true)) {
            if let Place::File(file) = place {
                out.push(Step::File(file));
            }
            return true;
        }
        let files = self.in_dir(dir, Kind::Go).filter(|f| self.scan(f).defines.contains(name));
        let before = out.len();
        out.extend(files.map(|f| Step::Name(f.into(), name.into())));
        out.len() > before
    }

    /// The module that a name in a module is, if it is one: `from . import cart`.
    pub fn module_in(&self, place: &Place, name: &str) -> Option<Place> {
        let dir = match place {
            Place::File(file) if name_of(file).starts_with("__init__.") => dir_of(file),
            Place::Dir(dir) => dir,
            Place::File(_) => return None,
        };
        self.py_module(&join(dir, name)?, true)
    }

    // ---- what a file can reach ----

    /// The files whose types can be in the hands of code in a file, as far as there are no more
    /// than `most`.
    pub fn reach(&self, from: &str, most: usize) -> Option<BTreeSet<String>> {
        if kind(from) == Some(Kind::Rust) {
            // Every module of a crate can see every method, with no import.
            let all: BTreeSet<String> = self.of_kind(Kind::Rust).map(String::from).collect();
            return (all.len() <= most).then_some(all);
        }
        let mut seen = BTreeSet::from([from.to_string()]);
        let mut todo = vec![from.to_string()];
        while let Some(file) = todo.pop() {
            let mut next: Vec<String> = Vec::new();
            for import in &self.scan(&file).imports {
                let Found::Here(place) = self.resolve(&file, import) else { continue };
                let modules = import.names.iter().filter_map(|n| self.module_in(&place, &n.of));
                next.extend(modules.flat_map(|m| self.files_at(&m)));
                next.extend(self.files_at(&place));
            }
            if kind(&file) == Some(Kind::Go) {
                next.extend(self.in_dir(dir_of(&file), Kind::Go).map(String::from));
            }
            todo.extend(next.into_iter().filter(|f| seen.insert(f.clone())));
            if seen.len() > most {
                return None;
            }
        }
        Some(seen)
    }

    pub fn files_at(&self, place: &Place) -> Vec<String> {
        match place {
            Place::File(file) => vec![file.clone()],
            Place::Dir(dir) => self.in_dir(dir, Kind::Go).map(String::from).collect(),
        }
    }

    /// What code calls a package of Go: not always the name of its directory.
    pub fn go_package(&self, dir: &str) -> Option<String> {
        let first = self.in_dir(dir, Kind::Go).find(|p| !p.ends_with("_test.go"))?;
        Some(self.scan(first).package.clone()).filter(|p| !p.is_empty())
    }
}

/// Every text in a value: `"a"`, `["a", "b"]`, `{ "import": "a", "require": "b" }`.
fn texts(value: &Value) -> Vec<&str> {
    match value {
        Value::String(s) => vec![s],
        Value::Array(all) => all.iter().flat_map(texts).collect(),
        // Not the other entries of `exports`.
        Value::Object(all) if !all.keys().any(|k| k.starts_with('.')) => {
            all.values().flat_map(texts).collect()
        }
        _ => vec![],
    }
}

/// `tsconfig.json` may have comments and commas before a closing bracket.
fn plain_json(text: &str) -> String {
    let mut out = String::with_capacity(text.len());
    let mut rest = text.trim_start_matches('\u{feff}');
    while let Some(c) = rest.chars().next() {
        let end = match c {
            '"' => {
                let mut escaped = false;
                let end = rest[1..].find(|c| {
                    let over = c == '"' && !escaped;
                    escaped = c == '\\' && !escaped;
                    over
                });
                end.map_or(rest.len(), |n| n + 2)
            }
            '/' if rest.starts_with("//") => {
                rest = &rest[rest.find('\n').unwrap_or(rest.len())..];
                continue;
            }
            '/' if rest.starts_with("/*") => {
                rest = &rest[rest.find("*/").map_or(rest.len(), |n| n + 2)..];
                continue;
            }
            '}' | ']' => {
                out.truncate(out.trim_end().len());
                if out.ends_with(',') {
                    out.pop();
                }
                1
            }
            c => c.len_utf8(),
        };
        out.push_str(&rest[..end]);
        rest = &rest[end..];
    }
    out
}

/// Modules that come with Node.
const NODE: &[&str] = &[
    "assert",
    "async_hooks",
    "buffer",
    "child_process",
    "cluster",
    "console",
    "constants",
    "crypto",
    "dgram",
    "dns",
    "events",
    "fs",
    "http",
    "http2",
    "https",
    "inspector",
    "module",
    "net",
    "os",
    "path",
    "perf_hooks",
    "process",
    "querystring",
    "readline",
    "stream",
    "string_decoder",
    "timers",
    "tls",
    "tty",
    "url",
    "util",
    "v8",
    "vm",
    "worker_threads",
    "zlib",
];

/// Modules that come with Python and whose names a project may have, too.
const PYTHON: &[&str] = &[
    "abc",
    "argparse",
    "array",
    "ast",
    "asyncio",
    "base64",
    "bisect",
    "builtins",
    "bz2",
    "calendar",
    "cmath",
    "cmd",
    "code",
    "codecs",
    "collections",
    "colorsys",
    "concurrent",
    "configparser",
    "contextlib",
    "copy",
    "csv",
    "ctypes",
    "curses",
    "dataclasses",
    "datetime",
    "decimal",
    "difflib",
    "dis",
    "email",
    "enum",
    "errno",
    "fcntl",
    "filecmp",
    "fileinput",
    "fnmatch",
    "fractions",
    "ftplib",
    "functools",
    "gc",
    "getpass",
    "gettext",
    "glob",
    "graphlib",
    "grp",
    "gzip",
    "hashlib",
    "heapq",
    "hmac",
    "html",
    "http",
    "imaplib",
    "importlib",
    "inspect",
    "io",
    "ipaddress",
    "itertools",
    "json",
    "keyword",
    "linecache",
    "locale",
    "logging",
    "lzma",
    "mailbox",
    "marshal",
    "math",
    "mimetypes",
    "mmap",
    "multiprocessing",
    "netrc",
    "numbers",
    "operator",
    "os",
    "pathlib",
    "pdb",
    "pickle",
    "pkgutil",
    "platform",
    "plistlib",
    "poplib",
    "posixpath",
    "pprint",
    "profile",
    "pstats",
    "pty",
    "pwd",
    "queue",
    "random",
    "re",
    "readline",
    "resource",
    "runpy",
    "sched",
    "secrets",
    "select",
    "selectors",
    "shelve",
    "shlex",
    "shutil",
    "signal",
    "site",
    "smtplib",
    "socket",
    "socketserver",
    "sqlite3",
    "ssl",
    "stat",
    "statistics",
    "string",
    "struct",
    "subprocess",
    "symtable",
    "sys",
    "sysconfig",
    "syslog",
    "tarfile",
    "tempfile",
    "termios",
    "textwrap",
    "threading",
    "time",
    "timeit",
    "tkinter",
    "token",
    "tokenize",
    "tomllib",
    "trace",
    "traceback",
    "tracemalloc",
    "tty",
    "turtle",
    "types",
    "typing",
    "unicodedata",
    "unittest",
    "urllib",
    "uuid",
    "venv",
    "warnings",
    "wave",
    "weakref",
    "webbrowser",
    "wsgiref",
    "xml",
    "xmlrpc",
    "zipapp",
    "zipfile",
    "zipimport",
    "zlib",
    "zoneinfo",
];
