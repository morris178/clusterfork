//! What a file says about types: those it defines with what they have, what its functions return,
//! and what its names are. Only what is written there is noted. What it comes to is worked out in
//! `types`.

mod go;
mod js;
mod python;
mod rust;

use crate::deep::code::{Kind, Token, What, kind, tokens};
use crate::deep::macros::Macro;
use crate::deep::types::is_for;
use std::cell::{Cell, RefCell};
use std::collections::{BTreeSet, HashMap};
use std::rc::Rc;

/// A type in the words of the code.
#[derive(Clone, Debug, Default, PartialEq)]
pub enum Type {
    /// `shop::Cart<Item>`, `shop.Cart`. A list is a `[]` of its items, whatever the language.
    Named(Vec<String>, Vec<Type>),
    /// `T` in `fn first<T: Sum>(…)`, with what it has to be.
    Param(String, Option<Box<Type>>),
    /// `A | B`
    Either(Vec<Type>),
    /// `A & B`
    Both(Vec<Type>),
    Tuple(Vec<Type>),
    /// `typeof cart`
    Of(Box<Expr>),
    /// The type itself, as in `type[Cart]`.
    Itself(Box<Type>),
    #[default]
    Unknown,
}

/// A value in the words of the code, as far as it says something about its type.
#[derive(Clone, Debug, Default, PartialEq)]
pub enum Expr {
    /// `cart`, `shop::cart`, and which token it is.
    Name(Vec<String>, usize),
    Is(Type),
    Member(Box<Expr>, String),
    /// With the function it gets, as in `map(|x| x.total)`, if it gets one.
    Call(Box<Expr>, Option<Box<Expr>>),
    /// `new Cart()`, `Cart { … }`
    New(Box<Expr>),
    /// One after the other: `for x of carts`.
    Item(Box<Expr>),
    /// `carts[0]`
    At(Box<Expr>),
    /// `carts[1..]`
    Slice(Box<Expr>),
    /// What is in a `Some` or an `Ok`, or comes of waiting.
    Inner(Box<Expr>),
    /// What is in an `Err`.
    Fail(Box<Expr>),
    /// `Some(x)`, `Ok(x)`: which one and with what.
    Wrap(&'static str, Box<Expr>),
    /// One of several that come at once.
    Part(Box<Expr>, usize),
    /// `parse::<Cart>()`
    With(Box<Expr>, Vec<Type>),
    /// What a function gets that is given to this method: `x` in `carts.map(|x| …)`.
    Handed(Box<Expr>, String, usize),
    /// A function that returns this.
    Fun(Box<Expr>),
    /// A function whose value has to be waited for.
    Later(Box<Expr>),
    /// `require("./cart")`, `import("./cart")`
    Import(String),
    /// A type as a value.
    Itself(Type),
    Tuple(Vec<Expr>),
    List(Box<Expr>),
    /// Keys and values.
    Map(Box<Expr>, Box<Expr>),
    /// `a + b`, by its left side.
    Sum(Box<Expr>),
    Either(Vec<Expr>),
    /// What every other value may be as well: `null`, `None`.
    Nothing,
    #[default]
    Unknown,
}

pub type Lines = (usize, usize);

#[derive(Clone, Debug, Default)]
pub struct Part {
    pub name: String,
    /// The first and the last one.
    pub lines: Lines,
    /// Of a method a `Fun`.
    pub value: Expr,
    /// Set in a method, as in `self.total = 1`, not declared.
    pub set: bool,
}

/// A type that a file defines.
#[derive(Clone, Debug, Default)]
pub struct Def {
    pub lines: Lines,
    pub parts: Vec<Part>,
    /// What it extends or embeds. Everything they have it has, too.
    pub above: Vec<Type>,
    /// `type Cart = …`
    pub alias: Option<Type>,
    pub params: Vec<String>,
    /// It may have more than is written: from a macro, a decorator or a method for any name.
    pub open: bool,
}

/// `impl Cart { … }`, `impl Sum for Cart { … }`, and `func (c *Cart) Total()`.
#[derive(Clone, Debug, Default)]
pub struct Impl {
    pub of: Type,
    pub by: Option<Type>,
    pub lines: Lines,
    pub parts: Vec<Part>,
    pub params: Vec<String>,
}

/// What a name stands for in a part of a file.
#[derive(Clone, Debug)]
pub struct Binding {
    /// The tokens at which it can be used.
    pub scope: Lines,
    /// Where it gets this value, and the block that is in: after that it has no older one.
    pub at: usize,
    pub block: Lines,
    pub value: Expr,
    /// It can never be something else.
    pub fixed: bool,
    /// A new value for a name that is declared elsewhere.
    pub set: bool,
}

/// A name that is made where a macro is called.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Made {
    pub name: String,
    /// The line with the name, or the call if the macro has it.
    pub line: usize,
    /// The macro, if it is known what it writes.
    pub by: Option<String>,
}

#[derive(Debug, Default)]
pub struct Outline {
    pub types: HashMap<String, Def>,
    pub impls: Vec<Impl>,
    /// Functions and values at the top, with their lines.
    pub values: HashMap<String, (Expr, Lines)>,
    names: HashMap<String, Vec<Binding>>,
    /// Names that macros make here.
    pub made: Vec<Made>,
}

impl Outline {
    /// All methods, fields and variants with their lines, whatever they belong to.
    pub fn members(&self) -> impl Iterator<Item = (Lines, &str)> {
        // The variants of an `enum` are parts, and what they have in turn is, too.
        let types = self.types.values().flat_map(|d| &d.parts);
        let all = types.chain(self.impls.iter().flat_map(|i| &i.parts));
        all.map(|p| (p.lines, &p.name[..]))
    }

