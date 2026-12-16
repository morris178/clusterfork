//! What type something has, as far as the code says it: from what is declared, made or returned,
//! followed through imports. It is no type checker. Where the code doesn't say it in a form that
//! is known here, the answer is that nobody knows.

use crate::deep::code::{Kind, kind};
use crate::deep::follow::{Found, Place, Project};
use crate::deep::imports::{Import, Scan};
use crate::deep::known::{
    Gives, gives_own, handed, has_more, is_around, is_known, is_there, made, method, plain,
};
use crate::deep::outline::{Expr, Outline, Part, Type};
use std::any::Any;
use std::cell::{Cell, RefCell};
use std::collections::HashMap;
use std::rc::Rc;

/// Something from elsewhere whose type nobody has to know.
const FOREIGN: &str = "-";

/// All that something can be.
pub type Tys = Vec<Ty>;

#[derive(Clone, Debug, PartialEq)]
pub enum Ty {
    /// Of a type of the project: the file, its name there, and what is in its `<…>`.
    Of(Rc<str>, Rc<str>, Vec<Tys>),
    /// Of a type from elsewhere.
    Else(Rc<str>, Vec<Tys>),
    /// The type itself.
    Itself(Box<Ty>),
    Fun(Rc<Fun>),
    Module(Place),
    /// Something from a package that is not of the project, whatever it is, and whether what it
    /// gives can't be of the project either.
    Outside(Rc<str>, bool),
    Tuple(Vec<Tys>),
    /// All of these at once.
    Both(Vec<Tys>),
    Nothing,
    Unknown,
}

#[derive(Debug, PartialEq)]
pub struct Fun {
    at: At,
    value: Expr,
    env: Env,
    /// What comes of it has to be waited for.
    later: bool,
}

/// A file as a place where names mean something.
#[derive(Clone, Debug, PartialEq, Eq, Hash)]
struct At {
    file: Rc<str>,
    /// Not as the project has it, but as it was given.
    own: bool,
}

/// What the names stand for that can be any type.
type Env = Rc<Vec<(String, Tys)>>;

/// Where a type has something.
#[derive(Clone, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub struct Home {
    pub file: String,
    pub of: String,
    /// The method or the field, or the trait or the class that it comes with.
    pub name: String,
}

/// A value in the words of the file that has it.
pub struct Source {
    at: At,
    value: Expr,
    env: Env,
}

/// What is worked out once. Those with a number are kept, so it stays theirs.
#[derive(Clone, PartialEq, Eq, Hash)]
enum Key {
    /// A name at the top of a file.
    Top(At, String),
    /// A name by its token, and what the types around it stand for.
    Name(At, usize, usize),
    Source(usize),
    /// What a function returns.
    Fun(usize),
}

enum State {
    Done(Tys),
    /// It is being worked out, as the how-manieth.
    Open(usize),
    /// It was worked out with what another one had so far, which is still open.
    Draft(Tys, usize, usize),
}

/// A type of the project by its file and name, and what of it is looked for.
type Wanted = (Rc<str>, Rc<str>, String);

/// What was in the `<…>` of the type, and what became of it.
type Answer = (Vec<Tys>, Looked);

/// What became of looking for a method or a field.
#[derive(Clone)]
pub enum Looked {
    /// All places that say that the type has it, and what it is, or may be.
    Here(Vec<Home>, Vec<Rc<Source>>),
    /// The type has no such thing. All types that were looked at.
    /// One without a file is from elsewhere.
    Absent(Vec<Home>),
    /// It may be in something that nobody knows.
    Unclear,
}

pub struct Types<'a, 'p> {
    project: &'a Project<'p>,
    /// The file that is asked about, which may be another version than the project has.
    own: (Rc<str>, Rc<Outline>, Rc<Scan>),
    kind: Kind,
    /// How much may be worked out until it is enough, for one question and for all of them. Code
    /// can be made so that it would never end.
    fuel: Cell<usize>,
    all_fuel: Cell<usize>,
    deep: Cell<usize>,
    known: RefCell<HashMap<Key, State>>,
    /// Those that are being worked out, each with a number of its own.
    open: RefCell<Vec<usize>>,
    count: Cell<usize>,
    /// The first open one that something needed since this was last set.
    first: Cell<usize>,
    /// What has a number in a key, so that nothing else ever gets it.
    kept: RefCell<HashMap<usize, Rc<dyn Any>>>,
    /// By what was in the `<…>` of the type.
    parts: RefCell<HashMap<Wanted, Vec<Answer>>>,
    none: Env,
}

const FUEL: usize = 20_000;
const ALL_FUEL: usize = 400_000;
const DEEP: usize = 60;
const NONE: usize = usize::MAX;

fn unknown() -> Tys {
    vec![Ty::Unknown]
}

fn other(name: &str, args: Vec<Tys>) -> Tys {
    vec![Ty::Else(name.into(), args)]
}

fn itself(all: Tys) -> Tys {
    let one = |t| match t {
        Ty::Unknown | Ty::Nothing => t,
        t => Ty::Itself(Box::new(t)),
    };
    all.into_iter().map(one).collect()
}

fn join(all: impl IntoIterator<Item = Tys>) -> Tys {
    let mut out = Tys::new();
    for one in all.into_iter().flatten() {
        if !out.contains(&one) {
            out.push(one);
        }
    }
    // Too many to say anything.
    if out.len() > 12 { unknown() } else { out }
}

impl<'a, 'p> Types<'a, 'p> {
    /// For what a file asks, which is given with what it says about types.
    pub fn new(project: &'a Project<'p>, path: &str, outline: Outline, scan: Scan) -> Option<Self> {
        Some(Types {
            project,
            own: (path.into(), Rc::new(outline), Rc::new(scan)),
            kind: kind(path)?,
            fuel: Cell::new(0),
            all_fuel: Cell::new(ALL_FUEL),
            deep: Cell::new(0),
            known: RefCell::default(),
            open: RefCell::default(),
            count: Cell::new(0),
            first: Cell::new(NONE),
            kept: RefCell::default(),
            parts: RefCell::default(),
            none: Env::default(),
        })
    }

    /// What something in the file that is asked about can be.
    pub fn of(&self, expr: &Expr) -> Tys {
        self.fill();
        self.expr(&self.here(), expr, &self.none)
    }

    fn fill(&self) {
        self.deep.set(0);
        let some = self.all_fuel.get().min(FUEL);
        self.all_fuel.set(self.all_fuel.get() - some + self.fuel.get());
        self.fuel.set(some);
    }

    /// Works something out, unless that is done. If it needs itself for it, that adds nothing:
    /// `this.cart = this.cart || new Cart()`.
    fn once(&self, key: Key, what: impl FnOnce() -> Tys) -> Tys {
        match self.known.borrow().get(&key) {
            Some(State::Done(found)) => return found.clone(),
            Some(State::Open(n)) => {
                self.first.set(self.first.get().min(*n));
                return vec![];
            }
            Some(State::Draft(found, n, number)) if self.open.borrow().get(*n) == Some(number) => {
                self.first.set(self.first.get().min(*n));
                return found.clone();
            }
            _ => {}
        }
        if self.deep.get() >= DEEP || self.fuel.get() == 0 {
            return unknown();
        }
        let n = self.open.borrow().len();
        self.count.set(self.count.get() + 1);
        self.open.borrow_mut().push(self.count.get());
        self.known.borrow_mut().insert(key.clone(), State::Open(n));
        let before = self.first.replace(NONE);
        let found = self.deeper(unknown(), what);
        let first = self.first.get();
        let state = if first < n {
            State::Draft(found.clone(), first, self.open.borrow()[first])
        } else {
            State::Done(found.clone())
        };
        self.first.set(if first < n { before.min(first) } else { before });
        self.open.borrow_mut().pop();
        self.known.borrow_mut().insert(key, state);
        found
    }

