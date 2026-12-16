//! What code elsewhere sees of a definition: what it takes, what it gives back, which fields it has.
//! Not its body, its comments or how it is laid out. Read from the names and signs alone, so some
//! things stay open, and whatever is open is said to be so.

use crate::deep::code::{Kind, Token, What, kind, tokens};
use std::collections::{BTreeSet, HashMap};

pub type Tokens<'t, 'a> = &'t [Token<'a>];

/// What comes back, as far as it matters for taking it apart.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Shape {
    Open,
    Nothing,
    /// So many values, by their place.
    Tuple(usize),
    /// By name. `true` if there may be more than these.
    Fields(BTreeSet<String>, bool),
    /// Any number of values.
    List,
    /// A number, a text, yes or no, or what else is one thing and known to be that.
    One,
    /// A type by its name, which may be anything.
    Named(String),
    Maybe(Box<Shape>),
    /// With an error instead.
    Result(Box<Shape>),
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Gives {
    pub shape: Shape,
    /// As it is written, or empty.
    pub text: String,
    pub later: bool,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Takes {
    One,
    /// `*rest`, `...rest`
    Rest,
    /// `**options`
    Named,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Param {
    pub name: String,
    pub takes: Takes,
    pub optional: bool,
    /// In Python: not by its name, and only by its name.
    pub by_place: bool,
    pub by_name: bool,
    /// Its type, or empty.
    pub text: String,
    /// The names that an object has which is given for it.
    pub fields: Option<Fields>,
}

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Fields {
    /// With whether it may be left out.
    pub all: Vec<(String, bool)>,
    /// There may be more than these.
    pub open: bool,
}

impl Fields {
    pub fn has(&self, name: &str) -> bool {
        self.all.iter().any(|f| f.0 == name)
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Form {
    /// A function, or what is called like one.
    Call {
        params: Vec<Param>,
        /// Why nobody can tell what it takes, such as a decorator.
        open: bool,
        gives: Gives,
        /// What else is in its head, as `<T: Cart>` and `unsafe`.
        more: String,
        /// It has a `self`.
        own: bool,
    },
    Fields(Fields),
    /// A constant, a type by another name, a macro.
    Value,
    /// In Rust: its variants, and whether each is there in every build.
    Enum(Vec<(String, bool)>),
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Def {
    /// "total", or "Cart.total" of a type.
    pub name: String,
    pub line: usize,
    pub what: Form,
    /// Others can see it at all.
    pub shown: bool,
    /// Whoever calls it may name its parameters, as in Python.
    pub by_name: bool,
}

/// All definitions of a file by name. One name may have several, such as one for each system.
pub type Defs = HashMap<String, Vec<Def>>;

pub fn defs(path: &str, text: &str) -> Defs {
    let all = tokens(path, text);
    let mut out = Reader { kind: Kind::Js, all: &all, text, out: vec![] };
    match kind(path) {
        Some(Kind::Rust) => {
            out.kind = Kind::Rust;
            out.rust(0, all.len(), "", false);
        }
        Some(Kind::Go) => {
            out.kind = Kind::Go;
            out.go();
        }
        Some(Kind::Python) => {
            out.kind = Kind::Python;
            out.python();
        }
        Some(Kind::Js) => out.js(),
        None => {}
    }
    let mut by_name = Defs::new();
    for def in out.out {
        by_name.entry(def.name.clone()).or_default().push(def);
    }
    if kind(path) == Some(Kind::Js) {
        with_types(&mut by_name);
    }
    by_name
}

/// The fields of a type that a parameter names, if the type is in the same file.
fn with_types(all: &mut Defs) {
    let types: HashMap<String, Fields> = all
        .iter()
        .filter_map(|(name, defs)| match &defs[..] {
            [Def { what: Form::Fields(fields), .. }] => Some((name.clone(), fields.clone())),
            _ => None,
        })
        .collect();
    for def in all.values_mut().flatten() {
        let Form::Call { params, gives, .. } = &mut def.what else { continue };
        for param in params {
            if let Some(fields) = types.get(&param.text) {
                param.fields = Some(fields.clone());
            }
        }
        if let Shape::Named(name) = &gives.shape
            && let Some(fields) = types.get(name)
        {
            let names = fields.all.iter().map(|f| f.0.clone()).collect();
            gives.shape = Shape::Fields(names, fields.open);
        }
    }
}

// ---- signs and brackets ----

pub fn is(all: Tokens, at: usize, sign: &str) -> bool {
    all.get(at).is_some_and(|t| t.is(sign))
}

pub fn name_at<'a>(all: Tokens<'_, 'a>, at: usize) -> Option<&'a str> {
    all.get(at).filter(|t| t.what == What::Name).map(|t| t.text)
}

/// Two signs that are one: `=>`, `::`.
pub fn pair(all: Tokens, at: usize, two: &str) -> bool {
    is(all, at, &two[..1]) && is(all, at + 1, &two[1..]) && all[at + 1].close
}

/// Where the bracket at `at` is closed, or the end.
pub fn close(all: Tokens, at: usize) -> usize {
    let mut depth = 0;
    for (n, token) in all.iter().enumerate().skip(at) {
        if token.what != What::Sign {
            continue;
        }
        match token.text {
            "(" | "[" | "{" => depth += 1,
            ")" | "]" | "}" => {
                depth -= 1;
                if depth <= 0 {
                    return n;
                }
            }
            _ => {}
        }
    }
    all.len()
}

/// Where the bracket that ends at `at` was opened.
pub fn open(all: Tokens, at: usize) -> Option<usize> {
    let mut depth = 0;
    for n in (0..=at.min(all.len().checked_sub(1)?)).rev() {
        if all[n].what != What::Sign {
            continue;
        }
        match all[n].text {
            ")" | "]" | "}" => depth += 1,
            "(" | "[" | "{" => {
                depth -= 1;
                if depth == 0 {
                    return Some(n);
                }
            }
            _ => {}
        }
    }
    None
}

/// Where `<` at `at` is closed, if it is a bracket.
pub fn angle(all: Tokens, at: usize) -> Option<usize> {
    if !is(all, at, "<") {
        return None;
    }
    let (mut depth, mut n) = (0, at);
    while let Some(token) = all.get(n) {
        if token.what == What::Sign {
            match token.text {
                "<" => depth += 1,
                ">" if n > 0 && token.close && (all[n - 1].is("-") || all[n - 1].is("=")) => {}
                ">" => {
                    depth -= 1;
                    if depth == 0 {
                        return Some(n);
                    }
                }
                "(" | "[" | "{" => n = close(all, n),
                ")" | "]" | "}" | ";" => return None,
                _ => {}
            }
        }
        n += 1;
    }
    None
}

/// The parts between the commas of a list, without what is empty at its end.
pub fn split(all: Tokens, from: usize, to: usize) -> Vec<(usize, usize)> {
    let to = to.min(all.len());
    let (mut out, mut start, mut at) = (Vec::new(), from, from);
    while at < to {
        if is(all, at, ",") || is(all, at, ";") {
            out.push((start, at));
            start = at + 1;
        } else if is(all, at, "(") || is(all, at, "[") || is(all, at, "{") {
            at = close(all, at).min(to);
        } else if let Some(end) = angle(all, at).filter(|e| *e < to) {
            at = end;
        }
        at += 1;
    }
    if start < to {
        out.push((start, to));
    }
    out
}

/// The first place in a part where something is true, outside of its brackets.
fn find(all: Tokens, (from, to): (usize, usize), what: impl Fn(usize) -> bool) -> Option<usize> {
    let mut at = from;
    while at < to.min(all.len()) {
        if what(at) {
            return Some(at);
        }
        if is(all, at, "(") || is(all, at, "[") || is(all, at, "{") {
            at = close(all, at);
        } else if let Some(end) = angle(all, at) {
            at = end;
        }
        at += 1;
    }
    None
}

/// Code as one line, the same however it is laid out.
pub fn said(all: Tokens, from: usize, to: usize) -> String {
    let mut out = String::new();
    let to = to.min(all.len());
    for at in from..to {
        let last = || {
            ["]", ")", "}", ">"].iter().any(|s| is(all, at + 1, s)) && at + 1 < to || at + 1 == to
        };
        // `| A | B`, and the comma after the last one.
        let first = || at == from || [":", "=", "<", "(", ","].iter().any(|s| is(all, at - 1, s));
        if (is(all, at, ",") || is(all, at, ";")) && last() || is(all, at, "|") && first() {
            continue;
        }
        if !out.is_empty() {
            out.push(' ');
        }
        match all[at].what {
            What::Text => {
                out.push('"');
                out.push_str(all[at].text);
                out.push('"');
            }
            // `;` and `,` mean the same in a type.
            _ if all[at].is(";") => out.push(','),
            _ => out.push_str(all[at].text),
        }
    }
    out
}

struct Reader<'t, 'a> {
    kind: Kind,
    all: Tokens<'t, 'a>,
    text: &'a str,
    out: Vec<Def>,
}

fn joined(around: &str, name: &str) -> String {
    if around.is_empty() { name.into() } else { format!("{around}.{name}") }
}

fn nothing() -> Gives {
    Gives { shape: Shape::Nothing, text: String::new(), later: false }
}

impl<'a> Reader<'_, 'a> {
    fn is(&self, at: usize, sign: &str) -> bool {
        is(self.all, at, sign)
    }

    fn name(&self, at: usize) -> Option<&'a str> {
        name_at(self.all, at)
    }

    fn named(&self, at: usize, name: &str) -> bool {
        self.name(at) == Some(name)
    }

    fn said(&self, from: usize, to: usize) -> String {
        said(self.all, from, to)
    }

    fn push(&mut self, name: String, at: usize, what: Form, shown: bool) {
        let line = self.all.get(at).map_or(0, |t| t.line);
        let by_name = self.kind == Kind::Python;
        self.out.push(Def { name, line, what, shown, by_name });
    }

    /// After `<…>`, if there is one.
    fn after_angle(&self, at: usize) -> usize {
        angle(self.all, at).map_or(at, |end| end + 1)
    }

    /// The next of these signs outside of brackets.
    fn next(&self, from: usize, signs: &[&str]) -> usize {
        let end = self.all.len();
        find(self.all, (from, end), |at| signs.iter().any(|s| self.is(at, s))).unwrap_or(end)
    }

    // ---- Rust ----

    fn rust(&mut self, from: usize, to: usize, around: &str, all_shown: bool) {
        let mut at = from;
        let mut shown = all_shown;
        let mut unsafe_ = false;
        while at < to.min(self.all.len()) {
            let Some(word) = self.name(at) else {
                if self.is(at, "(") || self.is(at, "[") || self.is(at, "{") {
                    at = close(self.all, at);
                }
                if self.is(at, ";") || self.is(at, "}") {
                    (shown, unsafe_) = (all_shown, false);
                }
                at += 1;
                continue;
            };
            let name = self.name(at + 1).map(|n| joined(around, n));
            at = match (word, name) {
                ("pub", _) => {
                    shown = true;
                    if self.is(at + 1, "(") { close(self.all, at + 1) + 1 } else { at + 1 }
                }
                ("unsafe", _) => {
                    unsafe_ = true;
                    at + 1
                }
                ("fn", Some(name)) => {
                    let later = (at.saturating_sub(2)..at).any(|n| self.named(n, "async"));
                    let end = self.rust_fn(name, at + 1, shown, unsafe_, later);
                    (shown, unsafe_) = (all_shown, false);
                    end
                }
                ("struct" | "union", Some(name)) => {
                    let end = self.rust_struct(name, at + 1, shown);
                    shown = all_shown;
                    end
                }
                ("enum", Some(name)) => {
                    let start = self.next(at + 2, &["{", ";"]);
                    let end = close(self.all, start);
                    let n = self.out.len();
                    self.push(name.clone(), at + 1, Form::Value, shown);
                    if self.is(start, "{") {
                        self.out[n].what = Form::Enum(self.variants(&name, start + 1, end));
                    }
                    shown = all_shown;
                    end + 1
                }
                ("trait", Some(name)) => {
                    let start = self.next(at + 2, &["{", ";"]);
                    let end = close(self.all, start);
                    self.push(name.clone(), at + 1, Form::Value, shown);
                    if self.is(start, "{") {
                        self.rust(start + 1, end, &name, true);
                    }
                    shown = all_shown;
                    end + 1
                }
                ("impl", _) if around.is_empty() => {
                    let head = self.after_angle(at + 1);
                    let start = self.next(head, &["{", ";"]);
                    let of = find(self.all, (head, start), |n| {
                        self.named(n, "for") && !self.is(n + 1, "<")
                    });
                    let end = close(self.all, start);
                    // The last name of `crate::shop::Cart<T>`.
                    let mut name = None;
                    let mut n = of.map_or(head, |n| n + 1);
                    while n < start && !self.named(n, "where") {
                        name = self.name(n).or(name);
                        n = self.after_angle(n).max(n + 1);
                    }
                    if let Some(name) = name
                        && self.is(start, "{")
                    {
                        self.rust(start + 1, end, name, of.is_some());
                    }
                    end + 1
                }
                // What is in a module of its own is reached by another path.
                ("mod", Some(_)) if self.is(at + 2, "{") => {
                    shown = all_shown;
                    close(self.all, at + 2) + 1
                }
                ("const", Some(_)) if self.named(at + 1, "fn") || self.named(at + 1, "unsafe") => {
                    at + 1
                }
                ("const" | "static" | "type", Some(_)) => {
                    let of = at + 1 + usize::from(self.named(at + 1, "mut"));
                    if let Some(name) = self.name(of) {
                        self.push(joined(around, name), of, Form::Value, shown);
                    }
                    shown = all_shown;
                    self.next(at + 2, &[";"]) + 1
                }
                ("macro_rules", _) if self.is(at + 1, "!") => {
                    if let Some(name) = self.name(at + 2) {
                        self.push(name.into(), at + 2, Form::Value, true);
                    }
                    close(self.all, at + 3) + 1
                }
                ("use", _) => {
                    shown = all_shown;
                    self.next(at + 1, &[";"]) + 1
                }
                _ => at + 1,
            };
        }
    }

    fn rust_fn(
        &mut self,
        name: String,
        at: usize,
        shown: bool,
        unsafe_: bool,
        later: bool,
    ) -> usize {
        let start = self.after_angle(at + 1);
        if !self.is(start, "(") {
            return at + 1;
        }
        let end = close(self.all, start);
        let (mut params, mut own) = (Vec::new(), false);
        for (mut from, to) in split(self.all, start + 1, end) {
            while self.is(from, "#") {
                from = close(self.all, from + 1) + 1;
            }
            let colon = find(self.all, (from, to), |n| {
                self.is(n, ":") && !pair(self.all, n, "::") && !self.all[n].is("::")
            });
            let first = colon.unwrap_or(to);
            let called = (from..first).rev().find_map(|n| self.name(n)).unwrap_or_default();
            if called == "self" {
                own = true;
                continue;
            }
            let text = colon.map_or(String::new(), |n| self.said(n + 1, to));
            params.push(Param::new(called, &text));
        }
        let mut gives = nothing();
        let mut after = end + 1;
        let body = self.next(after, &["{", ";"]);
        if pair(self.all, after, "->") {
            let to = find(self.all, (after + 2, body), |n| self.named(n, "where"));
            let to = to.unwrap_or(body);
            let shape = rust_shape(self.all, after + 2, to);
            gives = Gives { shape, text: self.said(after + 2, to), later: false };
            after = to;
        }
        gives.later = later;
        let more = [self.said(at + 1, start), self.said(after, body)].join(" ");
        let more = format!("{}{}", if unsafe_ { "unsafe " } else { "" }, more.trim());
        self.push(name, at, Form::Call { params, open: false, gives, more, own }, shown);
        close(self.all, body) + 1
    }

    fn rust_struct(&mut self, name: String, at: usize, shown: bool) -> usize {
        let start = self.next(self.after_angle(at + 1), &["{", "(", ";"]);
        let end = close(self.all, start);
        let what = if self.is(start, "{") {
            Form::Fields(self.rust_fields(start + 1, end))
        } else if self.is(start, "(") {
            self.tuple(start, end)
        } else {
            Form::Value
        };
        self.push(name, at, what, shown);
        if self.is(start, ";") { start + 1 } else { end + 1 }
    }

    /// `(u8, pub Cart)`, which is called like a function.
    fn tuple(&self, start: usize, end: usize) -> Form {
        let all = split(self.all, start + 1, end).into_iter();
        let params = all.map(|(a, b)| {
            let from = if self.named(a, "pub") { a + 1 } else { a };
            let from = if self.is(from, "(") && from > a && from + 3 < b {
                close(self.all, from) + 1
            } else {
                from
            };
            Param::new("", &self.said(from, b))
        });
        let params = params.collect();
        Form::Call { params, open: false, gives: nothing(), more: String::new(), own: false }
    }

    fn rust_fields(&self, from: usize, to: usize) -> Fields {
        let mut out = Fields::default();
        for (a, b) in split(self.all, from, to) {
            let colon = find(self.all, (a, b), |n| self.is(n, ":") && !self.is(n + 1, ":"));
            if let Some(name) = colon.and_then(|n| self.name(n.checked_sub(1)?)) {
                out.all.push((name.into(), false));
            }
        }
        out
    }

    fn variants(&mut self, of: &str, from: usize, to: usize) -> Vec<(String, bool)> {
        let mut out = Vec::new();
        for (mut a, b) in split(self.all, from, to) {
            let mut always = true;
            while self.is(a, "#") {
                always &= !self.named(a + 2, "cfg");
                a = close(self.all, a + 1) + 1;
            }
            let Some(name) = self.name(a).filter(|_| a < b) else { continue };
            let end = close(self.all, a + 1);
            let what = if self.is(a + 1, "{") {
                Form::Fields(self.rust_fields(a + 2, end))
            } else if self.is(a + 1, "(") {
                self.tuple(a + 1, end)
            } else {
                Form::Value
            };
            self.push(joined(of, name), a, what, true);
            out.push((name.into(), always));
        }
        out
    }

    // ---- Go ----

    fn go(&mut self) {
        let mut at = 0;
        while at < self.all.len() {
            at = match self.name(at) {
                Some("func") => self.go_func(at + 1),
                Some("type") if self.is(at + 1, "(") => {
                    let end = close(self.all, at + 1);
                    let mut n = at + 2;
                    while n < end {
                        n = self.go_type(n).max(n + 1);
                    }
                    end + 1
                }
                Some("type") => self.go_type(at + 1),
                Some("var" | "const") => {
                    if let Some(name) = self.name(at + 1) {
                        self.push(name.into(), at + 1, Form::Value, true);
                    } else if self.is(at + 1, "(") {
                        for n in self.line_starts(at + 2, close(self.all, at + 1)) {
                            if let Some(name) = self.name(n) {
                                self.push(name.into(), n, Form::Value, true);
                            }
                        }
                    }
                    if self.is(at + 1, "(") { close(self.all, at + 1) + 1 } else { at + 1 }
                }
                _ if ["(", "[", "{"].iter().any(|s| self.is(at, s)) => close(self.all, at) + 1,
                _ => at + 1,
            };
        }
    }

    /// The first token of each line that is in no other bracket.
    fn line_starts(&self, from: usize, to: usize) -> Vec<usize> {
        let (mut out, mut at, mut line) = (Vec::new(), from, usize::MAX);
        while at < to.min(self.all.len()) {
            if self.all[at].line != line {
                out.push(at);
            }
            if ["(", "[", "{"].iter().any(|s| self.is(at, s)) {
                at = close(self.all, at).min(self.all.len() - 1);
            }
            line = self.all[at].line;
            at += 1;
        }
        out
    }

    fn go_func(&mut self, mut at: usize) -> usize {
        let mut around = "";
        if self.is(at, "(") {
            let end = close(self.all, at);
            // `(c *Cart[T])`
            let stop = find(self.all, (at + 1, end), |n| self.is(n, "[")).unwrap_or(end);
            around = (at + 1..stop).rev().find_map(|n| self.name(n)).unwrap_or_default();
            at = end + 1;
        }
        let Some(name) = self.name(at) else { return at + 1 };
        let mut start = at + 1;
        if self.is(start, "[") {
            start = close(self.all, start) + 1;
        }
        if !self.is(start, "(") {
            return at + 1;
        }
        let end = close(self.all, start);
        let params = self.go_params(start, end);
        // As far as the body, which `struct{}` and `interface{}` are not.
        let mut to = end + 1;
        while to < self.all.len() {
            let is_type =
                to > 0 && (self.named(to - 1, "struct") || self.named(to - 1, "interface"));
            if self.is(to, "{") && !is_type || self.all[to].line > self.all[to - 1].line {
                break;
            }
            to = match ["(", "[", "{"].iter().any(|s| self.is(to, s)) {
                true => close(self.all, to) + 1,
                false => to + 1,
            };
        }
        let to = to.min(self.all.len());
        let text = self.said(end + 1, to);
        let shape = if text.is_empty() {
            Shape::Nothing
        } else if self.is(end + 1, "(") && close(self.all, end + 1) + 1 == to {
            match self.go_params(end + 1, to - 1).len() {
                1 => Shape::One,
                n => Shape::Tuple(n),
            }
        } else {
            Shape::One
        };
        // Names of results are for those who read them.
        let text = if self.is(end + 1, "(") && to > 0 {
            let all = self.go_params(end + 1, to - 1);
            all.iter().map(|p| &p.text[..]).collect::<Vec<_>>().join(" , ")
        } else {
            text
        };
        let gives = Gives { shape, text, later: false };
        let more = self.said(at + 1, start);
        let (own, open) = (!around.is_empty(), false);
        self.push(joined(around, name), at, Form::Call { params, open, gives, more, own }, true);
        if self.is(to, "{") { close(self.all, to) + 1 } else { to }
    }

    /// `(a, b int, c ...string)`, and `(int, string)`.
    fn go_params(&self, start: usize, end: usize) -> Vec<Param> {
        let parts = split(self.all, start + 1, end);
        let is_named = |(a, b): &(usize, usize)| {
            // `a int`, but not `shop.Cart`, `[]int` and `func(int) string`.
            b - a > 1
                && self
                    .name(*a)
                    .is_some_and(|n| !matches!(n, "func" | "map" | "chan" | "struct" | "interface"))
                && !(self.is(a + 1, ".") && self.name(a + 2).is_some())
                && !(self.is(a + 1, "[")
                    && close(self.all, a + 1) + 1 == *b
                    && close(self.all, a + 1) > a + 2)
        };
        let named = parts.iter().any(is_named);
        let mut out: Vec<Param> = Vec::new();
        let mut last = String::new();
        for part in parts.iter().rev() {
            let (a, b) = *part;
            let (name, from) =
                if named { (self.name(a).unwrap_or_default(), a + 1) } else { ("", a) };
            let rest = (from..from + 3).all(|n| self.is(n, "."));
            let text = self.said(if rest { from + 3 } else { from }, b);
            if !text.is_empty() {
                last = text;
            }
            let takes = if rest { Takes::Rest } else { Takes::One };
            out.push(Param { takes, optional: rest, ..Param::new(name, &last) });
        }
        out.reverse();
        out
    }

    fn go_type(&mut self, at: usize) -> usize {
        let Some(name) = self.name(at) else { return at + 1 };
        let mut next = at + 1;
        // `Cart[T any]`, but not `Cart []int`.
        if self.is(next, "[") && self.name(next + 1).is_some() && self.name(next + 2).is_some() {
            next = close(self.all, next) + 1;
        }
        next += usize::from(self.is(next, "="));
        let is_struct = self.named(next, "struct") && self.is(next + 1, "{");
        if !is_struct && !(self.named(next, "interface") && self.is(next + 1, "{")) {
            self.push(name.into(), at, Form::Value, true);
            let line = self.all[at].line;
            let mut end = next;
            while end < self.all.len() && self.all[end].line == line {
                end = match ["(", "[", "{"].iter().any(|s| self.is(end, s)) {
                    true => close(self.all, end) + 1,
                    false => end + 1,
                };
            }
            return end;
        }
        let end = close(self.all, next + 1);
        if !is_struct {
            self.push(name.into(), at, Form::Value, true);
            return end + 1;
        }
        let mut fields = Fields::default();
        for n in self.line_starts(next + 2, end) {
            let line = self.all[n].line;
            let mut n = n;
            let first = n;
            while let Some(field) = self.name(n) {
                let more = self.is(n + 1, ",");
                // What is in there without a name has that of its type.
                let next = self.all.get(n + 1).filter(|t| t.line == line && !t.is("}"));
                let inner = n == first && (next.is_none() || self.is(n + 1, "."));
                let field = match inner && self.is(n + 1, ".") {
                    true => self.name(n + 2).unwrap_or(field),
                    false => field,
                };
                fields.all.push((field.into(), true));
                if !more {
                    break;
                }
                n += 2;
            }
            if self.is(first, "*") {
                let last = (first..end).take_while(|&n| self.all[n].line == line);
                let last = last.filter_map(|n| self.name(n)).last();
                fields.all.extend(last.map(|l| (l.to_string(), true)));
            }
        }
        self.push(name.into(), at, Form::Fields(fields), true);
        end + 1
    }

    // ---- Python ----

    /// How far a token is from the start of its line.
    fn column(&self, at: usize) -> usize {
        let start = self.all[at].text.as_ptr() as usize - self.text.as_ptr() as usize;
        let start = start.min(self.text.len());
        start - self.text.as_bytes()[..start].iter().rposition(|b| *b == b'\n').map_or(0, |n| n + 1)
    }

    /// The first tokens of lines that begin a statement, with their column.
    fn statements(&self) -> Vec<(usize, usize)> {
        let (mut out, mut depth) = (Vec::new(), 0);
        for (at, token) in self.all.iter().enumerate() {
            let first = at == 0
                || self.all[at - 1].line < token.line
                    && !self.all[at - 1].is("\\")
                    && !matches!(token.what, What::End);
            if first && depth <= 0 && token.what == What::Name
                || first && depth <= 0 && token.is("@")
            {
                out.push((at, self.column(at)));
            }
            if token.what == What::Sign {
                match token.text {
                    "(" | "[" | "{" => depth += 1,
                    ")" | "]" | "}" => depth -= 1,
                    _ => {}
                }
            }
        }
        out
    }

    fn python(&mut self) {
        let starts = self.statements();
        // What is around: its column, its name and whether it is a class.
        let mut around: Vec<(usize, String, bool)> = Vec::new();
        let mut marks: Vec<String> = Vec::new();
        for (i, &(first, column)) in starts.iter().enumerate() {
            if self.is(first, "@") {
                let end = starts.get(i + 1).map_or(self.all.len(), |s| s.0);
                marks.push(self.said(first + 1, end));
                continue;
            }
            around.retain(|a| a.0 < column);
            let marks = std::mem::take(&mut marks);
            let at = first + usize::from(self.named(first, "async"));
            let word = self.name(at);
            let end = starts[i + 1..].iter().find(|s| s.1 <= column);
            let end = end.map_or(self.all.len(), |s| s.0);
            let (Some("def" | "class"), Some(name)) = (word, self.name(at + 1)) else {
                if around.is_empty()
                    && let Some(name) = word.filter(|_| {
                        self.is(at + 1, "=") && !self.is(at + 2, "=") || self.is(at + 1, ":")
                    })
                    && !matches!(name, "else" | "try" | "finally" | "lambda")
                {
                    self.push(name.into(), at, Form::Value, true);
                }
                continue;
            };
            let is_class = word == Some("class");
            let seen = around.iter().all(|a| a.2);
            let of = around.last().map_or("", |a| &a.1[..]);
            let full = joined(of, name);
            if seen && is_class {
                let what = self.python_class(at + 2, end, &marks, &starts, column);
                self.push(full.clone(), at + 1, what, true);
            } else if seen {
                let later = at > first;
                let what = self.python_def(at + 2, end, &marks, later, !of.is_empty(), &starts);
                self.push(full.clone(), at + 1, what, true);
            }
            around.push((column, full, is_class));
        }
    }

    fn python_def(
        &self,
        start: usize,
        end: usize,
        marks: &[String],
        later: bool,
        method: bool,
        starts: &[(usize, usize)],
    ) -> Form {
        let start = if self.is(start, "[") { close(self.all, start) + 1 } else { start };
        let stop = close(self.all, start);
        let mut params: Vec<Param> = Vec::new();
        let mut by_name = false;
        for (a, b) in split(self.all, start + 1, stop) {
            if self.is(a, "/") {
                params.iter_mut().for_each(|p| p.by_place = true);
                continue;
            }
            let stars = (a..b).take_while(|&n| self.is(n, "*")).count();
            let Some(name) = self.name(a + stars).filter(|_| a + stars < b) else {
                by_name |= stars == 1;
                continue;
            };
            let value = find(self.all, (a, b), |n| self.is(n, "="));
            let colon = find(self.all, (a, value.unwrap_or(b)), |n| self.is(n, ":"));
            let text = colon.map_or(String::new(), |n| self.said(n + 1, value.unwrap_or(b)));
            let takes = [Takes::One, Takes::Rest, Takes::Named][stars.min(2)];
            params.push(Param {
                takes,
                optional: value.is_some() || stars > 0,
                by_name: by_name && stars == 0,
                ..Param::new(name, &text)
            });
            by_name |= stars == 1;
        }
        let plain = [
            "staticmethod",
            "classmethod",
            "abstractmethod",
            "abc . abstractmethod",
            "override",
            "functools . cache",
            "cache",
            "lru_cache",
            "functools . lru_cache",
        ];
        let known = |m: &String| plain.contains(&m.split(" (").next().unwrap_or(m));
        let open = !marks.iter().all(known);
        let fixed = marks.iter().any(|m| m == "staticmethod");
        let own = method && !fixed && !params.is_empty();
        if own {
            params.remove(0);
        }
        let colon = find(self.all, (stop + 1, end), |n| self.is(n, ":")).unwrap_or(end);
        let gives = if pair(self.all, stop + 1, "->") {
            let shape = python_shape(self.all, stop + 3, colon);
            Gives { shape, text: self.said(stop + 3, colon), later }
        } else {
            Gives { shape: self.python_returns(colon + 1, end, starts), text: String::new(), later }
        };
        Form::Call { params, open, gives, more: String::new(), own }
    }

    /// What a function gives whose head doesn't say it: what all its `return`s have in common.
    fn python_returns(&self, from: usize, to: usize, starts: &[(usize, usize)]) -> Shape {
        let mut shapes: Vec<Shape> = Vec::new();
        let mut skip = 0;
        // Only a name for what others do, as in a protocol.
        if self.is(from, ".") || self.named(from, "raise") {
            return Shape::Open;
        }
        let inside = starts.iter().enumerate().filter(|(_, s)| (from..to).contains(&s.0));
        // `def total(a): return a`
        if self.named(from, "return") && !starts.iter().any(|s| s.0 == from) {
            shapes.push(python_value(self.all, from + 1, to));
        }
        for (i, &(at, column)) in inside {
            if at < skip {
                continue;
            }
            let word = self.name(at + usize::from(self.named(at, "async")));
            if matches!(word, Some("def" | "class")) {
                let next = starts[i + 1..].iter().find(|s| s.1 <= column);
                skip = next.map_or(to, |s| s.0);
                continue;
            }
            let end = starts.get(i + 1).map_or(to, |s| s.0).min(to);
            // `if a: return b`
            let Some(at) = (at..end).find(|&n| self.named(n, "return")) else { continue };
            shapes.push(python_value(self.all, at + 1, end));
        }
        if (from..to).any(|n| self.named(n, "yield")) {
            return Shape::Open;
        }
        common(shapes)
    }

    fn python_class(
        &self,
        at: usize,
        end: usize,
        marks: &[String],
        starts: &[(usize, usize)],
        column: usize,
    ) -> Form {
        let bases = match self.is(at, "(") {
            true => self.said(at + 1, close(self.all, at)),
            false => String::new(),
        };
        let mark =
            marks.iter().find(|m| m.starts_with("dataclass") || m.starts_with("dataclasses ."));
        let data = mark.is_some() && bases.is_empty() || bases == "NamedTuple";
        let mut open = !bases.is_empty() && !data
            || marks.len() > usize::from(mark.is_some())
            || mark.is_some_and(|m| m.contains("init") || m.contains("kw_only"));
        let mut params = Vec::new();
        let mut depth = None;
        for &(first, inner) in starts.iter().filter(|s| (at..end).contains(&s.0)) {
            if inner <= column || *depth.get_or_insert(inner) != inner {
                continue;
            }
            let word = first + usize::from(self.named(first, "async"));
            if self.named(word, "def")
                && matches!(self.name(word + 1), Some("__init__" | "__new__"))
            {
                // That says what it takes.
                return Form::Value;
            }
            let Some(name) = self.name(first).filter(|_| data && self.is(first + 1, ":")) else {
                continue;
            };
            let next = starts.iter().find(|s| s.0 > first).map_or(end, |s| s.0).min(end);
            let value = find(self.all, (first + 2, next), |n| self.is(n, "="));
            let text = self.said(first + 2, value.unwrap_or(next));
            if text.contains("ClassVar") {
                continue;
            }
            let given = value.map(|n| self.said(n + 1, next)).unwrap_or_default();
            open |= given.contains("init") || given.contains("kw_only") || text.contains("KW_ONLY");
            let optional = value.is_some()
                && (!given.starts_with("field (") && !given.starts_with("dataclasses . field (")
                    || given.contains("default"));
            params.push(Param { optional, ..Param::new(name, &text) });
        }
        Form::Call { params, open, gives: nothing(), more: String::new(), own: false }
    }

    // ---- JavaScript ----

    fn js(&mut self) {
        let mut at = 0;
        let mut shown = false;
        let mut by_default = false;
        while at < self.all.len() {
            let own = at == 0 || !self.is(at - 1, ".");
            let Some(word) = self.name(at).filter(|_| own) else {
                if ["(", "[", "{"].iter().any(|s| self.is(at, s)) {
                    at = close(self.all, at);
                }
                if self.is(at, ";") || self.is(at, "}") || self.is(at, ")") {
                    (shown, by_default) = (false, false);
                }
                at += 1;
                continue;
            };
            let name = self.name(at + 1);
            at = match word {
                "export" => {
                    shown = true;
                    at + 1
                }
                "default" => {
                    by_default = true;
                    at + 1
                }
                "async" | "declare" | "abstract" => at + 1,
                "function" => {
                    let of = at + 1 + usize::from(self.is(at + 1, "*"));
                    let star = of > at + 1;
                    let later = at > 0 && self.named(at - 1, "async");
                    let name = self.name(of);
                    let start = self.after_angle(of + usize::from(name.is_some()));
                    let name = name.unwrap_or("default");
                    let found = self.js_call(start, later, star);
                    let end = found.as_ref().map_or(start + 1, |f| f.1);
                    if let Some((mut what, _)) = found {
                        self.with_more(&mut what, of + 1, start);
                        self.push(name.into(), of.min(self.all.len() - 1), what, shown);
                    }
                    (shown, by_default) = (false, false);
                    end
                }
                "class" => {
                    let name = name.filter(|n| *n != "extends").unwrap_or("default");
                    let end = self.js_class(name, at + 1, shown);
                    (shown, by_default) = (false, false);
                    end
                }
                "interface" if name.is_some() => {
                    let start = self.next(at + 2, &["{"]);
                    let end = close(self.all, start);
                    let mut fields = self.js_fields(start + 1, end);
                    fields.open |= (at + 2..start).any(|n| self.named(n, "extends"));
                    self.push(name.unwrap_or_default().into(), at + 1, Form::Fields(fields), shown);
                    shown = false;
                    end + 1
                }
                "type" if name.is_some() && !self.named(at + 1, "from") => {
                    let start = self.after_angle(at + 2);
                    if !self.is(start, "=") {
                        at + 1
                    } else {
                        let end = self.js_type(start + 1);
                        let what =
                            if self.is(start + 1, "{") && close(self.all, start + 1) + 1 == end {
                                Form::Fields(self.js_fields(start + 2, end - 1))
                            } else {
                                Form::Value
                            };
                        self.push(name.unwrap_or_default().into(), at + 1, what, shown);
                        shown = false;
                        end.max(at + 1)
                    }
                }
                "enum" if name.is_some() => {
                    let start = self.next(at + 2, &["{"]);
                    let end = close(self.all, start);
                    self.push(name.unwrap_or_default().into(), at + 1, Form::Value, shown);
                    for (a, _) in split(self.all, start + 1, end) {
                        if let Some(one) = self.name(a) {
                            let name = joined(name.unwrap_or_default(), one);
                            self.push(name, a, Form::Value, true);
                        }
                    }
                    shown = false;
                    end + 1
                }
                "const" | "let" | "var" if name.is_some() && !self.named(at + 1, "enum") => {
                    let end = self.js_const(at + 1, shown);
                    end.max(at + 2)
                }
                _ if by_default => {
                    // `export default (a) => …`
                    if let Some((what, end)) = self.js_function(at) {
                        self.push("default".into(), at, what, shown);
                        at = end;
                    }
                    (shown, by_default) = (false, false);
                    at + 1
                }
                _ => at + 1,
            };
            if by_default && self.is(at, "(") {
                let found = self.js_function(at);
                if let Some((what, end)) = found {
                    self.push("default".into(), at, what, shown);
                    at = end;
                }
                by_default = false;
            }
        }
    }

    fn with_more(&self, what: &mut Form, from: usize, to: usize) {
        if let Form::Call { more, .. } = what {
            *more = self.said(from, to);
        }
    }

    /// `total = (a) => …`, and any other constant.
    fn js_const(&mut self, at: usize, shown: bool) -> usize {
        let Some(name) = self.name(at) else { return at };
        let mut next = at + 1;
        let typed = self.is(next, ":");
        if typed {
            next = self.js_type(next + 1);
        }
        let found = if self.is(next, "=") { self.js_function(next + 1) } else { None };
        match found {
            Some((mut what, end)) => {
                if let (Form::Call { open, more, .. }, true) = (&mut what, typed) {
                    // That says what it takes, and may say more than is used here.
                    *open = true;
                    *more = self.said(at + 2, next);
                }
                self.push(name.into(), at, what, shown);
                end
            }
            None => {
                self.push(name.into(), at, Form::Value, shown);
                next
            }
        }
    }

    /// A function that is a value: `async (a) => …`, `a => …`, `function (a) …`.
    fn js_function(&self, mut at: usize) -> Option<(Form, usize)> {
        let later = self.named(at, "async") && self.all.get(at + 1)?.line == self.all[at].line;
        at += usize::from(later);
        if self.named(at, "function") {
            let star = self.is(at + 1, "*");
            let of = at + 1 + usize::from(star);
            let start = self.after_angle(of + usize::from(self.name(of).is_some()));
            return self.js_call(start, later, star);
        }
        if self.name(at).is_some() && pair(self.all, at + 1, "=>") {
            let params = vec![self.js_param(at, at + 1)];
            let (shape, end) = self.js_body(at + 3);
            let gives = Gives { shape, text: String::new(), later };
            let what = Form::Call { params, open: false, gives, more: String::new(), own: false };
            return Some((what, end));
        }
        let start = self.after_angle(at);
        if !self.is(start, "(") {
            return None;
        }
        let end = close(self.all, start);
        let after = if self.is(end + 1, ":") { self.js_type(end + 2) } else { end + 1 };
        if !pair(self.all, after, "=>") {
            return None;
        }
        let (mut what, end) = self.js_call(start, later, false)?;
        self.with_more(&mut what, at, start);
        Some((what, end))
    }

    /// From the bracket with the parameters as far as the end of the body.
    fn js_call(&self, start: usize, later: bool, star: bool) -> Option<(Form, usize)> {
        if !self.is(start, "(") {
            return None;
        }
        let stop = close(self.all, start);
        let all = split(self.all, start + 1, stop).into_iter();
        let mut params: Vec<Param> = all.map(|(a, b)| self.js_param(a, b)).collect();
        params.retain(|p| p.name != "this");
        let mut next = stop + 1;
        let mut given = None;
        if self.is(next, ":") {
            let end = self.js_type(next + 1);
            given = Some((js_shape(self.all, next + 1, end), self.said(next + 1, end)));
            next = end;
        }
        if pair(self.all, next, "=>") {
            next += 2;
        }
        let (shape, end) = self.js_body(next);
        let open = (next..end).any(|n| self.named(n, "arguments"));
        let mut gives = match given {
            Some(((shape, promise), text)) => Gives { shape, text, later: later || promise },
            None => Gives { shape, text: String::new(), later },
        };
        if star {
            gives.shape = Shape::Open;
        }
        Some((Form::Call { params, open, gives, more: String::new(), own: false }, end))
    }

    /// What a body gives, and where it ends. It may be missing, or be a value only.
    fn js_body(&self, at: usize) -> (Shape, usize) {
        if !self.is(at, "{") {
            // What comes after a `;` or a new line is no part of it, but that does no harm.
            let is_body = at > 1 && pair(self.all, at - 2, "=>");
            let shape = if is_body { js_value(self.all, at) } else { Shape::Open };
            return (shape, if is_body && self.is(at, "(") { close(self.all, at) + 1 } else { at });
        }
        let end = close(self.all, at);
        let mut shapes = Vec::new();
        let mut n = at + 1;
        while n < end.min(self.all.len()) {
            // Functions in it return to somebody else.
            let function = self.named(n, "function") || pair(self.all, n, "=>");
            let method = self.is(n, ")") && self.is(n + 1, "{") && {
                let before = open(self.all, n).and_then(|o| self.name(o.checked_sub(1)?));
                !matches!(before, None | Some("if" | "for" | "while" | "switch" | "catch" | "with"))
            };
            if function || method {
                let start = match method || self.is(n + 2, "{") {
                    true => Some(if method { n + 1 } else { n + 2 }),
                    false if function && self.named(n, "function") => {
                        find(self.all, (n + 1, end), |m| self.is(m, "{"))
                    }
                    false => None,
                };
                n = start.map_or(n + 2, |s| close(self.all, s) + 1);
                continue;
            }
            if self.named(n, "return") && !self.is(n - 1, ".") && !self.is(n + 1, ":") {
                let same = self.all.get(n + 1).is_some_and(|t| t.line == self.all[n].line);
                let empty = !same || self.is(n + 1, ";") || self.is(n + 1, "}");
                shapes.push(if empty { Shape::Nothing } else { js_value(self.all, n + 1) });
            }
            n += 1;
        }
        (common(shapes), end + 1)
    }

    fn js_param(&self, mut a: usize, b: usize) -> Param {
        while self.is(a, "@") {
            a += 2;
            if self.is(a, "(") {
                a = close(self.all, a) + 1;
            }
        }
        let words = ["public", "private", "protected", "readonly", "override"];
        while self.name(a).is_some_and(|w| words.contains(&w))
            && (self.name(a + 1).is_some())
            && a + 1 < b
        {
            a += 1;
        }
        let rest = (a..a + 3).all(|n| self.is(n, "."));
        a += if rest { 3 } else { 0 };
        let value = find(self.all, (a, b), |n| self.is(n, "=") && !pair(self.all, n, "=>"));
        let colon = find(self.all, (a, value.unwrap_or(b)), |n| self.is(n, ":"));
        let text = colon.map_or(String::new(), |n| self.said(n + 1, value.unwrap_or(b)));
        let asked = colon.or(value).unwrap_or(b).checked_sub(1).is_some_and(|n| self.is(n, "?"));
        let mut fields = None;
        if let Some(n) = colon.filter(|&n| self.is(n + 1, "{")) {
            let end = close(self.all, n + 1);
            if end + 1 == value.unwrap_or(b) {
                fields = Some(self.js_fields(n + 2, end));
            }
        } else if self.is(a, "{") && colon.is_none() {
            let mut all = Fields::default();
            for (a, b) in split(self.all, a + 1, close(self.all, a)) {
                match self.name(a) {
                    Some(name) => {
                        let has = find(self.all, (a, b), |n| self.is(n, "=")).is_some();
                        all.all.push((name.into(), has));
                    }
                    None => all.open = true,
                }
            }
            fields = Some(all);
        }
        let name = if rest { self.name(a) } else { self.name(a).filter(|_| a < b) };
        Param {
            takes: if rest { Takes::Rest } else { Takes::One },
            optional: rest || asked || value.is_some(),
            fields,
            ..Param::new(name.unwrap_or_default(), &text)
        }
    }

    /// `a: string; b?: number; c(): void`. Each ends with a sign or its line.
    fn js_fields(&self, from: usize, to: usize) -> Fields {
        let mut out = Fields::default();
        let mut at = from;
        while at < to.min(self.all.len()) {
            let token = self.all[at];
            while self.name(at) == Some("readonly") && self.name(at + 1).is_some() {
                at += 1;
            }
            let named = matches!(self.all[at].what, What::Name | What::Text);
            let next = at + 1 + usize::from(self.is(at + 1, "?"));
            if named && (self.is(next, ":") || self.is(next, "(") || self.is(next, "<")) {
                out.all.push((self.all[at].text.into(), next > at + 1));
            } else if !token.is(",") && !token.is(";") {
                // `[key: string]: number`, and whatever else.
                out.open = true;
            }
            at = match self.is(next, ":") && named {
                true => self.js_type(next + 1).max(next + 1),
                false => {
                    let end = find(self.all, (at, to), |n| {
                        self.is(n, ",") || self.is(n, ";") || n > at && self.ends_line(n - 1)
                    });
                    end.unwrap_or(to).max(at + 1)
                }
            };
            if self.is(at, ",") || self.is(at, ";") {
                at += 1;
            }
        }
        out
    }

    fn ends_line(&self, at: usize) -> bool {
        self.all.get(at + 1).is_none_or(|t| t.line > self.all[at].line)
    }

    /// Where a type ends that begins here.
    fn js_type(&self, mut at: usize) -> usize {
        while self.is(at, "|") || self.is(at, "&") {
            at += 1;
        }
        loop {
            while self.name(at).is_some_and(|w| {
                matches!(
                    w,
                    "keyof"
                        | "typeof"
                        | "readonly"
                        | "unique"
                        | "infer"
                        | "asserts"
                        | "new"
                        | "abstract"
                )
            }) && !self.ends_line(at)
            {
                at += 1;
            }
            if self.is(at, "<") {
                at = self.after_angle(at);
            }
            let Some(token) = self.all.get(at) else { return at };
            let called = token.is("(");
            match token.what {
                What::Sign if ["(", "[", "{"].contains(&token.text) => {
                    at = close(self.all, at) + 1;
                }
                What::Sign if token.text == "-" => at += 2,
                What::Sign => return at,
                What::Start => {
                    while self.all.get(at).is_some_and(|t| t.what != What::End) {
                        at += 1;
                    }
                    at += 1;
                }
                _ => at += 1,
            }
            if called && pair(self.all, at, "=>") {
                at += 2;
                continue;
            }
            loop {
                if self.is(at, ".") && self.name(at + 1).is_some() {
                    at += 2;
                } else if self.is(at, "<") && angle(self.all, at).is_some() {
                    at = self.after_angle(at);
                } else if self.is(at, "[") && !self.ends_line(at - 1) {
                    at = close(self.all, at) + 1;
                } else {
                    break;
                }
            }
            if self.is(at, "|") || self.is(at, "&") || self.named(at, "is") {
                at += 1;
            } else if self.named(at, "extends") {
                // `A extends B ? C : D`
                at = self.js_type(at + 1);
                if self.is(at, "?") {
                    at = self.js_type(at + 1);
                }
                if !self.is(at, ":") {
                    return at;
                }
                at += 1;
            } else {
                return at;
            }
        }
    }

    fn js_class(&mut self, name: &str, at: usize, shown: bool) -> usize {
        let start = self.next(at, &["{"]);
        let end = close(self.all, start);
        let extends = (at..start).any(|n| self.named(n, "extends"));
        let mut made = Form::Call {
            params: vec![],
            open: extends,
            gives: nothing(),
            more: String::new(),
            own: false,
        };
        let mut n = start + 1;
        let mut hidden = false;
        while n < end.min(self.all.len()) {
            let Some(word) = self.name(n) else {
                if ["(", "[", "{"].iter().any(|s| self.is(n, s)) {
                    n = close(self.all, n);
                }
                if self.is(n, "}") || self.is(n, ";") {
                    hidden = false;
                }
                n += 1;
                continue;
            };
            hidden |= word == "private";
            let first = self.is(n + 1, "(") || self.is(n + 1, "<");
            let call = first.then(|| self.after_angle(n + 1)).filter(|s| self.is(*s, "("));
            // A method, and not a call in the value of a field.
            let own = n == start + 1
                || [";", "}", "{"].iter().any(|s| self.is(n - 1, s))
                || self.is(n - 1, "*")
                || self.ends_line(n - 1)
                || self.name(n - 1).is_some();
            if let Some(start) = call.filter(|_| own) {
                let later = n > 0 && self.named(n - 1, "async");
                let star = self.is(n - 1, "*");
                let Some((what, next)) = self.js_call(start, later, star) else { break };
                if word == "constructor" {
                    made = what;
                } else if !matches!(self.name(n - 1), Some("get" | "set")) {
                    self.push(joined(name, word), n, what, !hidden);
                } else {
                    self.push(joined(name, word), n, Form::Value, !hidden);
                }
                (n, hidden) = (next.max(n + 1), false);
                continue;
            }
            if self.is(n + 1, "=") && !pair(self.all, n + 1, "=>") {
                if let Some((what, next)) = self.js_function(n + 2) {
                    self.push(joined(name, word), n, what, !hidden);
                    (n, hidden) = (next.max(n + 1), false);
                    continue;
                }
                self.push(joined(name, word), n, Form::Value, !hidden);
                hidden = false;
                n += 2;
                continue;
            }
            n += 1;
        }
        self.push(name.into(), at, made, shown);
        end + 1
    }
}

impl Param {
    pub fn new(name: &str, text: &str) -> Param {
        Param {
            name: name.into(),
            takes: Takes::One,
            optional: false,
            by_place: false,
            by_name: false,
            text: text.into(),
            fields: None,
        }
    }
}

/// What several have in common, if it is clear.
fn common(mut shapes: Vec<Shape>) -> Shape {
    let Some(first) = shapes.pop() else { return Shape::Nothing };
    shapes.into_iter().fold(first, |a, b| match (a, b) {
        (a, b) if a == b => a,
        // Any of them may be there.
        (Shape::Fields(mut a, x), Shape::Fields(b, y)) => {
            a.extend(b);
            Shape::Fields(a, x || y)
        }
        _ => Shape::Open,
    })
}

// ---- types ----

fn rust_shape(all: Tokens, mut from: usize, to: usize) -> Shape {
    while is(all, from, "&") || name_at(all, from) == Some("mut") {
        from += 1;
    }
    if from >= to {
        return Shape::Nothing;
    }
    if is(all, from, "(") {
        let end = close(all, from);
        let parts = split(all, from + 1, end);
        return match parts.len() {
            0 => Shape::Nothing,
            1 if !is(all, end - 1, ",") => rust_shape(all, from + 1, end),
            n => Shape::Tuple(n),
        };
    }
    if is(all, from, "[") {
        return Shape::List;
    }
    let Some(first) = name_at(all, from) else { return Shape::Open };
    if matches!(first, "impl" | "dyn" | "fn" | "Self") {
        return Shape::Open;
    }
    let mut at = from;
    while pair(all, at + 1, "::") && name_at(all, at + 3).is_some() {
        at += 3;
    }
    let name = name_at(all, at).unwrap_or(first);
    let inner = || match angle(all, at + 1) {
        Some(end) => {
            let part = split(all, at + 2, end).first().copied();
            part.map_or(Shape::Open, |(a, b)| rust_shape(all, a, b))
        }
        None => Shape::Open,
    };
    match name {
        "Option" => Shape::Maybe(Box::new(inner())),
        "Result" => Shape::Result(Box::new(inner())),
        "Vec" | "VecDeque" | "HashMap" | "HashSet" | "BTreeMap" | "BTreeSet" => Shape::List,
        "String" | "str" | "bool" | "char" | "u8" | "u16" | "u32" | "u64" | "u128" | "usize"
        | "i8" | "i16" | "i32" | "i64" | "i128" | "isize" | "f32" | "f64" | "Path" | "PathBuf"
        | "Duration" | "Instant" | "SystemTime" | "Ordering" => Shape::One,
        _ => Shape::Named(name.into()),
    }
}

fn python_shape(all: Tokens, from: usize, to: usize) -> Shape {
    let mut at = from;
    // `typing.Tuple[int, str]`
    while is(all, at + 1, ".") && name_at(all, at + 2).is_some() {
        at += 2;
    }
    if find(all, (from, to), |n| is(all, n, "|")).is_some() {
        return Shape::Open;
    }
    match name_at(all, at) {
        Some("tuple" | "Tuple") if is(all, at + 1, "[") => {
            let end = close(all, at + 1);
            let dots = (at + 2..end).any(|n| pair(all, n, ".."));
            let empty = is(all, at + 2, "(");
            match split(all, at + 2, end).len() {
                _ if dots || empty => Shape::List,
                n => Shape::Tuple(n),
            }
        }
        Some("None") => Shape::Nothing,
        Some("int" | "float" | "bool") => Shape::One,
        Some("list" | "List" | "dict" | "Dict" | "set" | "Set" | "str" | "bytes" | "tuple") => {
            Shape::List
        }
        _ => Shape::Open,
    }
}

/// What the value of a `return` is, if that can be seen from what is written there.
fn python_value(all: Tokens, from: usize, to: usize) -> Shape {
    if from >= to {
        return Shape::Nothing;
    }
    let parts = split(all, from, to);
    let star = |a: usize| is(all, a, "*");
    if parts.len() > 1 || is(all, to - 1, ",") {
        let open = parts.iter().any(|p| star(p.0))
            || (from..to).any(|n| name_at(all, n) == Some("lambda"));
        return if open { Shape::Open } else { Shape::Tuple(parts.len()) };
    }
    let whole = |at: usize| close(all, at) + 1 == to;
    if is(all, from, "(") && whole(from) {
        return python_value(all, from + 1, to - 1);
    }
    if is(all, from, "{") && whole(from) {
        let parts = split(all, from + 1, to - 1);
        let mut names = BTreeSet::new();
        for (a, b) in parts {
            let key = all.get(a).filter(|t| t.what == What::Text && is(all, a + 1, ":") && a < b);
            match key {
                Some(key) => names.insert(key.text.to_string()),
                None => return Shape::List,
            };
        }
        return Shape::Fields(names, false);
    }
    let one = to - from == 1;
    match all[from].what {
        _ if is(all, from, "[") && whole(from) => Shape::List,
        What::Number if one => Shape::One,
        What::Text if one => Shape::List,
        What::Name if one && all[from].text == "None" => Shape::Nothing,
        What::Name if one && matches!(all[from].text, "True" | "False") => Shape::One,
        _ => Shape::Open,
    }
}

/// With whether it is a promise of that.
fn js_shape(all: Tokens, from: usize, to: usize) -> (Shape, bool) {
    let open = |at| is(all, at, "|") || is(all, at, "&") || pair(all, at, "=>");
    if find(all, (from, to), open).is_some() || from >= to {
        return (Shape::Open, false);
    }
    let last = to - 1;
    if name_at(all, from) == Some("Promise")
        && let Some(end) = angle(all, from + 1)
    {
        return (js_shape(all, from + 2, end).0, true);
    }
    if is(all, last, "]") && all.get(last - 1).is_some_and(|t| t.is("[")) && last - 1 > from {
        return (Shape::List, false);
    }
    if is(all, from, "[") && close(all, from) == last {
        let parts = split(all, from + 1, last);
        let open = parts.iter().any(|p| is(all, p.0, "."));
        return (if open { Shape::List } else { Shape::Tuple(parts.len()) }, false);
    }
    if is(all, from, "{") && close(all, from) == last {
        let reader = Reader { kind: Kind::Js, all, text: "", out: vec![] };
        let fields = reader.js_fields(from + 1, last);
        let names = fields.all.into_iter().map(|f| f.0).collect();
        return (Shape::Fields(names, fields.open), false);
    }
    let shape = match name_at(all, from) {
        Some("string" | "number" | "boolean" | "bigint" | "symbol") if last == from => Shape::One,
        Some("void" | "undefined" | "null" | "never") if last == from => Shape::Nothing,
        Some("Array" | "ReadonlyArray" | "Set" | "Map") => Shape::List,
        Some(name) if last == from && !matches!(name, "any" | "unknown" | "this") => {
            Shape::Named(name.into())
        }
        _ => Shape::Open,
    };
    (shape, false)
}

/// What is written there, up to the end of the value.
fn js_value(all: Tokens, at: usize) -> Shape {
    let Some(token) = all.get(at) else { return Shape::Open };
    let ends = |n: usize| {
        let next = all.get(n + 1);
        next.is_none_or(|t| {
            [";", "}", ")", ","].iter().any(|s| t.is(s))
                || t.line > all[n].line
                    && ![".", "?", "+", "-", "*", "/", "|", "&", "[", "(", "=", "<", ">"]
                        .iter()
                        .any(|s| t.is(s))
                    && !matches!(t.text, "as" | "satisfies" | "in" | "instanceof")
        })
    };
    match token.what {
        What::Sign if token.text == "(" => {
            let end = close(all, at);
            let whole = end < all.len() && ends(end);
            // Not `(a, b)`.
            if whole && split(all, at + 1, end).len() == 1 {
                js_value(all, at + 1)
            } else {
                Shape::Open
            }
        }
        What::Sign if token.text == "{" => {
            let end = close(all, at);
            if end >= all.len() || !ends(end) {
                return Shape::Open;
            }
            let (mut names, mut open) = (BTreeSet::new(), false);
            for (a, _) in split(all, at + 1, end) {
                let word = all[a].text;
                let words = ["async", "get", "set"];
                let a =
                    if words.contains(&word) && name_at(all, a + 1).is_some() { a + 1 } else { a };
                match all[a].what {
                    What::Name | What::Text => _ = names.insert(all[a].text.to_string()),
                    _ => open = true,
                }
            }
            Shape::Fields(names, open)
        }
        What::Sign if token.text == "[" => {
            let end = close(all, at);
            if end >= all.len() || !ends(end) {
                return Shape::Open;
            }
            let parts = split(all, at + 1, end);
            let open = parts.iter().any(|p| is(all, p.0, "."));
            if open { Shape::List } else { Shape::Tuple(parts.len()) }
        }
        What::Number | What::Text if ends(at) => Shape::One,
        What::Name if ends(at) && matches!(token.text, "true" | "false") => Shape::One,
        What::Name if ends(at) && matches!(token.text, "null" | "undefined") => Shape::Nothing,
        _ => Shape::Open,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// In short: `total(a, b?, *rest) -> Tuple(2)`.
    fn short(path: &str, text: &str) -> Vec<String> {
        let mut all: Vec<Def> = defs(path, text).into_values().flatten().collect();
        all.sort_by_key(|d| (d.line, d.name.len(), d.name.clone()));
        let fields = |f: &Fields| {
            let all = f.all.iter().map(|(n, o)| format!("{n}{}", if *o { "?" } else { "" }));
            all.chain(f.open.then(|| "..".into())).collect::<Vec<_>>().join(" ")
        };
        let one = |d: &Def| {
            let what = match &d.what {
                Form::Value | Form::Enum(_) => String::new(),
                Form::Fields(f) => format!(" {{{}}}", fields(f)),
                Form::Call { params, open, gives, own, .. } => {
                    let one = |p: &Param| {
                        let star = ["", "*", "**"][p.takes as usize];
                        let ends = [("?", p.optional), ("/", p.by_place), ("=", p.by_name)];
                        let ends: String = ends.iter().filter(|e| e.1).map(|e| e.0).collect();
                        let of = p.fields.as_ref().map(|f| format!("{{{}}}", fields(f)));
                        format!("{star}{}{ends}{}", p.name, of.unwrap_or_default())
                    };
                    let mut all: Vec<String> = params.iter().map(one).collect();
                    all.splice(0..0, own.then(|| "self".to_string()));
                    all.extend(open.then(|| "..".into()));
                    let later = if gives.later { " later" } else { "" };
                    let shape = match &gives.shape {
                        Shape::Nothing => String::new(),
                        s => format!(" {s:?}"),
                    };
                    format!("({}){later}{shape}", all.join(", "))
                }
            };
            format!("{}{}{what}", if d.shown { "" } else { "-" }, d.name)
        };
        all.iter().map(one).collect()
    }

    #[test]
    fn what_rust_shows() {
        let text = "pub fn started_by(harness: Option<i32>) -> (Vec<String>, bool) { fn x() {} }\n\
             async fn a<F: Fn(u8) -> u8>(mut f: F, Pair(b, c): Pair<u8, u8>,) -> Result<(u8, u8)> where F: A {}\n\
             pub struct Cart<T> { pub a: std::vec::Vec<T>, b: u8 }\nstruct P(pub u8, (u8, u8));\n\
             enum Kind { #[x] A, B(u8), C { d: u8 } }\n\
             impl<T> fmt::Display for Cart<T> { fn fmt(&self, f: &mut F) {} }\n\
             impl Cart<u8> { pub const E: u8 = 1; pub fn new(a: u8) -> Self {} fn c(self: Rc<Self>) {} }\n\
             trait T { fn g(&self); }\nmod m { fn h() {} }\nstatic mut I: u8 = 1;\npub(crate) unsafe fn j() -> &'static str {}";
        let want = [
            "started_by(harness) Tuple(2)",
            "-a(f, c) later Result(Tuple(2))",
            "Cart {a b}",
            "-P(, )",
            "-Kind",
            "Kind.A",
            "Kind.B()",
            "Kind.C {d}",
            "Cart.fmt(self, f)",
            "Cart.E",
            "-Cart.c(self)",
            "Cart.new(a) Open",
            "-T",
            "T.g(self)",
            "-I",
            "j() One",
        ];
        assert_eq!(short("a.rs", text), want);
    }

    #[test]
    fn what_go_shows() {
        let text = "package a\nfunc Total(a, b int, c ...shop.Cart) (int, error) {\n\tfunc() {}()\n}\n\
             func (c *Cart[T]) Sum(int, map[string]int) struct{} {\n}\nfunc F[T any](f func(int) (a, b)) (n int) {}\nfunc G() {}\n\
             type Cart[T any] struct {\n\tA, B int\n\tc string `x`\n\t*shop.Base\n\tRoll\n}\ntype (\n\tI interface {\n\t\tX()\n\t}\n\tJ []int\n)\n\
             const (\n\tD = iota\n\tE\n)\nfunc h(a []int, b int) []int\n";
        let want = [
            "Total(a, b, *c?) Tuple(2)",
            "Cart.Sum(self, , ) One",
            "F(f) One",
            "G()",
            "Cart {A? B? c? Base? Roll?}",
            "I",
            "J",
            "D",
            "E",
            "h(a, b) One",
        ];
        assert_eq!(short("a.go", text), want);
    }

    #[test]
    fn what_python_shows() {
        let text = "def total(a, /, b: int = 1, *rest, c, d=2, **more) -> tuple[int, str]:\n    return x\n\n\
             async def pair(a, *, b):\n    def inner():\n        return 1\n    if a: return 1, 2\n    return (\n        a, b\n    )\n\
             class Cart(Base):\n    E = 1\n    def sum(self, a):\n        return {\"a\": 1, 'b': 2}\n    @staticmethod\n    def made(a): pass\n\
             @dataclass(frozen=True)\nclass Line:\n    a: int\n    b: int = 1\n    c: list = field(default_factory=list)\n    d: int = field(repr=False)\n\
             class Own:\n    def __init__(self, a): ...\n@wrap\ndef odd(a): yield 1\nX = 1\n";
        let want = [
            "total(a/, b?, *rest?, c=, d?=, **more?) Tuple(2)",
            "pair(a, b=) later Tuple(2)",
            "Cart(..)",
            "Cart.sum(self, a) Fields({\"a\", \"b\"}, false)",
            "Cart.made(a)",
            "Line(a, b?, c?, d)",
            "Own",
            "Own.__init__(self, a) Open",
            "odd(a, ..) Open",
            "X",
        ];
        assert_eq!(short("a.py", text), want);
    }

    #[test]
    fn what_javascript_shows() {
        let text = "export function total(a: string, b?: number, c = 1, ...d: any[]): [number, string] { return x }\n\
             const sum = async <T,>(a: (b: string) => void, { e, f: g = 1 }: { e: T; f?: number }): Promise<{ h: number }> => { return 1 };\n\
             export const one = a => ({ b: 1, ...a });\nexport default async function* () {}\n\
             type Props = { a: string, b?: number }\ninterface More extends Props { c(): void; readonly d: string\n  [k: string]: any }\n\
             export class Cart extends Base {\n  x = 1;\n  constructor(private readonly a: string, b) { super(); }\n  get e() { return 1 }\n  static async sum(a) {\n    items.map((x) => { return 1 });\n    return [1, 2]\n  }\n  run = (a) => a;\n}\n\
             const typed: Run = (a) => 1;\nlet { p, q } = r;\nenum K { A, B = 2 }\nfunction Page({ a }: Props) { return <p>It's</p> }\nconst v = memo(total);\n";
        let want = [
            "total(a, b?, c?, *d?) Tuple(2)",
            "-sum(a, {e f?}) later Fields({\"h\"}, false)",
            "one(a) Fields({\"b\"}, true)",
            "default() later Open",
            "-Props {a b?}",
            "-More {c d ..}",
            "Cart(a, b)",
            "Cart.x",
            "Cart.e",
            "Cart.sum(a) later Tuple(2)",
            "Cart.run(a) Open",
            "-typed(a, ..) One",
            "-K",
            "K.A",
            "K.B",
            "-Page({a b?}) Open",
            "-v",
        ];
        assert_eq!(short("a.tsx", text), want);
    }

    /// Nothing that is typed may end the daemon.
    #[test]
    fn half_of_a_file() {
        for (path, text) in [
            (
                "a.rs",
                "pub fn a<T: B<C>>(mut d: &'a E, (f, g): (u8, u8)) -> Option<(H, I)> where J: K { }\nimpl L for M<N> { const O: P = 1; }\nenum Q { R(S), T { u: V } }\nstruct W(pub (crate) X);#[y",
            ),
            (
                "a.go",
                "func (a *B[C]) D[E any](f, g int, h ...i.J) (k, error) { }\ntype L struct {\n\tM, N int\n\t*O.P\n}\ntype (\n\tQ = R\n)\nconst (\n\tS = 1\n)",
            ),
            (
                "a.py",
                "@a.b(c)\nasync def d(e, /, f: g = 1, *h, i, **j) -> k[l, m]:\n    if n: return o, p\n    return {'q': 1}\n@dataclass\nclass R(S):\n    t: u = field(v=1)\n    def __init__(self): pass\nw: x = 1",
            ),
            (
                "a.ts",
                "export default async function* a<B extends C>(d?: E, { f, ...g }: { h?: I } = {}): Promise<[J, K[]]> { return { l: 1 } }\nexport class M<N> extends O { private p = (q) => r; get s() { } constructor(@T() u: V) { } }\ntype W = X extends Y ? Z : -1;\nconst a: b = c => [d];",
            ),
        ] {
            let cuts: Vec<usize> = (0..=text.len()).filter(|n| text.is_char_boundary(*n)).collect();
            for (n, &start) in cuts.iter().enumerate() {
                for &end in &cuts[n..] {
                    defs(path, &text[start..end]);
                }
            }
        }
    }
}
