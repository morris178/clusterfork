//! Definitions that look different after a change, and the places elsewhere that don't fit them any
//! more.

use crate::deep::arms::{Match, Spot, Takes, matches, used_from};
use crate::deep::code::{Kind, What, kind, tokens};
use crate::deep::defs::{Def, Defs, Form, Tokens, angle, close, defs, is, name_at, open, pair};
use crate::deep::fits::{Fit, is_typed, place, same};
use crate::deep::follow::{Place, Project, Step};
use crate::deep::found::module;
use crate::deep::imports::{Name, Scan, scan, scan_of};
use crate::deep::outline::{Type, outline};
use crate::deep::types::is_for;
use crate::deep::uses::{Led, asked_about};
use cfork_core::FileId;
use std::cell::{OnceCell, RefCell};
use std::collections::{BTreeMap, BTreeSet, HashMap, HashSet};
use std::rc::Rc;

/// In so many files somebody looks for what uses a change. Nobody else is served in the meantime,
/// and a name that half of a large project has is no reason to keep all waiting.
const FILES: usize = 400;
/// Types from elsewhere whose methods are known not to be called anything else.
const USUAL: &[&str] = &[
    "object",
    "Clone",
    "Copy",
    "Debug",
    "Default",
    "Display",
    "Eq",
    "Error",
    "From",
    "Hash",
    "Into",
    "Ord",
    "PartialEq",
    "PartialOrd",
    "Drop",
    "Serialize",
    "Deserialize",
    "Send",
    "Sync",
    "FromStr",
];
/// Through so many names for the same thing.
const ROUNDS: usize = 4;

/// A place that uses what changed and doesn't fit it any more, or may not.
#[derive(Clone, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub struct Misfit {
    pub path: String,
    /// From 1.
    pub line: usize,
    pub name: String,
    pub why: String,
    pub sure: bool,
}

/// Whether all versions of something look the same from elsewhere.
fn alike(a: &[Def], b: &[Def]) -> bool {
    a.len() == b.len() && a.iter().zip(b).all(|(a, b)| same(a, b))
}

/// What a name may stand for: the definitions on its way, each by file and name. With the token
/// that has the name, which may be a member of the one that was looked up.
fn meant(led: &Led, all: Tokens, has: &dyn Fn(&str, &str) -> bool) -> Vec<Meant> {
    let mut out = Vec::new();
    for step in &led.steps {
        let (file, name) = match step {
            Step::Name(file, name) => (file, name.clone()),
            Step::Part(file, of, name) => {
                let name = format!("{of}.{name}");
                if has(file, &name) {
                    out.push(Meant { file: file.clone(), name, at: led.at });
                }
                continue;
            }
            _ => continue,
        };
        // `Cart::new(…)`, `Cart.total(…)`
        let next = led.at.and_then(|at| {
            let by = if pair(all, at + 1, "::") { 3 } else { 2 };
            let part = name_at(all, at + by).filter(|_| by == 3 || is(all, at + 1, "."))?;
            Some((at + by, format!("{name}.{part}")))
        });
        if let Some((at, name)) = next.filter(|(_, name)| has(file, name)) {
            out.push(Meant { file: file.clone(), name, at: Some(at) });
        } else if has(file, &name) {
            out.push(Meant { file: file.clone(), name, at: led.at });
        }
    }
    out
}

struct Meant {
    file: String,
    name: String,
    at: Option<usize>,
}

/// The name a call of this type goes to: `Cart(…)` in Python is its `__init__`.
fn called(defs: &Defs, name: &str) -> String {
    let made = format!("{name}.__init__");
    if defs.contains_key(&made) { made } else { name.into() }
}

/// Whether nobody checks in this language that a value has what is asked of it.
fn is_loose(path: &str) -> bool {
    !is_typed(path)
}

fn last(name: &str) -> &str {
    let name = name.strip_suffix(".__init__").unwrap_or(name);
    name.rsplit('.').next().unwrap_or(name)
}