    /// The number of something, for a key.
    fn number<T: 'static>(&self, one: &Rc<T>) -> usize {
        let number = Rc::as_ptr(one) as usize;
        self.kept.borrow_mut().entry(number).or_insert_with(|| one.clone());
        number
    }

    /// What a method or a field is, where it was found.
    fn source(&self, all: &[Rc<Source>]) -> Tys {
        let one = |s: &Rc<Source>| {
            self.once(Key::Source(self.number(s)), || self.expr(&s.at, &s.value, &s.env))
        };
        join(all.iter().map(one).collect::<Vec<_>>())
    }

    fn here(&self) -> At {
        At { file: self.own.0.clone(), own: true }
    }

    fn there(&self, file: &str) -> At {
        At { file: file.into(), own: false }
    }

    fn outline(&self, at: &At) -> Rc<Outline> {
        if at.own { self.own.1.clone() } else { self.project.outline(&at.file) }
    }

    fn scan(&self, at: &At) -> Rc<Scan> {
        if at.own { self.own.2.clone() } else { self.project.scan(&at.file) }
    }

    /// The versions there are of a file: as it was given, and as the project has it.
    fn versions(&self, file: &Rc<str>) -> Vec<At> {
        let mut out = vec![At { file: file.clone(), own: false }];
        if *file == self.own.0 {
            out.push(self.here());
        }
        out
    }

    fn deeper<T>(&self, otherwise: T, what: impl FnOnce() -> T) -> T {
        if self.deep.get() >= DEEP || self.fuel.get() == 0 {
            return otherwise;
        }
        self.fuel.set(self.fuel.get() - 1);
        self.deep.set(self.deep.get() + 1);
        let out = what();
        self.deep.set(self.deep.get() - 1);
        out
    }

    // ---- types ----

    fn types(&self, at: &At, all: &[Type], env: &Env) -> Vec<Tys> {
        all.iter().map(|t| self.typ(at, t, env)).collect()
    }

    fn typ(&self, at: &At, of: &Type, env: &Env) -> Tys {
        self.deeper(unknown(), || self.typ_here(at, of, env))
    }

    fn typ_here(&self, at: &At, of: &Type, env: &Env) -> Tys {
        match of {
            Type::Named(path, args) => {
                let args = self.types(at, args, env);
                self.named_type(at, path, args)
            }
            Type::Param(name, must) => match env.iter().rev().find(|e| e.0 == *name) {
                Some((_, all)) => all.clone(),
                // At least that. Who hands in more gets more back.
                None => match must.as_ref().map_or_else(unknown, |m| self.typ(at, m, env)) {
                    all if matches!(self.kind, Kind::Js | Kind::Python) && all != unknown() => {
                        vec![Ty::Both(vec![all, unknown()])]
                    }
                    all => all,
                },
            },
            Type::Either(all) => join(self.types(at, all, env)),
            Type::Both(all) => vec![Ty::Both(self.types(at, all, env))],
            Type::Tuple(all) => vec![Ty::Tuple(self.types(at, all, env))],
            Type::Of(expr) => self.expr(at, expr, env),
            Type::Itself(of) => itself(self.typ(at, of, env)),
            Type::Unknown => unknown(),
        }
    }

    fn named_type(&self, at: &At, path: &[String], args: Vec<Tys>) -> Tys {
        let Some(last) = path.last() else { return unknown() };
        if self.kind == Kind::Js && matches!(&last[..], "null" | "undefined" | "void") {
            return vec![Ty::Nothing];
        }
        let around = is_around(self.kind, last);
        let found = if last == "[]" { vec![] } else { self.type_at(at, path) };
        if found.is_empty() || found == unknown() {
            let there = path.len() == 1 && is_there(self.kind, last);
            let std = self.kind == Kind::Rust
                && matches!(&path[0][..], "std" | "core" | "alloc")
                && path.len() > 1;
            return if there || std { self.elsewhere(last, args) } else { unknown() };
        }
        let one = |t: Ty| match t {
            Ty::Itself(of) => match *of {
                Ty::Of(file, name, _) => self.instance(&file, &name, args.clone()),
                of => vec![of],
            },
            // A type from a package.
            Ty::Outside(..) if around && !args.is_empty() => args[0].clone(),
            // Python says with `[]` what is in it, but seldom does. The others have to.
            Ty::Outside(_, plain) => {
                self.outside(last, args.clone(), plain || self.kind != Kind::Python)
            }
            // `let Cart: typeof import("./cart")`
            Ty::Module(_) | Ty::Fun(_) | Ty::Unknown => unknown(),
            t => vec![t],
        };
        join(found.into_iter().map(one))
    }

    fn elsewhere(&self, name: &str, mut args: Vec<Tys>) -> Tys {
        if is_around(self.kind, name) && !args.is_empty() {
            return args.remove(0);
        }
        // What can be anything says nothing.
        if matches!(name, "any" | "unknown" | "Any" | "object" | "Object" | "Function" | "Callable")
            || self.kind == Kind::Js && name == "Record" && args.len() != 2
        {
            return unknown();
        }
        if self.kind == Kind::Js && name == "Record" {
            return vec![Ty::Else("Record".into(), args)];
        }
        // `impl Iterator<Item = A>`, of which it is all there is in the brackets.
        other(plain(self.kind, name), args)
    }

    /// Something of a type of the project, or what it is another name for.
    fn instance(&self, file: &Rc<str>, name: &Rc<str>, args: Vec<Tys>) -> Tys {
        for at in self.versions(file) {
            let outline = self.outline(&at);
            let Some(def) = outline.types.get(&name[..]) else { continue };
            if let Some(alias) = def.alias.as_ref().filter(|_| self.kind != Kind::Go) {
                let env = self.env(&def.params, &args);
                return self.typ(&at, alias, &env);
            }
        }
        vec![Ty::Of(file.clone(), name.clone(), args)]
    }

    fn env(&self, params: &[String], args: &[Tys]) -> Env {
        let of = |n: usize| args.get(n).cloned().unwrap_or_else(unknown);
        Rc::new(params.iter().enumerate().map(|(n, p)| (p.clone(), of(n))).collect())
    }

    /// What a path stands for where a type is meant.
    fn type_at(&self, at: &At, path: &[String]) -> Tys {
        let outline = self.outline(at);
        if path.len() == 2 && self.kind == Kind::Rust {
            // `Kind::Late(x)` in a pattern.
            let both = path.join("::");
            if outline.types.contains_key(&both) {
                return itself(vec![Ty::Of(at.file.clone(), both.into(), vec![])]);
            }
        }
        if path.len() == 1 && outline.types.contains_key(&path[0]) {
            return itself(vec![Ty::Of(at.file.clone(), path[0][..].into(), vec![])]);
        }
        let found = self.path(at, path);
        if self.kind != Kind::Rust || path.len() < 2 {
            return found;
        }
        // The same of one that is defined elsewhere.
        let (last, before) = path.split_last().expect("there are two");
        let variant = self.path(at, before).into_iter().find_map(|t| match t {
            Ty::Itself(of) => match *of {
                Ty::Of(file, name, _) => {
                    let both: Rc<str> = format!("{name}::{last}").into();
                    let has = self.project.outline(&file).types.contains_key(&both[..]);
                    has.then(|| Ty::Itself(Box::new(Ty::Of(file, both, vec![]))))
                }
                _ => None,
            },
            _ => None,
        });
        variant.map_or(found, |v| vec![v])
    }

    // ---- names ----

    /// What a name that is not from within a function stands for, with what is after it.
    fn path(&self, at: &At, path: &[String]) -> Tys {
        self.deeper(unknown(), || {
            if self.kind == Kind::Rust && path.len() > 1 {
                return self.rust_path(at, path);
            }
            let Some((first, rest)) = path.split_first() else { return unknown() };
            let mut found = self.top(at, first);
            for name in rest {
                let all = found.iter().map(|t| self.member(t, name));
                found = join(all.collect::<Vec<_>>());
            }
            found
        })
    }

    fn rust_path(&self, at: &At, path: &[String]) -> Tys {
        let outline = self.outline(at);
        let follow = |mut found: Tys, rest: &[String]| {
            for name in rest {
                found = join(found.iter().map(|t| self.member(t, name)).collect::<Vec<_>>());
            }
            found
        };
        if outline.types.contains_key(&path[0]) {
            let first = itself(vec![Ty::Of(at.file.clone(), path[0][..].into(), vec![])]);
            return follow(first, &path[1..]);
        }
        let parts: Vec<&str> = path.iter().map(|p| &p[..]).collect();
        if let Some((file, rest)) = self.project.rust_path(&at.file, 0, &parts, 0) {
            let Some((first, rest)) = rest.split_first() else {
                return vec![Ty::Module(Place::File(file))];
            };
            // The file itself, of which only its own version may know the name.
            if file[..] != at.file[..] || *first != path[0] {
                return follow(self.home(&Place::File(file), first), rest);
            }
        }
        if matches!(parts[0], "std" | "core" | "alloc") {
            return vec![Ty::Outside(parts[parts.len() - 1].into(), true)];
        }
        match self.top(at, parts[0]) {
            // A crate needs no `use`.
            found if found == unknown() && parts[0].starts_with(char::is_lowercase) => {
                vec![Ty::Outside(parts[parts.len() - 1].into(), false)]
            }
            found => follow(found, &path[1..]),
        }
    }

    /// A name at the top of a file: defined there, imported, or there without that.
    fn top(&self, at: &At, name: &str) -> Tys {
        self.once(Key::Top(at.clone(), name.to_string()), || self.top_here(at, name))
    }

    fn top_here(&self, at: &At, name: &str) -> Tys {
        let outline = self.outline(at);
        if let Some((value, _)) = outline.values.get(name) {
            let of = self.expr(at, value, &self.none);
            // `function Cart() {}` is a type as well if it has parts.
            if outline.types.contains_key(name) && matches!(of[..], [Ty::Fun(_)] | [Ty::Unknown]) {
                return itself(vec![Ty::Of(at.file.clone(), name.into(), vec![])]);
            }
            return of;
        }
        if outline.types.contains_key(name) {
            return itself(vec![Ty::Of(at.file.clone(), name.into(), vec![])]);
        }
        let scan = self.scan(at);
        let imports = scan.imports.iter().filter(|i| !i.passes);
        let mut found = imports.flat_map(|i| i.names.iter().map(move |n| (i, n)));
        let is_it = |import: &Import, local: &str| {
            local == name
                || self.kind == Kind::Go
                    && import.from.ends_with(local)
                    && matches!(self.project.resolve(&at.file, import), Found::Here(Place::Dir(dir))
                        if self.project.go_package(&dir).as_deref() == Some(name))
        };
        if let Some((import, one)) = found.find(|(i, n)| !n.local.is_empty() && is_it(i, &n.local))
        {
            if self.kind == Kind::Rust {
                let path = import.from.split("::").filter(|p| !p.is_empty());
                let path: Vec<String> = path.chain([&one.of[..]]).map(String::from).collect();
                let parts: Vec<&str> = path.iter().map(|p| &p[..]).collect();
                if parts == [name] {
                    return vec![Ty::Outside(name.into(), false)];
                }
                let Some((file, rest)) = self.project.rust_path(&at.file, import.depth, &parts, 0)
                else {
                    let std = matches!(parts[0], "std" | "core" | "alloc");
                    return vec![Ty::Outside(one.of[..].into(), std)];
                };
                let Some((first, rest)) = rest.split_first() else {
                    return vec![Ty::Module(Place::File(file))];
                };
                let mut found = match file[..] == at.file[..] && *first == name {
                    true => return unknown(),
                    false => self.home(&Place::File(file), first),
                };
                for name in rest {
                    found = join(found.iter().map(|t| self.member(t, name)).collect::<Vec<_>>());
                }
                return found;
            }
            return match self.project.resolve(&at.file, import) {
                Found::Here(place) if one.of == "*" => vec![Ty::Module(place)],
                Found::Here(place) => self.home(&place, &one.of),
                Found::Elsewhere => {
                    let of = if one.of == "*" || one.of == "default" { name } else { &one.of };
                    vec![Ty::Outside(of.into(), gives_own(self.kind, &import.from, of))]
                }
                Found::Unknown => unknown(),
            };
        }
        // What comes with everything of a module, or is in the same package.
        let place = match self.kind {
            Kind::Go => Place::Dir(at.file.rsplit_once('/').map_or("", |p| p.0).to_string()),
            _ => Place::File(at.file.to_string()),
        };
        let all =
            scan.imports.iter().any(|i| i.names.iter().any(|n| n.of == "*" && n.local.is_empty()));
        if self.kind == Kind::Go || all || at.own {
            let found = self.project.home(&place, name);
            if let Some((place, name)) = found
                && !(at.own && place == Place::File(at.file.to_string()) && all)
            {
                return self.placed(&place, name.as_deref());
            }
        }
        match is_there(self.kind, name) {
            true => vec![Ty::Outside(name.into(), gives_own(self.kind, "", name))],
            false => unknown(),
        }
    }

    /// What a module has under a name, wherever it is from.
    fn home(&self, place: &Place, name: &str) -> Tys {
        if let Place::File(file) = place {
            // The outline knows what is made by macros and set with `exports`.
            let outline = self.project.outline(file);
            let given = self.project.scan(file);
            let given = given.given.iter().any(|g| g.0 == name);
            if !given && (outline.values.contains_key(name) || outline.types.contains_key(name)) {
                return self.top(&self.there(file), name);
            }
        }
        match self.project.home(place, name) {
            Some((place, name)) => self.placed(&place, name.as_deref()),
            None => self.exported(place, name),
        }
    }

    fn placed(&self, place: &Place, name: Option<&str>) -> Tys {
        match (place, name) {
            (place, None) => vec![Ty::Module(place.clone())],
            (Place::File(file), Some(name)) => self.top(&self.there(file), name),
            (Place::Dir(_), Some(_)) => unknown(),
        }
    }

    /// `module.exports = { total }`
    fn exported(&self, place: &Place, name: &str) -> Tys {
        let Place::File(file) = place else { return unknown() };
        let outline = self.project.outline(file);
        if self.kind != Kind::Js || !outline.values.contains_key("module.exports") {
            return unknown();
        }
        let all = self.top(&self.there(file), "module.exports");
        if matches!(name, "default" | "*") {
            return all;
        }
        join(all.iter().map(|t| self.member(t, name)).collect::<Vec<_>>())
    }

    // ---- values ----

    fn expr(&self, at: &At, expr: &Expr, env: &Env) -> Tys {
        self.deeper(unknown(), || self.expr_here(at, expr, env))
    }

    fn expr_here(&self, at: &At, expr: &Expr, env: &Env) -> Tys {
        let of = |e: &Expr| self.expr(at, e, env);
        let each =
            |e: &Expr, what: &dyn Fn(&Ty) -> Tys| join(of(e).iter().map(what).collect::<Vec<_>>());
        match expr {
            Expr::Name(path, token) => {
                if path.len() > 1 || *token == NONE {
                    return self.path(at, path);
                }
                self.once(Key::Name(at.clone(), *token, self.number(env)), || {
                    match self.outline(at).named(&path[0], *token) {
                        Some(value) => self.expr(at, &value, env),
                        None => self.path(at, path),
                    }
                })
            }
            Expr::Is(of) => self.typ(at, of, env),
            Expr::Itself(of) => itself(self.typ(at, of, env)),
            Expr::Member(of, name) => each(of, &|t| self.member(t, name)),
            Expr::With(of, args) => {
                let args = self.types(at, args, env);
                each(of, &|t| self.with(t, &args))
            }
            Expr::Call(called, given) => {
                let given = given.as_deref().map(|g| (at, g, env));
                self.call(at, called, given, env)
            }
            Expr::New(of) => each(of, &|t| self.make(t)),
            Expr::Item(of) => each(of, &|t| self.item(t)),
            Expr::At(of) => each(of, &|t| self.indexed(t)),
            Expr::Slice(of) | Expr::Sum(of) => {
                let sum = matches!(expr, Expr::Sum(_));
                each(of, &|t| match t {
                    Ty::Of(..) | Ty::Both(_) if sum => unknown(),
                    t => vec![t.clone()],
                })
            }
            Expr::Inner(of) => each(of, &|t| self.inner(t, 0)),
            Expr::Fail(of) => each(of, &|t| self.inner(t, 1)),
            Expr::Wrap(name, inner) => other(name, vec![of(inner)]),
            Expr::Part(of, n) => each(of, &|t| self.nth(t, *n)),
            Expr::Handed(to, method, n) => each(to, &|t| self.handed(t, method, *n)),
            Expr::Fun(value) | Expr::Later(value) => vec![Ty::Fun(Rc::new(Fun {
                at: at.clone(),
                value: (**value).clone(),
                env: env.clone(),
                later: matches!(expr, Expr::Later(_)),
            }))],
            Expr::Tuple(all) => vec![Ty::Tuple(all.iter().map(of).collect())],
            Expr::List(one) => match &**one {
                Expr::Nothing => other("[]", vec![unknown()]),
                one => other("[]", vec![of(one)]),
            },
            Expr::Map(key, value) => {
                let name = if self.kind == Kind::Python { "dict" } else { "Map" };
                other(name, vec![of(key), of(value)])
            }
            Expr::Either(all) => {
                let all = join(all.iter().map(of).collect::<Vec<_>>());
                // `cart || null` is a cart wherever something is done with it.
                let some: Tys = all.iter().filter(|t| **t != Ty::Nothing).cloned().collect();
                if some.is_empty() { all } else { some }
            }
            Expr::Import(from) => {
                let import = Import { from: from.clone(), ..Import::default() };
                match self.project.resolve(&at.file, &import) {
                    Found::Here(place) => vec![Ty::Module(place)],
                    Found::Elsewhere => {
                        let name = from.rsplit('/').next().unwrap_or(from);
                        vec![Ty::Outside(name.into(), gives_own(self.kind, from, name))]
                    }
                    Found::Unknown => unknown(),
                }
            }
            Expr::Nothing => vec![Ty::Nothing],
            Expr::Unknown => unknown(),
        }
    }

    /// What a function gets that is given to a method of something.
    fn handed(&self, of: &Ty, method: &str, n: usize) -> Tys {
        let all =
            |all: Tys| join(all.iter().map(|t| self.handed(t, method, n)).collect::<Vec<_>>());
        match of {
            Ty::Else(name, args) => match handed(self.kind, name, method, n) {
                Some(gives) => self.gives(Gives(gives), of, args, None),
                None if self.is_foreign(of) && !matches!(method, "fold" | "reduce") => {
                    other(FOREIGN, vec![])
                }
                None => unknown(),
            },
            Ty::Tuple(all) if self.kind == Kind::Js => match handed(self.kind, "[]", method, n) {
                Some("0") => join(all.clone()),
                _ => unknown(),
            },
            // `type Carts []Cart`
            Ty::Of(file, name, args) if self.kind == Kind::Go => {
                self.underlying(file, name, args).map_or_else(unknown, all)
            }
            Ty::Of(..) | Ty::Both(_) if self.kind == Kind::Rust => match self.item(of) {
                item if item == unknown() => item,
                item => all(other("Iter", vec![item])),
            },
            _ => unknown(),
        }
    }

    /// With types given for it: `Vec::<Cart>`, `Cart<Item>`.
    fn with(&self, of: &Ty, args: &[Tys]) -> Tys {
        match of {
            Ty::Itself(of) => itself(match &**of {
                Ty::Of(file, name, _) => self.instance(file, name, args.to_vec()),
                Ty::Else(name, _) => self.elsewhere(name, args.to_vec()),
                _ => return unknown(),
            }),
            Ty::Outside(name, plain) => itself(self.outside(name, args.to_vec(), *plain)),
            one => vec![one.clone()],
        }
    }

    fn call(&self, at: &At, called: &Expr, given: Option<(&At, &Expr, &Env)>, env: &Env) -> Tys {
        let (called, types) = match called {
            Expr::With(inner, args) => (&**inner, self.types(at, args, env)),
            other => (other, vec![]),
        };
        if let Expr::Member(of, name) = called {
            let all = self.expr(at, of, env);
            let one = |t: &Ty| self.call_method(t, name, &types, given);
            return join(all.iter().map(one).collect::<Vec<_>>());
        }
        if let Expr::Name(path, _) = called
            && path.len() == 1
            && path[0] == "super"
        {
            // `super().total()`: as if it were its own, which is good enough for a type.
            return match self.outline(at).named("self", token_of(called)) {
                Some(own) => self.expr(at, &own, env),
                None => unknown(),
            };
        }
        let of = match called {
            // `Rc::new(x)`, `Object.keys(x)` of those that everybody has.
            Expr::Name(path, _) if path.len() == 2 && self.kind == Kind::Rust => {
                let first = self.type_at(at, &path[..1]);
                // `Names::new()` with `type Names = BTreeSet<String>;`
                if let [Ty::Itself(of)] = &first[..]
                    && let Ty::Of(file, own, args) = &**of
                    && let [real @ Ty::Else(..)] = &self.instance(file, own, args.clone())[..]
                {
                    let real = Ty::Itself(Box::new(real.clone()));
                    return self.call_method(&real, &path[1], &types, given);
                }
                let there = first == unknown() && is_there(self.kind, &path[0]);
                let outside = match &first[..] {
                    [Ty::Outside(name, plain)] => Some((name.to_string(), *plain)),
                    _ if there => Some((path[0].clone(), true)),
                    _ => None,
                };
                if let Some((name, plain)) = outside {
                    return self.make_of((&name, plain), &path[1], given, &types);
                }
                self.expr(at, called, env)
            }
            _ => self.expr(at, called, env),
        };
        let of = match called {
            // `Cart::open()`, if a cart has an `open` as well.
            Expr::Name(path, _)
                if path.len() > 1 && !of.iter().any(|t| !matches!(t, Ty::Of(..))) =>
            {
                let (last, before) = path.split_last().expect("there are two");
                let all = self.path(at, before);
                join(all.iter().map(|t| self.method_of(t, last)).collect::<Vec<_>>())
            }
            _ => of,
        };
        let one = |t: &Ty| match t {
            Ty::Outside(name, plain) => match made(self.kind, name) {
                Some(gives) => self.gives(gives, &Ty::Unknown, &types, given),
                None if !name.starts_with(char::is_uppercase)
                    && (*plain || self.kind == Kind::Rust)
                    && self.are_foreign(&types)
                    && self.keeps(name, given) =>
                {
                    other(FOREIGN, vec![])
                }
                None => self.make(&match &types[..] {
                    [] => t.clone(),
                    args => Ty::Itself(Box::new(Ty::Else(name.clone(), args.to_vec()))),
                }),
            },
            t => self.called(t),
        };
        join(of.iter().map(one).collect::<Vec<_>>())
    }

    /// `Vec::new()`, `HashMap::with_capacity(1)`
    fn make_of(
        &self,
        (of, is_plain): (&str, bool),
        name: &str,
        given: Option<(&At, &Expr, &Env)>,
        types: &[Tys],
    ) -> Tys {
        for of in [of, plain(self.kind, of)] {
            if let Some(gives) = made(self.kind, &format!("{of}.{name}")) {
                return self.gives(gives, &Ty::Unknown, types, given);
            }
        }
        let makes = matches!(name, "new" | "with_capacity" | "default" | "from" | "from_iter");
        if makes {
            return self.outside(of, vec![], is_plain || is_known(self.kind, of));
        }
        if self.keeps(name, given) { other(FOREIGN, vec![]) } else { unknown() }
    }

    /// Something of a type from elsewhere. Without a word on what is in it, that may be of the
    /// project, unless it is known that there is nothing in it.
    fn outside(&self, name: &str, args: Vec<Tys>, is_plain: bool) -> Tys {
        let args = if args.is_empty() && !is_plain { vec![unknown()] } else { args };
        self.elsewhere(name, args)
    }

    /// Whether what a function from elsewhere gives is from there, too, whatever it gets.
    fn keeps(&self, name: &str, given: Option<(&At, &Expr, &Env)>) -> bool {
        // These give what somebody wants to have.
        const ANY: &[&str] = &[
            "into",
            "try_into",
            "parse",
            "collect",
            "sum",
            "product",
            "fold",
            "try_fold",
            "load",
            "default",
            "deserialize",
            "downcast",
            "downcast_ref",
            "downcast_mut",
            "from_str",
            "from_slice",
            "from_reader",
            "from_value",
            "borrow",
            "query_row",
            "query_map",
            "getattr",
            "next",
            "iter",
            "map",
            "filter",
            "zip",
            "reduce",
            "super",
            "vars",
        ];
        let returned = |(at, expr, env): (&At, &Expr, &Env)| match expr {
            Expr::Fun(_) | Expr::Later(_) => {
                let all = self.expr(at, expr, env);
                all.iter().flat_map(|t| self.called(t)).all(|t| self.is_foreign(&t))
            }
            _ => true,
        };
        (!ANY.contains(&name) || self.kind == Kind::Js) && given.is_none_or(returned)
    }

    /// What something gives that is all from elsewhere.
    fn foreign(&self, of: &Ty) -> Tys {
        if self.is_foreign(of) { other(FOREIGN, vec![]) } else { unknown() }
    }

    /// The same for all that is said in a `<…>`.
    fn are_foreign(&self, all: &[Tys]) -> bool {
        all.iter().flatten().all(|t| self.is_foreign(t))
    }

    /// Whether neither it nor anything in it is of the project.
    fn is_foreign(&self, of: &Ty) -> bool {
        let all = |args: &[Tys]| args.iter().flatten().all(|t| self.is_foreign(t));
        match of {
            Ty::Else(name, args) => all(args) && !(args.is_empty() && has_more(name)),
            Ty::Tuple(args) | Ty::Both(args) => all(args),
            Ty::Itself(of) => self.is_foreign(of),
            Ty::Nothing => true,
            Ty::Outside(_, is_plain) => *is_plain,
            Ty::Of(..) | Ty::Fun(_) | Ty::Module(_) | Ty::Unknown => false,
        }
    }

    fn call_method(
        &self,
        of: &Ty,
        name: &str,
        types: &[Tys],
        given: Option<(&At, &Expr, &Env)>,
    ) -> Tys {
        let of_kind = |name: &str| self.kind == Kind::Rust && !name.is_empty();
        match of {
            Ty::Else(own, args) => {
                if of_kind(own)
                    && matches!(name, "collect" | "sum" | "product" | "into" | "parse" | "try_into")
                    && let [one] = types
                {
                    let one = self.collected(one, own, args);
                    let fails = matches!(name, "parse" | "try_into");
                    return if fails { other("Result", vec![one]) } else { one };
                }
                if of_kind(own) && is_around(self.kind, own) {
                    return unknown();
                }
                match method(self.kind, own, name) {
                    Some(gives) => self.gives(gives, of, args, given),
                    None if self.kind == Kind::Rust
                        && matches!(name, "clone" | "to_owned" | "by_ref") =>
                    {
                        vec![of.clone()]
                    }
                    None if self.is_foreign(of)
                        && self.are_foreign(types)
                        && self.keeps(name, given) =>
                    {
                        other(FOREIGN, vec![])
                    }
                    None => unknown(),
                }
            }
            Ty::Tuple(all) => {
                let list = Ty::Else("[]".into(), vec![join(all.clone())]);
                match self.kind {
                    Kind::Js | Kind::Python => self.call_method(&list, name, types, given),
                    _ if name == "clone" => vec![of.clone()],
                    _ => unknown(),
                }
            }
            Ty::Outside(own, is_plain) => match made(self.kind, &format!("{own}.{name}")) {
                Some(gives) => self.gives(gives, &Ty::Unknown, types, given),
                // `date.today()` gives a date. What `os.open()` gives is at least of nobody here.
                None if *is_plain && self.are_foreign(types) => {
                    self.called_by(&Ty::Outside(name.into(), true), given)
                }
                None => unknown(),
            },
            Ty::Itself(own) if matches!(**own, Ty::Else(..)) => {
                let Ty::Else(own, args) = &**own else { return unknown() };
                match self.make_of((own, true), name, given, types) {
                    // `Vec::<Cart>::new()`
                    made if !args.is_empty() => match &made[..] {
                        [Ty::Else(name, _)] => vec![Ty::Else(name.clone(), args.clone())],
                        _ => made,
                    },
                    made => made,
                }
            }
            _ => {
                let found = self.method_of(of, name);
                let same = self.kind == Kind::Rust
                    && matches!(
                        name,
                        "clone"
                            | "to_owned"
                            | "borrow"
                            | "borrow_mut"
                            | "as_ref"
                            | "as_mut"
                            | "by_ref"
                    );
                if same && found == unknown() && matches!(of, Ty::Of(..) | Ty::Both(_)) {
                    return vec![of.clone()];
                }
                // `cart.into_iter()` of what is one itself.
                join(found.iter().map(|t| self.called(t)).collect::<Vec<_>>())
            }
        }
    }

    /// What something has under this name that can be called.
    fn method_of(&self, of: &Ty, name: &str) -> Tys {
        if let Looked::Here(_, found) = self.look_for(of, name, true) {
            return self.source(&found);
        }
        self.member(of, name)
    }

    /// `collect::<Vec<_>>()`
    fn collected(&self, into: &Tys, from: &str, args: &[Tys]) -> Tys {
        match (&into[..], from) {
            ([Ty::Else(name, inner)], "Iter")
                if &name[..] == "[]" && inner.first().is_none_or(|i| *i == unknown()) =>
            {
                vec![Ty::Else(name.clone(), args.to_vec())]
            }
            _ => into.clone(),
        }
    }

    /// What comes of calling something.
    fn called(&self, of: &Ty) -> Tys {
        match of {
            Ty::Fun(f) => {
                let key = Key::Fun(self.number(f));
                let value = self.once(key, || self.expr(&f.at, &f.value, &f.env));
                match f.later {
                    // What waits for a promise and gives it on gives one, not two.
                    true if self.kind == Kind::Js => {
                        let all = value.iter().map(|t| match t {
                            Ty::Else(name, _) if &name[..] == "Promise" => self.inner(t, 0),
                            t => vec![t.clone()],
                        });
                        other("Promise", vec![join(all.collect::<Vec<_>>())])
                    }
                    true => other("Promise", vec![value]),
                    false => value,
                }
            }
            // `Cart()` in Python, `Cart(1)` of a tuple in Rust, `Cart(x)` in Go.
            Ty::Itself(_) if self.kind != Kind::Js => self.make(of),
            Ty::Of(..) if self.kind == Kind::Python => {
                let found = self.member(of, "__call__");
                join(
                    found
                        .iter()
                        .map(|t| if matches!(t, Ty::Fun(_)) { self.called(t) } else { unknown() })
                        .collect::<Vec<_>>(),
                )
            }
            Ty::Nothing => vec![Ty::Nothing],
            _ => unknown(),
        }
    }

    /// What a function from elsewhere gives that gets this.
    fn called_by(&self, of: &Ty, given: Option<(&At, &Expr, &Env)>) -> Tys {
        match of {
            Ty::Outside(name, true)
                if !name.starts_with(char::is_uppercase) && self.keeps(name, given) =>
            {
                other(FOREIGN, vec![])
            }
            of => self.make(of),
        }
    }

    /// `new Cart()`
    fn make(&self, of: &Ty) -> Tys {
        match of {
            Ty::Itself(of) => vec![(**of).clone()],
            Ty::Outside(name, is_plain) => {
                let like_type = name.trim_start_matches('_').starts_with(char::is_uppercase);
                let basic = is_there(self.kind, name) && self.kind != Kind::Js;
                match like_type || basic {
                    true => self.outside(name, vec![], *is_plain || basic),
                    false => unknown(),
                }
            }
            // `const Cart = require("./cart")`
            Ty::Module(place) if self.kind == Kind::Js => {
                let found = self.exported(place, "*");
                join(
                    found
                        .iter()
                        .filter(|t| !matches!(t, Ty::Module(_)))
                        .map(|t| self.make(t))
                        .collect::<Vec<_>>(),
                )
            }
            _ => unknown(),
        }
    }

    /// What a method gives by the table of those that everybody knows.
    fn gives(
        &self,
        gives: Gives,
        own: &Ty,
        args: &[Tys],
        given: Option<(&At, &Expr, &Env)>,
    ) -> Tys {
        let given_type = || given.map_or_else(unknown, |(at, expr, env)| self.expr(at, expr, env));
        let returned = || {
            let all = given_type();
            join(all.iter().map(|t| self.called(t)).collect::<Vec<_>>())
        };
        let items = |all: Tys| join(all.iter().map(|t| self.item(t)).collect::<Vec<_>>());
        let one = |text: &str| -> Tys {
            match text {
                "=" => vec![own.clone()],
                "0" => args.first().cloned().unwrap_or_else(unknown),
                "1" => args.get(1).cloned().unwrap_or_else(unknown),
                "0.0" => items(args.first().cloned().unwrap_or_else(unknown)),
                "fn" => returned(),
                "fn.0" => items(returned()),
                "fn.then" => join(returned().iter().map(|t| self.inner(t, 0)).collect::<Vec<_>>()),
                "given" => given_type(),
                "given.0" => items(given_type()),
                "given.type" => itself(given_type()),
                "given.type.value" => {
                    let of = |t: &Ty| self.make(t);
                    join(given_type().iter().map(of).collect::<Vec<_>>())
                }
                // `useState<Cart>()`, `useState(cart)`, `useState(() => cart)`
                "state" => {
                    let first = args.first().cloned().unwrap_or_else(given_type);
                    let some = first.iter().map(|t| match t {
                        Ty::Fun(_) => self.called(t),
                        Ty::Nothing => unknown(),
                        t => vec![t.clone()],
                    });
                    join(some.collect::<Vec<_>>())
                }
                "?" => unknown(),
                name => other(name, vec![]),
            }
        };
        parse_gives(gives.0, &one)
    }

    /// What is in an `Option`, or comes of waiting.
    fn inner(&self, of: &Ty, nth: usize) -> Tys {
        match of {
            Ty::Else(name, _) if &name[..] == FOREIGN => vec![of.clone()],
            Ty::Else(name, args) => match &name[..] {
                "Option" | "Result" | "Promise" | "Future" | "Poll" | "LockResult"
                | "ControlFlow" | "IoResult" => args.get(nth).cloned().unwrap_or_else(unknown),
                _ if self.kind == Kind::Js => vec![of.clone()],
                _ => self.foreign(of),
            },
            Ty::Of(file, name, args) if self.kind == Kind::Rust => {
                match self.part_value(file, name, args, "Output") {
                    Some(found) => join(found.iter().map(|t| self.make(t)).collect::<Vec<_>>()),
                    None => unknown(),
                }
            }
            Ty::Of(..) | Ty::Module(_) if self.kind == Kind::Js => vec![of.clone()],
            Ty::Both(all) => {
                // `impl Future<Output = A> + Send`
                let found =
                    all.iter().flatten().map(|t| self.inner(t, nth)).find(|f| *f != unknown());
                found.unwrap_or_else(unknown)
            }
            Ty::Nothing => vec![Ty::Nothing],
            _ => unknown(),
        }
    }

    /// One after the other of all that something has.
    fn item(&self, of: &Ty) -> Tys {
        match of {
            Ty::Else(name, _) if &name[..] == FOREIGN => vec![of.clone()],
            Ty::Else(name, args) => match &name[..] {
                "[]" | "Iter" | "Option" | "chan" | "Receiver" | "Context" => {
                    args.first().cloned().unwrap_or_else(unknown)
                }
                "Map" => {
                    let of = |n: usize| args.get(n).cloned().unwrap_or_else(unknown);
                    vec![Ty::Tuple(vec![of(0), of(1)])]
                }
                "dict" => args.first().cloned().unwrap_or_else(unknown),
                "tuple" => join(args.clone()),
                "Range" => other("int", vec![]),
                "str" | "string" if self.kind != Kind::Rust => vec![of.clone()],
                "file" => other("str", vec![]),
                _ => self.foreign(of),
            },
            Ty::Tuple(all) => join(all.clone()),
            Ty::Of(file, name, args) => {
                let names: &[&str] = match self.kind {
                    Kind::Rust => &["Item"],
                    Kind::Python => &["__iter__", "__next__"],
                    _ => &[],
                };
                for one in names {
                    if let Some(found) = self.part_value(file, name, args, one) {
                        return match *one {
                            "Item" => join(found.iter().map(|t| self.make(t)).collect::<Vec<_>>()),
                            "__iter__" => {
                                let all =
                                    join(found.iter().map(|t| self.called(t)).collect::<Vec<_>>());
                                // One that gives itself says with `__next__` what comes.
                                match all.contains(of) {
                                    true => continue,
                                    false => {
                                        join(all.iter().map(|t| self.item(t)).collect::<Vec<_>>())
                                    }
                                }
                            }
                            _ => join(found.iter().map(|t| self.called(t)).collect::<Vec<_>>()),
                        };
                    }
                }
                self.underlying(file, name, args).map_or_else(unknown, |all| {
                    join(all.iter().map(|t| self.item(t)).collect::<Vec<_>>())
                })
            }
            Ty::Both(all) => {
                let found = all.iter().flatten().map(|t| self.item(t)).find(|f| *f != unknown());
                found.unwrap_or_else(unknown)
            }
            _ => unknown(),
        }
    }

    /// What `type Carts []Cart` in Go is below its name.
    fn underlying(&self, file: &Rc<str>, name: &Rc<str>, args: &[Tys]) -> Option<Tys> {
        self.versions(file).into_iter().find_map(|at| {
            let outline = self.outline(&at);
            let def = outline.types.get(&name[..])?;
            let env = self.env(&def.params, args);
            Some(self.typ(&at, def.alias.as_ref()?, &env))
        })
    }

    /// `carts[0]`, `carts["a"]`
    fn indexed(&self, of: &Ty) -> Tys {
        match of {
            Ty::Else(name, _) if &name[..] == FOREIGN => vec![of.clone()],
            Ty::Else(name, args) => match &name[..] {
                "Map" | "dict" | "map" | "Record" => args.get(1).cloned().unwrap_or_else(unknown),
                "[]" => args.first().cloned().unwrap_or_else(unknown),
                "tuple" => join(args.clone()),
                "str" | "string" => vec![of.clone()],
                _ => self.foreign(of),
            },
            Ty::Of(file, name, args) => {
                let one = match self.kind {
                    Kind::Rust => "Output",
                    Kind::Python => "__getitem__",
                    Kind::Go => {
                        return self.underlying(file, name, args).map_or_else(unknown, |all| {
                            join(all.iter().map(|t| self.indexed(t)).collect::<Vec<_>>())
                        });
                    }
                    Kind::Js => return unknown(),
                };
                let Some(found) = self.part_value(file, name, args, one) else { return unknown() };
                let gives = |t: &Ty| if one == "Output" { self.make(t) } else { self.called(t) };
                join(found.iter().map(gives).collect::<Vec<_>>())
            }
            Ty::Tuple(all) => join(all.clone()),
            // `list[Cart]` as a value in Python.
            Ty::Itself(_) | Ty::Outside(..) if self.kind == Kind::Python => vec![of.clone()],
            _ => unknown(),
        }
    }

    fn nth(&self, of: &Ty, n: usize) -> Tys {
        match of {
            Ty::Tuple(all) => all.get(n).cloned().unwrap_or_else(unknown),
            Ty::Else(name, args) => match &name[..] {
                // `tuple[int, ...]`
                "tuple" if args.len() == 2 && args[1] == unknown() => args[0].clone(),
                "tuple" => args.get(n).cloned().unwrap_or_else(unknown),
                _ if self.kind == Kind::Python && name.as_ref() == "dict" => self.indexed(of),
                _ => self.indexed(of),
            },
            Ty::Of(file, name, args) => {
                match self.part_value(file, name, args, &n.to_string()) {
                    Some(found) => return found,
                    None if self.kind != Kind::Python => return unknown(),
                    None => {}
                }
                // A named tuple in Python, by its place.
                let outline = self.project.outline(file);
                let def = outline.types.get(&name[..]);
                let is_tuple = |t: &Type| matches!(t, Type::Named(p, _) if p.last().is_some_and(|l| matches!(&l[..], "tuple" | "NamedTuple")));
                match def.filter(|d| d.above.iter().any(is_tuple)).and_then(|d| d.parts.get(n)) {
                    Some(part) => self.expr(&self.there(file), &part.value, &self.none),
                    None => self.indexed(of),
                }
            }
            _ => unknown(),
        }
    }

    // ---- methods and fields ----

    /// What a method or a field is.
    fn member(&self, of: &Ty, name: &str) -> Tys {
        match of {
            Ty::Module(place) => match self.project.module_in(place, name) {
                // A package of Python may have something that is called like one of its modules.
                Some(next) if self.home(place, name) == unknown() => vec![Ty::Module(next)],
                _ => self.home(place, name),
            },
            // A module of it, a type, or a value. `std::fs::File`, `os.path`.
            Ty::Outside(_, is_plain) => vec![Ty::Outside(name.into(), *is_plain)],
            Ty::Fun(_) | Ty::Nothing | Ty::Unknown => unknown(),
            Ty::Tuple(_) => match name.parse() {
                Ok(n) => self.nth(of, n),
                Err(_) => unknown(),
            },
            Ty::Else(own, args) => match (&own[..], name) {
                ("[]" | "str", "length") | ("Map", "size") if self.kind == Kind::Js => {
                    other("int", vec![])
                }
                ("Record", _) => args.get(1).cloned().unwrap_or_else(unknown),
                ("Path", "name" | "stem" | "suffix") => other("str", vec![]),
                ("Path", "parent") => vec![of.clone()],
                ("Path", "parents") => other("[]", vec![vec![of.clone()]]),
                // Of React and of Vue.
                ("Ref", "current") | ("VueRef", "value") => {
                    args.first().cloned().unwrap_or_else(unknown)
                }
                _ => self.foreign(of),
            },
            // `self.__class__`, `this.constructor`
            Ty::Of(..)
                if self.kind == Kind::Python && name == "__class__"
                    || self.kind == Kind::Js && name == "constructor" =>
            {
                itself(vec![of.clone()])
            }
            Ty::Of(..) | Ty::Itself(_) | Ty::Both(_) => match self.look(of, name) {
                Looked::Here(_, found) => self.source(&found),
                _ => unknown(),
            },
        }
    }

    /// What something of a type of the project has under this name, if it has it.
    fn part_value(&self, file: &Rc<str>, own: &str, args: &[Tys], name: &str) -> Option<Tys> {
        match self.part(file, own, args, name, 0) {
            Looked::Here(_, found) => Some(self.source(&found)),
            _ => None,
        }
    }

    /// Where a method or a field is that something of this type has. In Rust both may have the
    /// same name.
    pub fn look_for(&self, of: &Ty, name: &str, is_called: bool) -> Looked {
        if is_called
            && self.kind == Kind::Rust
            && let found @ Looked::Here(..) = self.look(of, &format!("{name}()"))
        {
            return found;
        }
        self.look(of, name)
    }

    /// The same. With `()` after the name only a method will do.
    pub fn look(&self, of: &Ty, name: &str) -> Looked {
        let outside = |of: &str| {
            let name = name.trim_end_matches("()").to_string();
            let (file, of) = (String::new(), of.to_string());
            Looked::Absent(vec![Home { file, of, name }])
        };
        match of {
            Ty::Of(file, own, args) => self.part(file, own, args, name, 0),
            Ty::Itself(of) => match &**of {
                Ty::Of(file, own, args) => {
                    // Another name may be for several.
                    let real = self.instance(file, own, args.clone());
                    if real.contains(of) { self.look(of, name) } else { self.look_in(&real, name) }
                }
                of => self.look(of, name),
            },
            Ty::Both(all) => self.look_in_each(all, name),
            // `Saved<Cart>` of a package may have all that a cart has.
            Ty::Else(own, args) if self.kind == Kind::Js && !is_known(self.kind, own) => {
                let ours = |t: &Ty| matches!(t, Ty::Of(..) | Ty::Both(_));
                if args.iter().flatten().any(ours) { Looked::Unclear } else { outside(own) }
            }
            Ty::Else(own, _) => outside(own),
            Ty::Outside(own, _) => outside(own),
            Ty::Nothing | Ty::Tuple(_) | Ty::Fun(_) => Looked::Absent(vec![]),
            Ty::Module(_) | Ty::Unknown => Looked::Unclear,
        }
    }

    /// Where those of several have it that something is at once.
    fn look_in_each(&self, all: &[Tys], name: &str) -> Looked {
        let (mut homes, mut found, mut seen, mut unclear) = (vec![], vec![], vec![], false);
        for one in all.iter().flatten() {
            match self.deeper(Looked::Unclear, || self.look(one, name)) {
                Looked::Here(more, sources) => {
                    homes.extend(
                        more.into_iter().filter(|h| !homes.contains(h)).collect::<Vec<_>>(),
                    );
                    found.extend(sources);
                }
                Looked::Absent(more) => seen.extend(more),
                Looked::Unclear => unclear = true,
            }
        }
        match (found.is_empty(), unclear) {
            (false, _) => Looked::Here(homes, found),
            (true, true) => Looked::Unclear,
            (true, false) => Looked::Absent(seen),
        }
    }

    /// Where the first of several has it.
    fn look_in<'t>(&self, all: impl IntoIterator<Item = &'t Ty>, name: &str) -> Looked {
        let (mut seen, mut unclear) = (Vec::new(), false);
        for one in all {
            match self.deeper(Looked::Unclear, || self.look(one, name)) {
                Looked::Here(homes, found) => return Looked::Here(homes, found),
                Looked::Absent(more) => seen.extend(more),
                Looked::Unclear => unclear = true,
            }
        }
        if unclear { Looked::Unclear } else { Looked::Absent(seen) }
    }

    fn part(&self, file: &Rc<str>, own: &str, args: &[Tys], name: &str, up: usize) -> Looked {
        if up > 12 {
            return Looked::Unclear;
        }
        let wanted = (file.clone(), Rc::from(own), name.to_string());
        if let Some(known) = self.parts.borrow().get(&wanted)
            && let Some((_, found)) = known.iter().find(|k| k.0 == args)
        {
            return found.clone();
        }
        let before = self.first.replace(NONE);
        let found = self.deeper(None, || Some(self.part_here(file, own, args, name, up)));
        // What was found with something that is not done yet may become more.
        if let Some(found) = found.as_ref().filter(|_| self.first.get() == NONE) {
            let mut parts = self.parts.borrow_mut();
            parts.entry(wanted).or_default().push((args.to_vec(), found.clone()));
        }
        self.first.set(before.min(self.first.get()));
        found.unwrap_or(Looked::Unclear)
    }

    fn part_here(&self, file: &Rc<str>, own: &str, args: &[Tys], name: &str, up: usize) -> Looked {
        let bare = name.trim_end_matches("()");
        let is_it = |p: &&Part| {
            p.name == bare && (bare == name || matches!(p.value, Expr::Fun(_) | Expr::Later(_)))
        };
        let home =
            |file: &str, name: &str| Home { file: file.into(), of: own.into(), name: name.into() };
        let this = || home(file, bare);
        let me: Tys = vec![Ty::Of(file.clone(), own.into(), args.to_vec())];
        let value = |at: &At, part: &Part, params: &[String]| {
            let mut env = (*self.env(params, args)).clone();
            env.push(("Self".into(), me.clone()));
            let (at, value) = (at.clone(), part.value.clone());
            Rc::new(Source { at, value, env: Rc::new(env) })
        };
        let (mut seen, mut unclear) = (vec![this()], false);
        // The newest word on it is that of the project, unless only the file itself has it.
        let mut above: Vec<(At, Type, Vec<String>, bool)> = Vec::new();
        let mut there = false;
        for at in self.versions(file) {
            let outline = self.outline(&at);
            let Some(def) = outline.types.get(own) else { continue };
            there = true;
            if let Some(part) = def.parts.iter().find(is_it) {
                return Looked::Here(vec![this()], vec![value(&at, part, &def.params)]);
            }
            unclear |= def.open;
            let params = || def.params.clone();
            above.extend(def.above.iter().map(|a| (at.clone(), a.clone(), params(), true)));
            if let Some(alias) = def.alias.as_ref().filter(|_| self.kind == Kind::Go) {
                above.push((at.clone(), alias.clone(), params(), false));
            }
        }
        if !there && !matches!(self.kind, Kind::Rust | Kind::Go) {
            return Looked::Unclear;
        }
        if matches!(self.kind, Kind::Rust | Kind::Go) {
            let mut files = self.project.impls(file, own);
            files.insert(0, file.clone());
            files.push(self.own.0.clone());
            files.dedup();
            let mut traits: Vec<(At, Type, Vec<String>, bool)> = Vec::new();
            for at in files.iter().flat_map(|f| self.versions(f)) {
                let outline = self.outline(&at);
                for one in outline.impls.iter().filter(|i| is_for(&i.of, own)) {
                    if at.file != *file && !self.is_same(&at, &one.of, file, own) {
                        continue;
                    }
                    if let Some(part) = one.parts.iter().find(is_it) {
                        let homes = vec![home(&at.file, bare)];
                        return Looked::Here(homes, vec![value(&at, part, &params_of(one))]);
                    }
                    let is_deref = |t: &Type| matches!(t, Type::Named(p, _) if p.last().is_some_and(|l| l == "Deref"));
                    if one.by.as_ref().is_some_and(is_deref)
                        && let Some(Expr::Itself(target)) =
                            one.parts.iter().find(|p| p.name == "Target").map(|p| &p.value)
                    {
                        above.push((at.clone(), target.clone(), params_of(one), false));
                    } else if let Some(by) = &one.by {
                        traits.push((at.clone(), by.clone(), params_of(one), true));
                    }
                }
            }
            // What a trait does by itself.
            above.extend(traits);
        }
        for (at, of, params, named) in above {
            let env = self.env(&params, args);
            let all = self.typ(&at, &of, &env);
            // It is also needed that this type has the trait, or extends the class.
            let by = match &of {
                Type::Named(path, _) => path.last().filter(|_| named),
                _ => None,
            };
            let (mut homes, mut sources) = (Vec::new(), Vec::new());
            for one in &all {
                let found = match one {
                    Ty::Of(file, own, args) => self.part(file, own, args, name, up + 1),
                    Ty::Itself(of) => match &**of {
                        Ty::Of(file, own, args) => self.part(file, own, args, name, up + 1),
                        of => self.look(of, name),
                    },
                    one => self.look(one, name),
                };
                match found {
                    Looked::Here(more, found) => {
                        homes.extend(more);
                        sources.extend(found);
                    }
                    Looked::Absent(more) => seen.extend(more),
                    Looked::Unclear => unclear = true,
                }
            }
            if !sources.is_empty() {
                homes.extend(by.map(|by| home(&at.file, by)));
                return Looked::Here(homes, sources);
            }
        }
        // Who gives up early has not seen everything.
        unclear |= self.fuel.get() == 0 || self.deep.get() >= DEEP;
        if unclear { Looked::Unclear } else { Looked::Absent(seen) }
    }

    /// Whether a type as a file writes it is this one.
    fn is_same(&self, at: &At, of: &Type, file: &Rc<str>, own: &str) -> bool {
        match of {
            // Go has the methods of a type in its own package only.
            _ if self.kind == Kind::Go => true,
            Type::Named(path, _) => self.type_at(at, path).iter().any(|t| {
                matches!(t, Ty::Itself(of) if matches!(&**of, Ty::Of(f, o, _) if f == file && &o[..] == own))
            }),
            _ => false,
        }
    }
}