    /// The lines that give a type something: a method, a field, or a trait or a class by its name.
    pub fn places(&self, of: &str, name: &str) -> Vec<Lines> {
        let is_it = |p: &&Part| p.name == name;
        let mut out: Vec<Lines> = Vec::new();
        if let Some(def) = self.types.get(of) {
            out.extend(def.parts.iter().filter(is_it).map(|p| p.lines));
            let above = def.above.iter().filter(|t| is_for(t, name));
            out.extend(above.map(|_| (def.lines.0, def.lines.0)));
        }
        for one in self.impls.iter().filter(|i| is_for(&i.of, of)) {
            out.extend(one.parts.iter().filter(is_it).map(|p| p.lines));
            let by = one.by.iter().filter(|t| is_for(t, name));
            out.extend(by.map(|_| (one.lines.0, one.lines.0)));
        }
        out
    }

    /// Whether a name is something at this token that only a part of the file knows, such as a
    /// parameter.
    pub fn is_local(&self, name: &str, at: usize) -> bool {
        let sees = |b: &Binding| !b.set && b.scope.0 <= at && at < b.scope.1;
        self.names.get(name).is_some_and(|all| all.iter().any(|b| sees(b) && b.scope.0 > 0))
    }

    /// What a name may be at a place, if something in the file says it: all it may have been set
    /// to since it last got a new value for certain.
    pub fn named(&self, name: &str, at: usize) -> Option<Expr> {
        let all = self.names.get(name)?;
        let sees = |b: &&Binding| !b.set && b.scope.0 <= at && at < b.scope.1;
        // The innermost of those that are declared here.
        let scope = all.iter().filter(sees).map(|b| b.scope).max_by_key(|s| s.0)?;
        let is_it = |b: &&Binding| match b.set {
            true => scope.0 <= b.at && b.at < scope.1,
            false => b.scope == scope,
        };
        let all: Vec<&Binding> = all.iter().filter(is_it).collect();
        if let Some(one) = all.iter().rev().find(|b| b.fixed && b.at <= at) {
            return Some(one.value.clone());
        }
        let mut out: Vec<&Expr> = Vec::new();
        for one in all.iter().rev().filter(|b| b.at <= at) {
            if one.value != Expr::Nothing && !out.contains(&&one.value) {
                out.push(&one.value);
            }
            if one.block.0 <= at && at < one.block.1 && one.value != Expr::Nothing {
                break;
            }
        }
        if out.is_empty() {
            // Only another function sets it, or a round of the loop before.
            for one in all.iter().filter(|b| b.value != Expr::Nothing) {
                if !out.contains(&&one.value) {
                    out.push(&one.value);
                }
            }
        }
        match &out[..] {
            [] => Some(Expr::Unknown),
            [one] => Some((*one).clone()),
            all => Some(Expr::Either(all.iter().take(8).map(|e| (*e).clone()).collect())),
        }
    }
}

/// A method or a field in use, and what it is said to be of.
#[derive(Clone, Debug)]
pub struct Access {
    pub line: usize,
    /// Which token it is.
    pub at: usize,
    pub name: String,
    pub of: Expr,
    /// The name in `Cart { name: 1 }`. If that is no type after all, it is nothing.
    pub is_field: bool,
    /// `cart.total()`, so it is no field, if there is one of this name as well.
    pub is_called: bool,
}

/// A macro by its name, wherever it is defined.
pub type Macros<'m> = &'m dyn Fn(&str) -> Option<Rc<Macro>>;

/// What a file says about types, and the methods and fields that some of its lines use.
pub fn outline(
    path: &str,
    text: &str,
    macros: Macros,
    lines: &BTreeSet<usize>,
) -> (Outline, Vec<Access>) {
    let Some(kind) = kind(path) else { return Default::default() };
    let all = tokens(path, text);
    let mut reader = Reader::new(kind, &all, text, macros);
    reader.is_loose = [".js", ".jsx", ".mjs", ".cjs"].iter().any(|e| path.ends_with(e));
    reader.read();
    let used = if lines.is_empty() { vec![] } else { reader.accesses(lines) };
    (reader.out.into_inner(), used)
}

type Tokens<'t, 'a> = &'t [Token<'a>];

const NONE: usize = usize::MAX;
/// How deep code may be nested in itself before nobody follows it any more.
const DEEP: usize = 64;
/// How often each token may be looked at, on average.
const EACH: usize = 100;

struct Reader<'t, 'a> {
    kind: Kind,
    all: Tokens<'t, 'a>,
    text: &'a str,
    /// For each bracket the other one.
    pair: Vec<usize>,
    macros: Macros<'t>,
    /// Plain JavaScript, where an object gets new parts at any time.
    is_loose: bool,
    out: RefCell<Outline>,
    deep: Cell<usize>,
    /// How much may still be read. Damaged code could be read again and again.
    left: Cell<usize>,
    /// How many macros this is made by.
    made: usize,
    /// Names that stand for any type, in what is read now.
    params: RefCell<Vec<(String, Option<Type>)>>,
    /// What `Self` is.
    own: RefCell<Type>,
    /// How many modules within the file this is in.
    modules: Cell<usize>,
    /// Where the statement ends that is read now, after which its names have their new values.
    after: Cell<usize>,
}