/// Whether this token is where a function, a type or the like gets its name.
fn is_head(kind: Kind, all: Tokens, at: usize) -> bool {
    let words = ["fn", "function", "def", "func", "class", "struct", "enum", "trait", "type"];
    let Some(before) = at.checked_sub(1) else { return false };
    // `func (c *Cart) total()`
    let method = || {
        is(all, before, ")")
            && open(all, before).is_some_and(|o| name_at(all, o.wrapping_sub(1)) == Some("func"))
    };
    // `total(a) { … }` in a class or an object, `total(a: number): void` in an interface
    let part = || {
        let first = ["{", "}", ",", ";"].iter().any(|s| is(all, before, s));
        let after = close(all, at + 1) + 1;
        let starts = first || all[before].line < all[at].line;
        is(all, at + 1, "(") && (is(all, after, "{") || starts && is(all, after, ":"))
    };
    name_at(all, before).is_some_and(|w| words.contains(&w))
        || method()
        || kind == Kind::Js && part()
}

/// What is in the brackets of each `impl`, and the token with the name of its type.
fn impls(all: Tokens) -> Vec<(usize, usize, usize)> {
    // Not the one in `fn push(tree: impl Into<Tree>)`.
    let begins = |at: usize| {
        let Some(before) = at.checked_sub(1) else { return true };
        ["{", "}", ";", "]"].iter().any(|s| is(all, before, s))
            || matches!(name_at(all, before), Some("unsafe" | "default"))
    };
    let heads = (0..all.len()).filter(|&at| all[at].is_name("impl") && begins(at));
    let one = |at: usize| {
        let end = all.len().min(at + 200);
        let start = (at..end).find(|&n| is(all, n, "{") || is(all, n, ";"))?;
        // `impl<T> From<Cart> for crate::shop::Step<T> where …`
        let from = (at..start).rfind(|&n| all[n].is_name("for") && !is(all, n + 1, "<"));
        let mut n = from.unwrap_or_else(|| angle(all, at + 1).unwrap_or(at)) + 1;
        let mut name = None;
        while n < start && !all[n].is_name("where") {
            name = name_at(all, n).map(|_| n).or(name);
            n = angle(all, n).unwrap_or(n) + 1;
        }
        is(all, start, "{").then_some((start, close(all, start), name?))
    };
    heads.filter_map(one).collect()
}

/// A definition that was committed and is another one in a view. Without any it is gone.
struct Change {
    old: Vec<Def>,
    new: Vec<Def>,
    /// It is still there, but not for others.
    hidden: bool,
}

/// Where names lead, by their line and token.
type ByPlace = HashMap<(usize, Option<usize>), Vec<Led>>;

/// An enum in Rust that has more variants than before.
struct Grown {
    old: Vec<(String, bool)>,
    /// With whether it is there in every build.
    new: Vec<(String, bool)>,
    /// Some that aren't there any more. Whatever names them is broken by that.
    gone: Vec<String>,
}

impl Grown {
    fn new(was: &[Def], now: &[Def]) -> Option<Grown> {
        let ([Def { what: Form::Enum(was), .. }], [Def { what: Form::Enum(now), .. }]) = (was, now)
        else {
            return None;
        };
        let has = |all: &[(String, bool)], name: &str| all.iter().any(|v| v.0 == name);
        let new: Vec<_> = now.iter().filter(|v| !has(was, &v.0)).cloned().collect();
        let gone = was.iter().filter(|v| !has(now, &v.0)).map(|v| v.0.clone()).collect();
        (!new.is_empty()).then(|| Grown { old: was.clone(), new, gone })
    }

    fn has(&self, name: &str) -> bool {
        self.old.iter().chain(&self.new).any(|v| v.0 == name)
    }

    /// What a `match` lacks that names variants of it.
    fn lacks(&self, name: &str, all: Tokens, (one, spot): (&Match, &Spot)) -> Option<Odd> {
        let takes = |v: &(String, bool)| one.takes(all, spot, &v.0);
        let lacks: Vec<_> = self.new.iter().filter(|v| takes(v) < Takes::All).collect();
        if lacks.is_empty() || self.gone.iter().any(|g| spot.named.contains(g)) {
            return None;
        }
        // If it never had all of them, something about it was not understood.
        let whole = self.old.iter().all(|v| !v.1 || spot.named.contains(&v.0));
        let sure = whole && lacks.iter().any(|v| v.1 && takes(v) == Takes::No);
        let names: Vec<String> = lacks.iter().map(|v| format!("`{}`", v.0)).collect();
        Some(Odd {
            name: name.into(),
            line: all[one.at].line,
            why: format!("has no arm for {}", names.join(", ")),
            sure,
            worth: whole,
        })
    }
}