fn token_of(expr: &Expr) -> usize {
    match expr {
        Expr::Name(_, at) => *at,
        _ => usize::MAX,
    }
}

/// Whether an `impl` is for something that is called like this.
pub fn is_for(of: &Type, own: &str) -> bool {
    matches!(of, Type::Named(path, _) if path.last().is_some_and(|l| l == own))
}

/// The names in `impl<T> Cart<T>`, in the order in which the type has them.
fn params_of(one: &crate::deep::outline::Impl) -> Vec<String> {
    let Type::Named(_, args) = &one.of else { return one.params.clone() };
    let name = |t: &Type| match t {
        Type::Param(name, _) => name.clone(),
        _ => String::new(),
    };
    args.iter().map(name).collect()
}

/// `Result<0,fn>` with what its parts stand for.
fn parse_gives(text: &str, one: &dyn Fn(&str) -> Tys) -> Tys {
    if let Some(inner) = text.strip_prefix('(').and_then(|t| t.strip_suffix(')')) {
        return vec![Ty::Tuple(parts(inner).map(|p| parse_gives(p, one)).collect())];
    }
    if let Some((name, inner)) = text.strip_suffix('>').and_then(|t| t.split_once('<')) {
        return other(name, parts(inner).map(|p| parse_gives(p, one)).collect());
    }
    one(text)
}

/// What is between the commas that are in no bracket.
fn parts(text: &str) -> impl Iterator<Item = &str> {
    let mut depth = 0;
    text.split(move |c: char| {
        match c {
            '(' | '<' => depth += 1,
            ')' | '>' => depth -= 1,
            _ => {}
        }
        c == ',' && depth == 0
    })
}

#[cfg(test)]
mod tests;