fn pairs(all: Tokens) -> Vec<usize> {
    let mut out = vec![NONE; all.len()];
    let mut open: Vec<usize> = Vec::new();
    for (at, token) in all.iter().enumerate() {
        let close = match (token.what, token.text) {
            (What::Start, _) | (What::Sign, "(" | "[" | "{") => {
                open.push(at);
                continue;
            }
            (What::End, _) => "",
            (What::Sign, ")") => "(",
            (What::Sign, "]") => "[",
            (What::Sign, "}") => "{",
            _ => continue,
        };
        let fits = |o: &usize| match all[*o].what {
            What::Start => close.is_empty(),
            _ => all[*o].text == close,
        };
        // One that is missing closes with the one around it.
        // Not of any number, or a broken file would take forever.
        let near = open.len().saturating_sub(100);
        if let Some(n) = open[near..].iter().rposition(fits).map(|n| n + near) {
            (out[at], out[open[n]]) = (open[n], at);
            open.truncate(n);
        }
    }
    out
}

/// Whether a value is a list or a map in which there is nothing yet, and if it is a map.
fn made_empty(value: &Expr) -> Option<bool> {
    let of = |name: &str| match name {
        "Vec" | "VecDeque" | "HashSet" | "BTreeSet" | "BinaryHeap" | "IndexSet" | "Set"
        | "list" | "set" | "deque" | "[]" => Some(false),
        "HashMap" | "BTreeMap" | "IndexMap" | "Map" | "dict" | "OrderedDict" => Some(true),
        _ => None,
    };
    match value {
        Expr::List(one) if **one == Expr::Nothing => Some(false),
        Expr::Part(all, n) => match &**all {
            Expr::Tuple(all) => made_empty(all.get(*n)?),
            _ => None,
        },
        Expr::Call(made, given) => match &**made {
            Expr::Name(path, _) if given.is_none() => match &path[..] {
                [name, new] if matches!(&new[..], "new" | "default") => of(name),
                [name] => of(name),
                _ => None,
            },
            Expr::Name(path, _) if path.last().is_some_and(|l| l == "with_capacity") => {
                of(&path[path.len().checked_sub(2)?])
            }
            _ => None,
        },
        Expr::New(made) => match &**made {
            Expr::Name(path, _) if path.len() == 1 => of(&path[0]),
            _ => None,
        },
        // `{}` in Python, and `Vec<_>`.
        Expr::Is(Type::Named(path, args)) if args.iter().all(|a| *a == Type::Unknown) => {
            of(path.last()?).filter(|_| path[0] == "dict" || !args.is_empty())
        }
        _ => None,
    }
}

fn named(name: &str) -> Type {
    Type::Named(vec![name.into()], vec![])
}

fn is(name: &str) -> Expr {
    Expr::Is(named(name))
}

impl<'t, 'a> Reader<'t, 'a> {
    fn new(kind: Kind, all: Tokens<'t, 'a>, text: &'a str, macros: Macros<'t>) -> Self {
        Reader {
            kind,
            all,
            text,
            pair: pairs(all),
            macros,
            is_loose: false,
            out: RefCell::default(),
            deep: Cell::new(0),
            left: Cell::new(EACH * (all.len() + 1000)),
            made: 0,
            params: RefCell::default(),
            own: RefCell::default(),
            modules: Cell::new(0),
            after: Cell::new(0),
        }
    }

    fn read(&self) {
        match self.kind {
            Kind::Js => self.js(0, self.all.len()),
            Kind::Rust => self.rust_items(0, self.all.len()),
            Kind::Python => self.python(),
            Kind::Go => self.go(),
        }
        if self.kind != Kind::Go && self.made == 0 {
            self.fill();
        }
    }

    /// What comes into lists and maps that are made empty: `let mut all = Vec::new();` and then
    /// `all.push(cart);`.
    fn fill(&self) {
        let mut found: HashMap<(&str, usize), Vec<(Expr, Expr)>> = HashMap::new();
        for at in 0..self.all.len() {
            let Some(name) = self.name(at).filter(|_| at == 0 || !self.is(at - 1, ".")) else {
                continue;
            };
            let Some((is_map, parts)) = self.filled(at + 1) else { continue };
            let key = {
                let out = self.out.borrow();
                let Some(all) = out.names.get(name) else { continue };
                let sees = |b: &&Binding| !b.set && b.scope.0 <= at && at < b.scope.1;
                let all = all.iter().enumerate().filter(|(_, b)| sees(b));
                let Some((n, one)) = all.max_by_key(|(_, b)| b.scope.0) else { continue };
                if made_empty(&one.value).is_none_or(|map| is_map.is_some_and(|m| m != map)) {
                    continue;
                }
                (name, n)
            };
            let all = found.entry(key).or_default();
            if all.len() < 4 {
                let mut parts = parts.into_iter().map(|(a, b)| self.expr(a, b));
                let first = parts.next().unwrap_or_default();
                let one = parts.next().map_or((first.clone(), first.clone()), |two| (first, two));
                if !all.contains(&one) {
                    all.push(one);
                }
            }
        }
        for ((name, n), all) in found {
            let mut out = self.out.borrow_mut();
            let Some(one) = out.names.get_mut(name).and_then(|b| b.get_mut(n)) else { continue };
            let (keys, values): (Vec<Expr>, Vec<Expr>) = all.into_iter().unzip();
            let either = |mut all: Vec<Expr>| {
                Box::new(if all.len() == 1 { all.remove(0) } else { Expr::Either(all) })
            };
            one.value = match made_empty(&one.value) {
                Some(true) => Expr::Map(either(keys), either(values)),
                // `all.insert(0, cart)`
                _ => Expr::List(either(values)),
            };
        }
    }