pub type Text<'a> = Rc<dyn Fn(&str) -> Option<String> + 'a>;

/// All files of a view.
pub struct Side<'a> {
    pub files: BTreeMap<String, FileId>,
    pub read: Text<'a>,
}

/// What changed, and the project before that and after.
struct Changes<'a> {
    all: HashMap<(String, String), Change>,
    grown: HashMap<(String, String), Grown>,
    /// Files that are gone, or are somewhere else.
    gone: BTreeSet<String>,
    before: Project<'a>,
    after: Project<'a>,
    /// What files define after that.
    defs: RefCell<HashMap<String, Rc<Defs>>>,
    /// The names that files have in any way then.
    words: RefCell<HashMap<String, Rc<HashSet<String>>>>,
}

/// What to look for in the files of a language.
#[derive(Default)]
struct Named {
    names: BTreeSet<String>,
    /// Of those, methods and the like.
    parts: BTreeSet<String>,
    /// Files, which only an import names.
    modules: BTreeSet<String>,
}

/// A use of something that changed, as it doesn't fit.
struct Odd {
    /// What it uses.
    name: String,
    line: usize,
    why: String,
    sure: bool,
    /// It is, or somebody should look, even if nobody has touched the place.
    worth: bool,
}

/// The places in all the files that use what is different in `paths`, and don't fit it any more.
pub fn misfits<'a>(was: Side<'a>, now: Side<'a>, paths: BTreeSet<String>) -> Vec<Misfit> {
    let (files, read) = (now.files.clone(), now.read.clone());
    let Some(changes) = changes(was, now, paths) else { return vec![] };
    let mut all = Vec::new();
    for of in [Kind::Js, Kind::Rust, Kind::Python, Kind::Go] {
        if !changes.kinds().any(|k| k == of) {
            continue;
        }
        let find = |path: &dyn Fn(&str) -> bool, line: &dyn Fn(&[u8]) -> bool| {
            let found = files.keys().filter(|p| path(p)).filter_map(|p| Some((p, read(p)?)));
            let found = found.filter(|(_, text)| text.as_bytes().split(|b| *b == b'\n').any(line));
            found.map(|(path, text)| (path.clone(), text.into_bytes())).collect()
        };
        let (found, named) = changes.who_names(of, &find);
        let named = Rc::new(named);
        all.extend(found.into_iter().map(|(path, text)| (path, text, named.clone())));
    }
    // What is close to the changes first.
    let dirs: BTreeSet<&str> = changes.places().map(|p| dir_of(p)).collect();
    all.sort_by_cached_key(|(path, ..)| (!dirs.contains(dir_of(path)), path.clone()));
    let mut out = BTreeSet::new();
    for (path, text, named) in all.iter().take(FILES) {
        let odd = changes.uses((path, text), named).into_iter().filter(|o| o.worth);
        out.extend(odd.map(|o| Misfit {
            path: path.clone(),
            line: o.line + 1,
            name: last(&o.name).into(),
            why: o.why,
            sure: o.sure,
        }));
    }
    out.into_iter().collect()
}

fn dir_of(path: &str) -> &str {
    path.rsplit_once('/').map_or("", |p| p.0)
}

/// What looks different from elsewhere in these files, if anything does.
fn changes<'a>(was: Side<'a>, now: Side<'a>, paths: BTreeSet<String>) -> Option<Changes<'a>> {
    let (mut all, mut grown) = (HashMap::new(), HashMap::new());
    let mut gone = BTreeSet::new();
    for path in paths.iter().filter(|p| was.files.contains_key(*p)) {
        let old = (was.read)(path).unwrap_or_default();
        let Some(new) = (now.read)(path) else {
            gone.insert(path.clone());
            continue;
        };
        let shown = [&old, &new].map(|text| given(path, text));
        let (old, new) = (defs(path, &old), defs(path, &new));
        for (name, was) in old {
            let now = new.get(&name).cloned().unwrap_or_default();
            if let Some(more) = Grown::new(&was, &now) {
                grown.insert((path.clone(), name.clone()), more);
            }
            let is_shown = |all: &[Def], given: &Given| {
                given.all || given.names.contains(&name) || all.iter().any(|d| d.shown)
            };
            // `export default memo(Cart)`
            let still = shown[0].default.as_ref() == Some(&name) && shown[1].default.is_some();
            let hidden = !now.is_empty()
                && is_shown(&was, &shown[0])
                && !is_shown(&now, &shown[1])
                && !still;
            if hidden || !alike(&was, &now) {
                all.insert((path.clone(), name), Change { old: was, new: now, hidden });
            }
        }
    }
    if all.is_empty() && grown.is_empty() && gone.is_empty() {
        return None;
    }
    let mut files = was.files;
    files.extend(now.files.clone());
    let (old, new) = (was.read, now.read.clone());
    let both = move |path: &str| {
        let (first, then) = if paths.contains(path) { (&old, &new) } else { (&new, &old) };
        first(path).or_else(|| then(path))
    };
    let before = Project::new(files, Box::new(both));
    let after = Project::new(now.files, Box::new(move |path| (now.read)(path)));
    let (defs, words) = Default::default();
    Some(Changes { all, grown, gone, before, after, defs, words })
}

/// What a file of JavaScript gives to others by a list. In other languages that is said where
/// something is defined.
#[derive(Default)]
struct Given {
    names: HashSet<String>,
    all: bool,
    /// What is the default one, with no name if it has none.
    default: Option<String>,
}

fn given(path: &str, text: &str) -> Given {
    match kind(path) {
        Some(Kind::Js) => {
            let scan = scan(path, text);
            let default = scan.given.iter().find(|g| g.0 == "default").map(|g| g.1.clone());
            let default = default.or(text.contains("export default").then(String::new));
            let names = scan.given.into_iter().map(|g| g.1).collect();
            // `module.exports = …`, `exports.total = …`
            Given { names, all: text.contains("exports"), default }
        }
        Some(Kind::Rust) => Given::default(),
        _ => Given { all: true, ..Given::default() },
    }
}

/// Gives the files whose path fits and that have a line which does.
type Find<'f> = &'f dyn Fn(&dyn Fn(&str) -> bool, &dyn Fn(&[u8]) -> bool) -> Vec<(String, Vec<u8>)>;

/// Words to look for in lines.
struct Words {
    all: HashSet<Vec<u8>>,
    /// If there are few, the quickest is to look for each.
    few: Vec<memchr::memmem::Finder<'static>>,
}

impl Words {
    fn new(all: &BTreeSet<String>) -> Words {
        let few = if all.len() > 4 { vec![] } else { all.iter().cloned().collect() };
        let few = few.iter().map(|w: &String| memchr::memmem::Finder::new(w).into_owned());
        Words { few: few.collect(), all: all.iter().map(|w| w.clone().into_bytes()).collect() }
    }

    fn are_in(&self, line: &[u8]) -> bool {
        let inside = |b: &u8| b.is_ascii_alphanumeric() || matches!(b, b'_' | b'$') || *b >= 128;
        if self.few.is_empty() {
            return line.split(|b| !inside(b)).any(|w| !w.is_empty() && self.all.contains(w));
        }
        self.few.iter().any(|word| {
            word.find_iter(line).any(|at| {
                let end = at + word.needle().len();
                !line[..at].last().is_some_and(inside) && !line.get(end).is_some_and(inside)
            })
        })
    }
}