    /// What something gets from here on, and whether only a map gets it so: `.push(a)`,
    /// `.insert(a, b)`, `[a] = b`.
    fn filled(&self, at: usize) -> Option<(Option<bool>, Vec<Lines>)> {
        let end = self.all.len();
        if self.kind != Kind::Rust && self.is(at, "[") {
            let close = self.close(at, end);
            if !self.is(close + 1, "=") || self.are(close + 1, "==") || close == at + 1 {
                return None;
            }
            let over = match self.kind {
                Kind::Js => self.js_value_end(close + 2, end),
                _ => (close + 2..end).find(|&n| self.line(n) > self.line(close)).unwrap_or(end),
            };
            return Some((Some(true), vec![(at + 1, close), (close + 2, over)]));
        }
        if !self.is(at, ".") || !self.is(at + 2, "(") {
            return None;
        }
        let parts = self.split(at + 3, self.close(at + 2, end), ",");
        match (self.name(at + 1)?, parts.len()) {
            (
                "push" | "push_back" | "push_front" | "append" | "appendleft" | "add" | "insert",
                1,
            ) => Some((Some(false), parts)),
            ("insert", 2) => Some((None, parts)),
            ("set", 2) if self.kind == Kind::Js => Some((Some(true), parts)),
            _ => None,
        }
    }

    /// Goes one deeper, unless it is too deep already.
    fn deeper<T: Default>(&self, what: impl FnOnce() -> T) -> T {
        if self.deep.get() >= DEEP || self.left.get() == 0 {
            return T::default();
        }
        self.left.set(self.left.get() - 1);
        self.deep.set(self.deep.get() + 1);
        let out = what();
        self.deep.set(self.deep.get() - 1);
        out
    }

    // ---- tokens ----

    fn is(&self, at: usize, sign: &str) -> bool {
        self.all.get(at).is_some_and(|t| t.is(sign))
    }

    /// Two signs that are one: `=>`, `::`.
    fn are(&self, at: usize, signs: &str) -> bool {
        let first = signs.chars().next().map_or(0, char::len_utf8);
        self.is(at, &signs[..first]) && self.is(at + 1, &signs[first..]) && self.all[at + 1].close
    }