impl Changes<'_> {
    /// The files of a language that name something which changed, with their text, and what it is
    /// called in them.
    fn who_names(&self, of: Kind, find: Find) -> (Vec<(String, String)>, Named) {
        let mut named = self.named(of);
        let mut found: BTreeMap<String, String> = BTreeMap::new();
        let mut todo: BTreeSet<String> = named.names.union(&named.modules).cloned().collect();
        for _ in 0..ROUNDS {
            if todo.is_empty() {
                break;
            }
            let test = Words::new(&todo);
            let mut more = BTreeSet::new();
            for (path, text) in find(&|path| kind(path) == Some(of), &|line| test.are_in(line)) {
                if found.contains_key(&path) || text.contains(&0) {
                    continue;
                }
                let text = String::from_utf8_lossy(&text).into_owned();
                // Passed on under another name: `export { total as sum } from "./cart"`.
                let scan = text.contains(" as ").then(|| self.before.scan(&path));
                for import in scan.iter().flat_map(|s| &s.imports) {
                    let passes = |local: &String| {
                        let given = scan.iter().flat_map(|s| &s.given).any(|g| g.1 == *local);
                        of != Kind::Js || import.passes || given
                    };
                    let other = |n: &&Name| {
                        let of = named.names.contains(&n.of);
                        of && n.local != n.of && !n.local.is_empty() && passes(&n.local)
                    };
                    more.extend(import.names.iter().filter(other).map(|n| n.local.clone()));
                }
                found.insert(path, text);
            }
            more.retain(|w| named.names.insert(w.clone()));
            todo = more;
        }
        (found.into_iter().collect(), named)
    }

    /// The languages in which something changed.
    fn kinds(&self) -> impl Iterator<Item = Kind> {
        self.places().filter_map(|p| kind(p))
    }

    /// The files where something changed.
    fn places(&self) -> impl Iterator<Item = &String> {
        self.all.keys().chain(self.grown.keys()).map(|k| &k.0).chain(&self.gone)
    }

    /// What a line has that uses one of them, in a language.
    fn named(&self, of: Kind) -> Named {
        let mut out = Named::default();
        out.modules.extend(self.gone.iter().map(|p| module(p).to_string()));
        for (path, name) in self.all.keys().filter(|k| kind(&k.0) == Some(of)) {
            out.names.insert(last(name).into());
            if name.contains('.') {
                out.parts.insert(last(name).into());
            }
            // `import Anything from "./cart"`
            let scan = self.before.scan(path);
            let default =
                name == "default" || scan.given.iter().any(|g| g.0 == "default" && g.1 == *name);
            if default {
                out.modules.extend(["default".to_string(), module(path).to_string()]);
            }
        }
        let grown = self.grown.keys().filter(|k| kind(&k.0) == Some(of));
        out.names.extend(grown.map(|k| last(&k.1).to_string()));
        out.names.retain(|w| !w.is_empty() && w != "default");
        out.modules.retain(|w| !w.is_empty());
        out
    }

    /// The lines that may use one of them. To find out what a name leads to takes a lot longer than
    /// to see that it is only the same word.
    fn lines_with(
        &self,
        (path, kind): (&str, Kind),
        all: Tokens,
        (scan, imported): (&Scan, &HashSet<&str>),
        named: &Named,
    ) -> BTreeSet<usize> {
        let near = |p: &str| p == path || kind == Kind::Go && dir_of(p) == dir_of(path);
        // Those that are known here without an import.
        let mut known: HashSet<&str> = self
            .all
            .keys()
            .chain(self.grown.keys())
            .filter(|k| near(&k.0))
            .map(|k| last(&k.1))
            .collect();
        for import in &scan.imports {
            for name in &import.names {
                if name.local.is_empty() {
                    // `use super::*`
                    known.extend(named.names.iter().map(|w| &w[..]));
                } else if named.names.contains(&name.of) || name.of == "default" {
                    known.insert(&name.local);
                }
            }
        }
        // In Go, the package may have another name than its folder.
        let is_module = |name: &str| imported.contains(name) || kind == Kind::Go;
        let in_import = |line: usize| {
            scan.imports.iter().any(|i| (i.lines.0..=i.lines.1).contains(&line))
                || scan.mods.iter().any(|m| m.line == line)
        };
        let uses = |at: usize| {
            let token = &all[at];
            if token.what == What::Text {
                return self.gone.iter().any(|g| token.text.contains(module(g)));
            }
            if token.what != What::Name {
                return false;
            }
            // `cart.total()`, and `shop.total()` if `shop` is imported.
            let after = || match at > 1 && is(all, at - 1, ".") {
                true => {
                    let of = name_at(all, at - 2).is_some_and(is_module);
                    named.parts.contains(token.text) || of
                }
                false => at > 0 && is(all, at - 1, ":"),
            };
            let there = || after() || imported.contains(token.text) || in_import(token.line);
            known.contains(token.text)
                || named.names.contains(token.text) && there()
                || named.modules.contains(token.text) && in_import(token.line)
        };
        (0..all.len()).filter(|&at| uses(at)).map(|at| all[at].line).collect()
    }

    /// How a version of a file uses what changed. `is_own` says of lines whether the uncommitted
    /// work has them.
    fn uses(&self, (path, text): (&str, &str), named: &Named) -> Vec<Odd> {
        let mut out = Vec::new();
        let Some(kind) = kind(path) else { return out };
        let all = tokens(path, text);
        let scan = scan_of(path, text, &all);
        let imported: HashSet<&str> =
            scan.imports.iter().flat_map(|i| &i.names).map(|n| &n.local[..]).collect();
        let lines = self.lines_with((path, kind), &all, (&scan, &imported), named);
        if lines.is_empty() {
            return out;
        }
        let ask = |project: &Project| {
            asked_about(project, path, text, &lines, &|name| named.parts.contains(name))
        };
        let Some(before) = ask(&self.before) else { return out };
        let after: OnceCell<ByPlace> = OnceCell::new();
        let read = || outline(path, text, &|_| None, &BTreeSet::new()).0;
        let local = OnceCell::new();
        let mut seen: HashSet<(usize, String)> = HashSet::new();
        for led in &before.led {
            // Where the same name leads once all of it is there.
            let now = || {
                let all = after.get_or_init(|| {
                    let mut out = ByPlace::new();
                    for led in ask(&self.after).map(|a| a.led).unwrap_or_default() {
                        out.entry((led.line, led.at)).or_default().push(led);
                    }
                    out
                });
                all.get(&(led.line, led.at)).map_or(&[][..], |l| l)
            };
            // The file itself is gone.
            let file = led.steps.iter().find_map(|s| match s {
                Step::File(f) | Step::Name(f, _) if self.gone.contains(f) => Some(f),
                _ => None,
            });
            if let Some(file) = file {
                if led.at.is_none() && now().iter().all(|l| !self.is_there(l)) {
                    let name = module(file).to_string();
                    if seen.insert((led.line, name.clone())) {
                        let why = format!("{file} is gone");
                        let (sure, worth) = (true, true);
                        out.push(Odd { name, line: led.line, why, sure, worth });
                    }
                }
                continue;
            }
            let has = |file: &str, name: &str| {
                self.all.contains_key(&(file.to_string(), name.to_string()))
                    || self.all.contains_key(&(file.to_string(), format!("{name}.__init__")))
            };
            let found = meant(led, &all, &has);
            let [one] = &found[..] else { continue };
            // A parameter that is called so, or the new definition itself.
            let other = |at: usize| {
                local.get_or_init(read).is_local(all[at].text, at) || is_head(kind, &all, at)
            };
            if one.at.is_some_and(other) {
                continue;
            }
            let part = led.steps.iter().any(|s| matches!(s, Step::Part(..)));
            let key = (one.file.clone(), format!("{}.__init__", one.name));
            let key = if self.all.contains_key(&key) {
                key
            } else {
                (one.file.clone(), one.name.clone())
            };
            let change = &self.all[&key];
            let private = change.hidden && one.file != path && !self.is_inside(path, &one.file);
            let used = one.at.and_then(|at| Some((at, place(path, &all, at)?)));
            let mut new = change.new.clone();
            let mut why = String::new();
            let mut certain = true;
            if new.is_empty() || private {
                // It may come from somewhere else now.
                let leads = now();
                let other = leads.iter().find_map(|l| self.defined(l, &one.file, private));
                match other {
                    Some(defs) => new = defs,
                    // `self.total` may be there in a class below this one.
                    None if part || one.name.contains('.') => {
                        let (of, name) = one.name.split_once('.').unwrap_or(("", &one.name));
                        match self.part(&one.file, of, name, 0) {
                            Some(false) => certain = !is_loose(path),
                            _ => continue,
                        }
                        new.clear();
                        why = "is gone".into();
                    }
                    None if leads.iter().any(|l| self.is_open(l, one, private)) => continue,
                    None => {
                        new.clear();
                        why = if private { "is not for others any more" } else { "is gone" }.into();
                    }
                }
            }
            // Without an import or anything before it, the name may have another meaning by now:
            // a parameter, or what comes after it in `{ total: 1 }`.
            let is_bare = |at: usize| {
                let after = at > 0 && (is(&all, at - 1, ".") || is(&all, at - 1, ":"));
                !after && !imported.contains(all[at].text)
            };
            if new.is_empty() && used.as_ref().is_some_and(|(at, u)| is_bare(*at) && !u.is_call()) {
                continue;
            }
            let fit = match &used {
                Some((_, place)) => {
                    if matches!(place.fits(&change.old, &new), Fit::No(..)) && !new.is_empty() {
                        continue;
                    }
                    place.fits(&new, &change.old)
                }
                None if new.is_empty() => Fit::No(String::new(), true),
                None => continue,
            };
            let (why, sure, worth) = match fit {
                Fit::Yes => continue,
                Fit::Open(why, worth) => (why, false, worth),
                Fit::No(_, sure) if !why.is_empty() => (why, sure && certain, true),
                Fit::No(why, sure) => (why, sure && certain, true),
            };
            if !seen.insert((one.at.unwrap_or(usize::MAX - led.line), key.1.clone())) {
                continue;
            }
            let line = one.at.map_or(led.line, |at| all[at].line);
            out.push(Odd { name: key.1, line, why, sure, worth });
        }
        if kind == Kind::Rust && !self.grown.is_empty() {
            self.arms(path, &all, &before.led, &scan, &mut out);
        }
        out
    }

    /// Each `match` without an arm for a variant that an enum has now.
    fn arms(&self, path: &str, all: Tokens, led: &[Led], scan: &Scan, out: &mut Vec<Odd>) {
        let leads = |l: &Led, to: &(String, String)| {
            l.steps.iter().any(|s| matches!(s, Step::Name(f, n) if *f == to.0 && *n == to.1))
        };
        let (found, around) = (OnceCell::new(), OnceCell::new());
        let place = Place::File(path.into());
        for (key, grown) in &self.grown {
            let of: HashSet<usize> =
                led.iter().filter(|l| leads(l, key)).filter_map(|l| l.at).collect();
            // `use Step::*`, also in a function.
            let in_import =
                |line| scan.imports.iter().any(|i| (i.lines.0..=i.lines.1).contains(&line));
            let known = |line| {
                let there =
                    |s: &Step| matches!(s, Step::Name(f, _) | Step::Part(f, ..) if *f == key.0);
                key.0 == path || led.iter().any(|l| l.line == line && l.steps.iter().any(there))
            };
            let is_use = |at: &usize| {
                let (token, name) = (&all[*at], last(&key.1));
                token.is_name(name) && in_import(token.line) && known(token.line)
            };
            let uses: Vec<usize> = (0..all.len()).filter(is_use).collect();
            let is_one = |at: usize, by_path: bool| {
                let name = all[at].text;
                grown.has(name)
                    && match at.checked_sub(3).filter(|_| by_path) {
                        Some(before) if all[before].is_name("Self") => {
                            let all_of = around.get_or_init(|| impls(all)).iter();
                            let here = all_of.filter(|i| (i.0..i.1).contains(&at));
                            here.max_by_key(|i| i.0).is_some_and(|i| {
                                let home = self.before.home(&place, all[i.2].text);
                                home == Some((Place::File(key.0.clone()), Some(key.1.clone())))
                            })
                        }
                        Some(before) => of.contains(&before),
                        None => uses.iter().any(|&u| used_from(all, u, name)),
                    }
            };
            for one in found.get_or_init(|| matches(all)) {
                for spot in one.spots(all, &is_one) {
                    out.extend(grown.lacks(&key.1, all, (one, &spot)));
                }
            }
        }
    }

    /// Whether some steps lead to a file that is there.
    fn is_there(&self, led: &Led) -> bool {
        led.steps.iter().any(|s| match s {
            Step::File(f) | Step::Name(f, _) => self.after.file(f).is_some(),
            _ => false,
        })
    }

    fn defs_after(&self, path: &str) -> Rc<Defs> {
        let known = self.defs.borrow().get(path).cloned();
        known.unwrap_or_else(|| {
            let new = Rc::new(defs(path, &self.after.text(path)));
            self.defs.borrow_mut().insert(path.into(), new.clone());
            new
        })
    }

    /// The definition a name leads to now, unless that is only the one in `file` which others
    /// don't see.
    fn defined(&self, led: &Led, file: &str, private: bool) -> Option<Vec<Def>> {
        led.steps.iter().rev().find_map(|s| {
            let (f, name) = match s {
                Step::Name(f, name) => (f, name.clone()),
                Step::Part(f, of, name) if !f.is_empty() => (f, format!("{of}.{name}")),
                _ => return None,
            };
            if private && f == file {
                return None;
            }
            let all = self.defs_after(f);
            all.get(&called(&all, &name)).cloned()
        })
    }

    /// Whether a type still has a method or a field, also by what it extends. `None` if the type
    /// is not there any more, or nobody can tell.
    fn part(&self, file: &str, of: &str, name: &str, deep: usize) -> Option<bool> {
        let outline = self.after.outline(file);
        let def = outline.types.get(of).filter(|d| !d.open && d.alias.is_none() && deep < 10)?;
        let impls = self.after.impls(file, of).into_iter();
        let mut all = vec![(file.to_string(), outline.clone())];
        if matches!(kind(file), Some(Kind::Rust | Kind::Go)) {
            all.extend(impls.map(|f| (f.to_string(), self.after.outline(&f))));
        }
        if all.iter().any(|(_, o)| !o.places(of, name).is_empty()) {
            return Some(true);
        }
        let traits = all.iter().flat_map(|(f, o)| {
            let of = o.impls.iter().filter(|i| is_for(&i.of, of));
            of.filter_map(move |i| Some((f, i.by.as_ref()?)))
        });
        for (file, above) in def.above.iter().map(|t| (&all[0].0, t)).chain(traits) {
            let Type::Named(path, _) = above else { return None };
            let last = path.last()?;
            match self.after.home(&Place::File(file.clone()), last) {
                Some((Place::File(f), Some(n))) => {
                    if self.part(&f, &n, name, deep + 1)? {
                        return Some(true);
                    }
                }
                // What these have is known, and nobody defines it anew by removing it.
                _ if USUAL.contains(&&last[..]) => {}
                _ => return None,
            }
        }
        Some(false)
    }

    fn words_after(&self, path: &str) -> Rc<HashSet<String>> {
        let known = self.words.borrow().get(path).cloned();
        known.unwrap_or_else(|| {
            let text = self.after.text(path);
            let all = tokens(path, &text);
            let all = all.iter().filter(|t| t.what == What::Name).map(|t| t.text.to_string());
            let new = Rc::new(all.collect());
            self.words.borrow_mut().insert(path.into(), Rc::clone(&new));
            new
        })
    }

    /// Whether a name that has no definition may be there in a way that can't be read.
    fn is_open(&self, led: &Led, of: &Meant, private: bool) -> bool {
        led.steps.iter().any(|s| match s {
            Step::Name(f, n) if !(private && *f == of.file) => {
                let last = last(n);
                let text = self.after.text(f);
                let words = self.words_after(f);
                let named = words.contains(last) || words.contains(self::last(&of.name));
                // Where each definition is written out, the name may be there for another reason.
                let written = match kind(f) {
                    Some(Kind::Go) => true,
                    Some(Kind::Rust) => !text.contains("macro_rules!"),
                    Some(Kind::Js) => !text.contains("exports"),
                    _ => false,
                };
                named && (!written || self.after.scan(f).defines.contains(last))
            }
            _ => false,
        })
    }

    /// In Rust, whether a file is in a module of another one, which sees all that is in there.
    fn is_inside(&self, path: &str, file: &str) -> bool {
        let mut path = path.to_string();
        for _ in 0..20 {
            match self.after.rust_parent(&path) {
                Some((parent, ..)) if parent == file => return true,
                Some((parent, ..)) => path = parent,
                None => break,
            }
        }
        false
    }
}