    fn name(&self, at: usize) -> Option<&'a str> {
        self.all.get(at).filter(|t| t.what == What::Name).map(|t| t.text)
    }

    fn is_name(&self, at: usize, name: &str) -> bool {
        self.name(at) == Some(name)
    }

    fn what(&self, at: usize) -> Option<What> {
        self.all.get(at).map(|t| t.what)
    }

    fn line(&self, at: usize) -> usize {
        self.all.get(at.min(self.all.len().wrapping_sub(1))).map_or(0, |t| t.line)
    }

    /// The other bracket, if it comes before `end`, and otherwise `end`. Never before `open`, so
    /// that nobody goes round in a circle.
    fn close(&self, open: usize, end: usize) -> usize {
        match self.pair.get(open) {
            Some(&to) if to != NONE && to > open => to.min(end).max(open),
            _ => end.max(open),
        }
    }

    /// What is between two brackets. In a file that is cut off there may be nothing.
    fn inside(&self, open: usize, close: usize) -> &'t [Token<'a>] {
        self.all.get(open + 1..close).unwrap_or_default()
    }

    /// The token after this one, or after what this one opens.
    fn next(&self, at: usize, end: usize) -> usize {
        let opens =
            self.what(at) == Some(What::Start) || ["(", "[", "{"].iter().any(|s| self.is(at, s));
        if opens { (self.close(at, end) + 1).min(end).max(at + 1) } else { at + 1 }
    }

    /// The first place from here that is not in a bracket and is what is looked for.
    fn find(&self, start: usize, end: usize, what: impl Fn(usize) -> bool) -> Option<usize> {
        let mut at = start;
        while at < end {
            if what(at) {
                return Some(at);
            }
            at = self.next(at, end);
        }
        None
    }

    /// The parts between commas, or whatever else is between them.
    fn split(&self, start: usize, end: usize, sign: &str) -> Vec<Lines> {
        let (mut out, mut from, mut at) = (Vec::new(), start, start);
        while at < end {
            if self.is(at, sign) {
                out.push((from, at));
                from = at + 1;
            }
            let angle = sign == "," && self.is(at, "<") && self.kind != Kind::Python;
            at = match angle.then(|| self.angle(at, end)).flatten() {
                Some(close) => close + 1,
                None => self.next(at, end),
            };
        }
        out.push((from, end));
        out.retain(|(a, b)| a < b);
        out
    }

    /// Where a `<` closes, if what is in there can be types.
    fn angle(&self, open: usize, end: usize) -> Option<usize> {
        let mut depth = 0;
        let mut at = open;
        while at < end.min(open + 400) {
            let token = &self.all[at];
            match (token.what, token.text) {
                (What::Sign, "<") => depth += 1,
                (What::Sign, ">") if at > 0 && token.close && self.in_arrow(at) => {}
                (What::Sign, ">") => {
                    depth -= 1;
                    if depth == 0 {
                        return Some(at);
                    }
                }
                (What::Sign, "(" | "[" | "{") => {
                    at = self.next(at, end);
                    continue;
                }
                (What::Sign, "," | "." | ":" | "&" | "|" | "=" | "+" | "?" | "-" | "*" | "!") => {}
                (What::Sign, _) => return None,
                _ => {}
            }
            at += 1;
        }
        None
    }

    fn in_arrow(&self, at: usize) -> bool {
        self.all[at - 1].is("-") || self.all[at - 1].is("=")
    }

    /// Where the `>` at a place was opened.
    fn angle_back(&self, close: usize, start: usize) -> Option<usize> {
        let mut at = close;
        while at > start && close - at < 400 {
            at -= 1;
            if self.is(at, "<") && self.angle(at, close + 1) == Some(close) {
                return Some(at);
            }
            if self.is(at, ";") || self.is(at, "{") && self.pair[at] > close {
                return None;
            }
        }
        None
    }

    // ---- what is noted ----

    fn bind(&self, name: &str, scope: Lines, block: Lines, at: usize, value: Expr, fixed: bool) {
        let one = Binding { scope, at, block, value, fixed, set: false };
        self.out.borrow_mut().names.entry(name.into()).or_default().push(one);
    }

    /// `cart = …`
    fn set(&self, name: &str, block: Lines, at: usize, value: Expr) {
        let one = Binding { scope: block, at, block, value, fixed: false, set: true };
        self.out.borrow_mut().names.entry(name.into()).or_default().push(one);
    }

    fn define(&self, name: &str, mut def: Def) {
        let mut out = self.out.borrow_mut();
        let Some(known) = out.types.get_mut(name) else {
            out.types.insert(name.into(), def);
            return;
        };
        // An interface can be written in several places. Of others each is one of its own: in
        // another function, or for another system. Nobody knows here which one is meant.
        let other = self.kind != Kind::Js && !known.parts.is_empty() && !def.parts.is_empty();
        // What is at the top was there before, or comes after what is in a function.
        if self.deep.get() == 0 || known.parts.is_empty() {
            std::mem::swap(known, &mut def);
        }
        if other || self.kind == Kind::Js {
            known.parts.extend(def.parts);
        }
        known.open |= other;
    }

    /// A type that has no name, called after its place.
    fn nameless(&self, at: usize, def: Def) -> Type {
        let name = format!("{{{at}}}");
        self.out.borrow_mut().types.insert(name.clone(), def);
        named(&name)
    }

    fn value(&self, name: &str, value: Expr, lines: Lines) {
        self.out.borrow_mut().values.insert(name.into(), (value, lines));
    }

    /// Adds a part to a type that is there already.
    fn add_part(&self, of: &str, part: Part) {
        let mut out = self.out.borrow_mut();
        let def = out.types.entry(of.into()).or_default();
        // What is declared says more than what is set.
        let declared = def.parts.iter().any(|p| p.name == part.name && !p.set);
        let known = def.parts.iter_mut().find(|p| p.name == part.name && p.set);
        match known {
            Some(known) if part.set => {
                let value = std::mem::take(&mut known.value);
                known.value = match value {
                    Expr::Nothing => part.value,
                    Expr::Either(all) if all.len() > 7 => Expr::Either(all),
                    Expr::Either(mut all) => {
                        all.extend(Some(part.value).filter(|v| *v != Expr::Nothing));
                        Expr::Either(all)
                    }
                    one if part.value == Expr::Nothing || part.value == one => one,
                    one => Expr::Either(vec![one, part.value]),
                };
            }
            _ if part.set && declared => {}
            _ => def.parts.push(part),
        }
    }

    /// Reads with these names standing for any type.
    fn with_params<T>(&self, params: Vec<(String, Option<Type>)>, what: impl FnOnce() -> T) -> T {
        let before = self.params.borrow().len();
        self.params.borrow_mut().extend(params);
        let out = what();
        self.params.borrow_mut().truncate(before);
        out
    }

    /// A type by its name: one of those that stand for any, `Self`, or what it says.
    fn type_named(&self, mut path: Vec<String>, args: Vec<Type>) -> Type {
        if path.len() == 1 {
            let params = self.params.borrow();
            if let Some((name, must)) = params.iter().rev().find(|p| p.0 == path[0]) {
                return Type::Param(name.clone(), must.clone().map(Box::new));
            }
            if path[0] == "Self" && *self.own.borrow() != Type::Unknown {
                return self.own.borrow().clone();
            }
        }
        if self.kind == Kind::Rust {
            path = self.rust_path(path);
        }
        Type::Named(path, args)
    }

    // ---- expressions ----

    /// What the tokens from `start` to `end` say about their value.
    fn expr(&self, start: usize, end: usize) -> Expr {
        self.deeper(|| self.expr_here(start, end))
    }

    fn expr_here(&self, start: usize, end: usize) -> Expr {
        let Some(first) = self.all.get(start).filter(|_| start < end) else { return Expr::Unknown };
        let special = match self.kind {
            Kind::Js => self.js_expr(start, end),
            Kind::Rust => self.rust_expr(start, end),
            Kind::Python => self.python_expr(start, end),
            Kind::Go => self.go_expr(start, end),
        };
        if let Some(special) = special {
            return special;
        }
        match first.text {
            "&" | "*" | "-" | "+" if first.what == What::Sign => {
                let next = start + 1 + usize::from(self.is_name(start + 1, "mut"));
                return self.expr(next, end);
            }
            "!" if first.what == What::Sign => return is("bool"),
            "await" if first.what == What::Name => {
                return Expr::Inner(Box::new(self.expr(start + 1, end)));
            }
            _ => {}
        }
        let (value, from) = self.chain(end - 1, start);
        if from == start { value } else { Expr::Unknown }
    }

    /// What ends with the token at `end`, such as `a.b(c).d`, and where that begins.
    fn chain(&self, end: usize, start: usize) -> (Expr, usize) {
        self.deeper(|| Some(self.chain_here(end, start))).unwrap_or((Expr::Unknown, NONE))
    }

    /// Where the token before this one ends something that can be called or has parts.
    fn is_value(&self, at: usize) -> bool {
        let Some(token) = self.all.get(at) else { return false };
        match token.what {
            What::Name => !self.is_keyword(token.text),
            What::Sign => matches!(token.text, ")" | "]" | "}") || token.text == "?" && token.close,
            _ => true,
        }
    }

    fn is_keyword(&self, word: &str) -> bool {
        let all: &[&str] = match self.kind {
            Kind::Js => &[
                "return",
                "if",
                "for",
                "while",
                "switch",
                "case",
                "in",
                "of",
                "await",
                "typeof",
                "new",
                "else",
                "do",
                "void",
                "delete",
                "yield",
                "throw",
                "instanceof",
                "extends",
                "default",
                "export",
                "const",
                "let",
                "var",
                "as",
                "catch",
                "satisfies",
            ],
            Kind::Rust => &[
                "return", "if", "for", "while", "match", "in", "let", "else", "move", "mut", "ref",
                "break", "loop", "unsafe", "as", "where", "pub", "fn", "impl", "dyn", "async",
            ],
            Kind::Python => &[
                "return", "if", "for", "while", "in", "and", "or", "not", "is", "else", "elif",
                "await", "yield", "lambda", "assert", "del", "raise", "from", "import", "with",
                "as", "except", "print", "case", "match",
            ],
            Kind::Go => &[
                "return", "if", "for", "switch", "case", "range", "go", "defer", "else", "func",
                "var", "const", "type", "select",
            ],
        };
        // Those that are functions as well, or could be any name.
        let name = matches!(word, "print" | "match" | "type" | "of" | "as" | "case")
            && matches!(self.kind, Kind::Python | Kind::Js)
            && !(self.kind == Kind::Js && matches!(word, "as" | "case"));
        all.contains(&word) && !name
    }

    fn chain_here(&self, end: usize, start: usize) -> (Expr, usize) {
        let Some(token) = self.all.get(end).filter(|_| end >= start) else {
            return (Expr::Unknown, NONE);
        };
        let unknown = (Expr::Unknown, NONE);
        match (token.what, token.text) {
            (What::Text, _) => (is("str"), self.with_prefix(end, start)),
            (What::End, _) => match self.pair[end] {
                NONE => unknown,
                open => (is("str"), self.with_prefix(open, start)),
            },
            (What::Number, text) => self.number(end, start, text),
            (What::Sign, "?" | "!") if end > start && self.kind != Kind::Python => {
                let (value, from) = self.chain(end - 1, start);
                // In Rust it takes what is in there, in TypeScript it says that it is there.
                let inner = token.text == "?" && self.kind == Kind::Rust;
                (if inner { Expr::Inner(Box::new(value)) } else { value }, from)
            }
            (What::Sign, ")") => self.call(end, start),
            (What::Sign, "]") => self.index(end, start),
            (What::Sign, "}") => self.literal(end, start),
            (What::Sign, ">") => {
                let Some(open) = self.angle_back(end, start) else { return unknown };
                let args = self.types(open + 1, end);
                let colons = open >= 2 && self.are(open - 2, "::");
                let before = if colons { open - 2 } else { open };
                if before <= start || !self.is_value(before - 1) {
                    return unknown;
                }
                let (value, from) = self.chain(before - 1, start);
                (Expr::With(Box::new(value), args), from)
            }
            (What::Name, name) => self.named(end, start, name),
            _ => unknown,
        }
    }

    /// A string may follow a name in a template, as in "css`a`".
    fn with_prefix(&self, at: usize, start: usize) -> usize {
        let tagged = self.kind == Kind::Js && at > start && self.is_value(at - 1);
        if tagged && self.all[at].close { NONE } else { at }
    }

    fn number(&self, end: usize, start: usize, text: &str) -> (Expr, usize) {
        let dot = end > start && self.is(end - 1, ".");
        if dot && end >= start + 2 && self.what(end - 2) == Some(What::Number) {
            // 1.5
            let before = self.all[end - 2].text;
            if before.starts_with(|c: char| c.is_ascii_digit())
                && !(end >= start + 3 && self.is(end - 3, "."))
            {
                return (is("float"), end - 2);
            }
        }
        if dot && end >= start + 2 && self.is_value(end - 2) {
            let (value, from) = self.chain(end - 2, start);
            return match text.parse() {
                Ok(n) if n < 1000 => (Expr::Part(Box::new(value), n), from),
                _ => (Expr::Unknown, from),
            };
        }
        (is(if text.is_empty() { "pattern" } else { "int" }), end)
    }

    /// A name, with what it is a part of.
    fn named(&self, end: usize, start: usize, name: &str) -> (Expr, usize) {
        let unknown = (Expr::Unknown, NONE);
        let dot = end > start + 1
            && self.is(end - 1, ".")
            && !(self.is(end - 2, ".") && self.all[end - 1].close);
        // `1.` at the end of a line in Go.
        let dot = dot && !(self.kind == Kind::Go && self.what(end - 2) == Some(What::Number));
        if dot {
            // `a?.b`
            let mut before = end - 2;
            if self.kind == Kind::Js && self.is(before, "?") && before > start {
                before -= 1;
            }
            if !self.is_value(before) && !self.is(before, ">") && !self.is(before, "!") {
                return unknown;
            }
            let (value, from) = self.chain(before, start);
            if name == "await" && self.kind == Kind::Rust {
                return (Expr::Inner(Box::new(value)), from);
            }
            return (Expr::Member(Box::new(value), name.into()), from);
        }
        if end > start && self.is(end - 1, ".") && self.what(end.max(2) - 2) != Some(What::Number) {
            return unknown;
        }
        if self.kind == Kind::Rust {
            return self.rust_name(end, start);
        }
        if self.is_keyword(name) {
            return unknown;
        }
        (self.plain(name, end), end)
    }

    fn plain(&self, name: &str, at: usize) -> Expr {
        match name {
            "true" | "false" | "True" | "False" => is("bool"),
            "null" | "None" | "undefined" | "nil" => Expr::Nothing,
            _ => Expr::Name(vec![name.into()], if self.made > 0 { NONE } else { at }),
        }
    }

    /// Something in brackets, or a call of what is before them.
    fn call(&self, end: usize, start: usize) -> (Expr, usize) {
        let unknown = (Expr::Unknown, NONE);
        let open = self.pair[end];
        if open == NONE || open < start {
            return unknown;
        }
        let mut before = open;
        if self.kind == Kind::Js && open > start {
            let from = self.all.get(open + 1).filter(|t| t.what == What::Text && end == open + 2);
            let is_import = ["require", "import"].iter().any(|w| self.is_name(open - 1, w));
            if let Some(from) = from.filter(|_| is_import && !self.is(open.max(2) - 2, ".")) {
                return (Expr::Import(from.text.into()), open - 1);
            }
        }
        if self.kind == Kind::Js && open >= start + 2 && self.are(open - 2, "?.") {
            before = open - 2;
        }
        if self.kind == Kind::Rust
            && before >= start + 2
            && self.is(before - 1, "!")
            && self.name(before - 2).is_some()
        {
            return (self.rust_macro(before - 2, open, end), before - 2);
        }
        if self.kind == Kind::Go && before >= start + 2 && self.is(before - 1, ".") {
            // `a.(A).b`
            return (Expr::Is(self.typ(open + 1, end)), self.chain(before - 2, start).1);
        }
        // `a\n(b)` in Python and `return (a)` are no calls.
        let same_line =
            before > 0 && (self.kind == Kind::Js || self.line(before - 1) == self.line(open));
        let called = before > start
            && same_line
            && (self.is_value(before - 1)
                && !matches!(self.what(before - 1), Some(What::Text | What::End | What::Number))
                || self.is(before - 1, ">") && self.angle_back(before - 1, start).is_some());
        if !called {
            let parts = self.split(open + 1, end, ",");
            let value = match &parts[..] {
                [] => Expr::Tuple(vec![]),
                [(a, b)] if !self.is(*b, ",") => self.expr(*a, *b),
                all if self.kind == Kind::Js => {
                    all.last().map_or(Expr::Unknown, |(a, b)| self.expr(*a, *b))
                }
                all => Expr::Tuple(all.iter().map(|(a, b)| self.expr(*a, *b)).collect()),
            };
            return (value, open);
        }
        let (value, from) = self.chain(before - 1, start);
        if from == NONE {
            return unknown;
        }
        if self.kind == Kind::Js && from > start && self.is_name(from - 1, "new") {
            return (Expr::New(Box::new(value)), from - 1);
        }
        (Expr::Call(Box::new(value), self.given(open, end)), from)
    }

    /// The function among the arguments of a call, whose result may be what comes of it, or the
    /// only argument.
    fn given(&self, open: usize, end: usize) -> Option<Box<Expr>> {
        let parts = self.split(open + 1, end, ",");
        let is_function = |a: usize, b: usize| match self.kind {
            Kind::Rust => self.is(a, "|") || self.is_name(a, "move"),
            Kind::Js => self.js_arrow(a, b).is_some() || self.is_name(a, "function"),
            Kind::Python => self.is_name(a, "lambda"),
            Kind::Go => false,
        };
        let found = parts.iter().find(|(a, b)| is_function(*a, *b)).or(parts.first())?;
        // Of something long nothing follows, and it would be read once more for each call in it.
        let long = found.1 - found.0 > 400;
        Some(self.expr(found.0, found.1)).filter(|e| *e != Expr::Unknown && !long).map(Box::new)
    }

    fn index(&self, end: usize, start: usize) -> (Expr, usize) {
        let open = self.pair[end];
        if open == NONE || open < start {
            return (Expr::Unknown, NONE);
        }
        let mut before = open;
        if self.kind == Kind::Js && open >= start + 2 && self.are(open - 2, "?.") {
            before = open - 2;
        }
        let of_value = before > start
            && self.is_value(before - 1)
            // A block may end before a list.
            && !(self.is(before - 1, "}") && matches!(self.kind, Kind::Js | Kind::Rust))
            && (self.kind != Kind::Js || self.line(before - 1) == self.line(before))
            && !(self.kind == Kind::Rust && self.is(before - 1, "!"));
        if !of_value {
            return (self.list(open, end), open);
        }
        let (value, from) = self.chain(before - 1, start);
        let sliced = match self.kind {
            Kind::Rust => self.find(open + 1, end, |at| self.are(at, "..")).is_some(),
            Kind::Js => false,
            _ => self.find(open + 1, end, |at| self.is(at, ":")).is_some(),
        };
        if self.kind == Kind::Python
            && let Some(args) = self.python_args(&value, open, end)
        {
            return (Expr::With(Box::new(value), args), from);
        }
        if self.kind == Kind::Js && self.what(open + 1) == Some(What::Text) && end == open + 2 {
            return (Expr::Member(Box::new(value), self.all[open + 1].text.into()), from);
        }
        if self.kind == Kind::Python
            && !sliced
            && self.what(open + 1) == Some(What::Number)
            && end == open + 2
            && let Ok(n @ 0..1000) = self.all[open + 1].text.parse()
        {
            return (Expr::Part(Box::new(value), n), from);
        }
        let value = Box::new(value);
        (if sliced { Expr::Slice(value) } else { Expr::At(value) }, from)
    }

    /// `[a, b]`
    fn list(&self, open: usize, end: usize) -> Expr {
        let parts = self.split(open + 1, end, ",");
        let Some(&(a, b)) = parts.first() else { return Expr::List(Box::new(Expr::Nothing)) };
        if self.kind == Kind::Js && parts.len() > 1 && parts.len() < 9 {
            return Expr::Tuple(parts.iter().map(|(a, b)| self.expr(*a, *b)).collect());
        }
        let b = match self.kind {
            Kind::Python => self.find(a, b, |at| self.is_name(at, "for")).unwrap_or(b),
            Kind::Rust => self.find(a, b, |at| self.is(at, ";")).unwrap_or(b),
            _ => b,
        };
        Expr::List(Box::new(self.expr(a, b)))
    }

    fn literal(&self, end: usize, start: usize) -> (Expr, usize) {
        let open = self.pair[end];
        if open == NONE || open < start {
            return (Expr::Unknown, NONE);
        }
        match self.kind {
            Kind::Rust => self.rust_literal(open, start),
            Kind::Go => self.go_literal(open, start),
            Kind::Js => (self.js_object(open, end), open),
            Kind::Python => {
                let pairs = self.find(open + 1, end, |at| self.is(at, ":")).is_some();
                (is(if pairs || end == open + 1 { "dict" } else { "set" }), open)
            }
        }
    }

    fn types(&self, start: usize, end: usize) -> Vec<Type> {
        self.split(start, end, ",").iter().map(|(a, b)| self.typ(*a, *b)).collect()
    }

    /// A type that is all there is between two places.
    fn typ(&self, start: usize, end: usize) -> Type {
        self.deeper(|| match self.kind {
            _ if start >= end => Type::Unknown,
            Kind::Rust => self.rust_type(start, end).0,
            Kind::Js => self.js_type(start, end),
            Kind::Python => self.python_type(start, end),
            Kind::Go => self.go_type(start, end).0,
        })
    }

    // ---- uses ----

    fn accesses(&self, lines: &BTreeSet<usize>) -> Vec<Access> {
        let mut out = Vec::new();
        for (at, token) in self.all.iter().enumerate() {
            if token.what != What::Name || !lines.contains(&token.line) || at < 2 {
                if token.is("{") && matches!(self.kind, Kind::Rust | Kind::Go) {
                    self.fields(at, lines, &mut out);
                }
                continue;
            }
            let is_range = self.is(at - 2, ".") && self.all[at - 1].close;
            let is_number = self.kind == Kind::Go && self.what(at - 2) == Some(What::Number);
            let after_dot = self.is(at - 1, ".") && !is_range && !is_number;
            let after_colons = self.kind == Kind::Rust && self.are(at - 2, "::");
            let is_called = self.is(at + 1, "(") || self.are(at + 1, "::");
            if after_dot && !(self.kind == Kind::Rust && token.text == "await") {
                let of = match self.named(at, 0, token.text).0 {
                    Expr::Member(of, _) => *of,
                    _ => Expr::Unknown,
                };
                let (line, name) = (token.line, token.text.to_string());
                out.push(Access { line, at, name, of, is_field: false, is_called });
            } else if after_colons && let Some(of) = self.rust_before(at) {
                let (line, name) = (token.line, token.text.to_string());
                out.push(Access { line, at, name, of, is_field: false, is_called });
            }
        }
        match self.kind {
            Kind::Js => self.js_taken(lines, &mut out),
            Kind::Python => self.python_named(lines, &mut out),
            _ => {}
        }
        out.sort_by_key(|a| a.at);
        out
    }

    /// The names in `Cart { name: 1, other }`, also in a pattern.
    fn fields(&self, open: usize, lines: &BTreeSet<usize>, out: &mut Vec<Access>) {
        let end = self.close(open, self.all.len());
        if lines.range(self.line(open)..=self.line(end)).next().is_none() {
            return;
        }
        let (Expr::New(of), _) = self.literal_of(open) else { return };
        for (a, b) in self.split(open + 1, end, ",") {
            let mut at = a;
            while self.is_name(at, "ref") || self.is_name(at, "mut") {
                at += 1;
            }
            let Some(name) = self.name(at).filter(|_| lines.contains(&self.line(at))) else {
                continue;
            };
            let value = self.is(at + 1, ":") && !self.are(at + 1, "::");
            if value || at + 1 == b && self.kind == Kind::Rust {
                let of = Expr::New(of.clone());
                let (line, name) = (self.line(at), name.to_string());
                out.push(Access { line, at, name, of, is_field: true, is_called: false });
            }
        }
    }

    fn literal_of(&self, open: usize) -> (Expr, usize) {
        match self.kind {
            Kind::Rust => self.rust_literal(open, 0),
            _ => self.go_literal(open, 0),
        }
    }
}
