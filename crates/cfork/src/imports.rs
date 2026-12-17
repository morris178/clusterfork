//! What the imports of a file say, and which names its lines use. Where an import leads is found
//! in `follow`.

use crate::code::{Kind, Token, What, kind, tokens};
use std::collections::HashSet;

/// A name that comes with an import: `{ of as local }`. All there is in a module is `*`, and
/// without a name for it, its names are there as they are.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Name {
    pub of: String,
    pub local: String,
    pub line: usize,
}

#[derive(Clone, Debug)]
pub struct Import {
    /// As it is written: "./cart", "shop.cart", "crate::shop".
    pub from: String,
    pub names: Vec<Name>,
    /// The first and the last one.
    pub lines: (usize, usize),
    /// How many modules within the file it is in.
    pub depth: usize,
    /// `export … from`: for others only.
    pub passes: bool,
}

/// `mod cart;`
#[derive(Clone, Debug)]
pub struct Mod {
    pub name: String,
    pub line: usize,
    /// `#[path = "…"]`
    pub path: Option<String>,
}

#[derive(Clone, Debug, Default)]
pub struct Scan {
    pub imports: Vec<Import>,
    pub mods: Vec<Mod>,
    /// `export { local as name }`, also for `default`.
    pub given: Vec<(String, String)>,
    /// What it defines for others, as far as that can be told. Not what only its functions have.
    pub defines: HashSet<String>,
    /// What a Go file calls its package.
    pub package: String,
}

/// A name on a line with what follows it: `cart.total.sum`, `shop::cart::total().sum`.
#[derive(Debug)]
pub struct Use<'a> {
    pub line: usize,
    /// Joined by `::`, in other languages one name. Empty for `.total` of something nameless.
    pub path: Vec<&'a str>,
    pub members: Vec<&'a str>,
    pub depth: usize,
    /// `total!`
    pub is_macro: bool,
    /// It gets its meaning here: `let total`, `total = 1`.
    pub is_new: bool,
}

pub fn scan(path: &str, text: &str) -> Scan {
    let all = tokens(path, text);
    let mut out = Scan::default();
    match kind(path) {
        Some(Kind::Js) => js(&all, &mut out),
        Some(Kind::Python) => python(&all, &mut out),
        Some(Kind::Go) => go(&all, &mut out),
        Some(Kind::Rust) => rust(&all, &mut out),
        None => {}
    }
    match kind(path) {
        Some(Kind::Python) => py_defines(&all, text, &mut out.defines),
        Some(kind) => defines(kind, &all, &mut out.defines),
        None => {}
    }
    out
}

/// What is defined at the top of a file, outside of every bracket.
fn defines(kind: Kind, all: Tokens, out: &mut HashSet<String>) {
    const JS: &[&str] =
        &["function", "class", "const", "let", "var", "type", "interface", "enum", "namespace"];
    const RUST: &[&str] = &[
        "fn",
        "struct",
        "enum",
        "trait",
        "type",
        "const",
        "static",
        "union",
        "mod",
        "macro_rules",
    ];
    let words = match kind {
        Kind::Js => JS,
        Kind::Rust => RUST,
        _ => &["func", "type", "const", "var"],
    };
    let mut depth = 0;
    for (at, token) in all.iter().enumerate() {
        if token.what == What::Sign {
            match token.text {
                "{" | "(" | "[" => depth += 1,
                "}" | ")" | "]" => depth -= 1,
                _ => {}
            }
        }
        if depth != 0 || token.what != What::Name || !words.contains(&token.text) {
            continue;
        }
        let mut next = at + 1;
        while all.get(next).is_some_and(|t| t.is("*") || t.is("!") || t.is_name("mut")) {
            next += 1;
        }
        if let Some(name) = name_at(all, next) {
            out.insert(name.into());
        } else if kind == Kind::Js && is(all, next, "{") {
            out.extend(js_list(all, next).0.into_iter().map(|n| n.local));
        } else if kind == Kind::Js && is(all, next, "[") {
            let names = all[next..].iter().take_while(|t| !t.is("]"));
            out.extend(names.filter(|t| t.what == What::Name).map(|t| t.text.to_string()));
        } else if kind == Kind::Go && token.text != "func" && is(all, next, "(") {
            go_group(&all[next + 1..], out);
        }
    }
}

/// The first names on each line of `const ( … )`.
fn go_group(all: Tokens, out: &mut HashSet<String>) {
    let (mut depth, mut line, mut left, mut next) = (0, usize::MAX, false, false);
    for token in all {
        match token.text {
            "(" | "{" | "[" if token.what == What::Sign => depth += 1,
            ")" if token.what == What::Sign && depth == 0 => return,
            ")" | "}" | "]" if token.what == What::Sign => depth -= 1,
            _ => {}
        }
        if depth != 0 {
            continue;
        }
        if token.line != line {
            (line, left, next) = (token.line, true, true);
        }
        if token.what == What::Name && left && next {
            out.insert(token.text.into());
            next = false;
        } else if token.is(",") {
            next = true;
        } else if token.is("=") {
            left = false;
        }
    }
}

/// `def`, `class` and `name = …` that are no part of a function or a class.
fn py_defines(all: Tokens, text: &str, out: &mut HashSet<String>) {
    let mut inside = false;
    let mut tokens = all.iter().enumerate().peekable();
    for (n, line) in text.lines().enumerate() {
        while tokens.next_if(|(_, t)| t.line < n).is_some() {}
        let Some(&(at, first)) = tokens.peek().filter(|(_, t)| t.line == n) else { continue };
        let at = at + usize::from(first.is_name("async"));
        let part = matches!(name_at(all, at), Some("def" | "class"));
        if !line.starts_with([' ', '\t', ')', ']', '}']) {
            inside = part;
        } else if inside {
            continue;
        }
        if part {
            out.extend(name_at(all, at + 1).map(String::from));
            continue;
        }
        // `A, B = 1, 2`, `A: int = 1`
        let mut names = Vec::new();
        let mut at = at;
        while let Some(name) = name_at(all, at).filter(|_| all[at].line == n) {
            names.push(name);
            at += 2;
            if !is(all, at - 1, ",") {
                break;
            }
        }
        // Without a name, as in `[a, b] = c`, there is nothing before it to look at.
        let set = || is(all, at - 1, "=") && !is(all, at, "=") || is(all, at - 1, ":");
        if !names.is_empty() && set() {
            out.extend(names.into_iter().map(String::from));
        }
    }
}

type Tokens<'t, 'a> = &'t [Token<'a>];

fn name(of: &str, local: &str, line: usize) -> Name {
    Name { of: of.into(), local: local.into(), line }
}

fn text_at<'a>(all: Tokens<'_, 'a>, at: usize) -> Option<&'a str> {
    all.get(at).filter(|t| t.what == What::Text).map(|t| t.text)
}

fn name_at<'a>(all: Tokens<'_, 'a>, at: usize) -> Option<&'a str> {
    all.get(at).filter(|t| t.what == What::Name).map(|t| t.text)
}

fn is(all: Tokens, at: usize, sign: &str) -> bool {
    all.get(at).is_some_and(|t| t.is(sign))
}

/// Whether there is a `::` at this place.
fn colons(all: Tokens, at: usize) -> bool {
    is(all, at, ":") && is(all, at + 1, ":") && all[at + 1].close
}

impl Scan {
    fn add(&mut self, all: Tokens, (start, end): (usize, usize), from: &str, names: Vec<Name>) {
        let line = |at: usize| all[at.min(all.len() - 1)].line;
        let lines = (line(start), line(end));
        self.imports.push(Import { from: from.into(), names, lines, depth: 0, passes: false });
    }
}

// ---- JavaScript ----

fn js(all: Tokens, out: &mut Scan) {
    let mut at = 0;
    while at < all.len() {
        let token = all[at];
        let own = at == 0 || !all[at - 1].is(".");
        at = match token.what {
            What::Name if own && token.text == "import" => js_import(all, at, out),
            What::Name if own && token.text == "export" => js_export(all, at, out),
            What::Name if own && token.text == "require" => js_call(all, at, out),
            // `mock("./cart")`, `new URL("./cart.js", …)`
            What::Text if token.text.starts_with("./") || token.text.starts_with("../") => {
                out.add(all, (at, at), token.text, vec![]);
                at + 1
            }
            _ => at + 1,
        };
    }
}

/// The names in `{ a, b as c, type d, e: f }`, and where it ends.
fn js_list(all: Tokens, start: usize) -> (Vec<Name>, usize) {
    let (mut names, mut at) = (Vec::new(), start + 1);
    while at < all.len() && !all[at].is("}") {
        if is(all, at, "{") {
            return (names, at);
        }
        let Some(mut of) = name_at(all, at).or(text_at(all, at)) else {
            at += 1;
            continue;
        };
        let line = all[at].line;
        at += 1;
        if of == "type"
            && let Some(next) = name_at(all, at).filter(|n| *n != "as")
        {
            (of, at) = (next, at + 1);
        }
        let mut local = of;
        let other = name_at(all, at) == Some("as") || is(all, at, ":");
        if let Some(next) = name_at(all, at + 1).or(text_at(all, at + 1)).filter(|_| other) {
            (local, at) = (next, at + 2);
        }
        names.push(name(of, local, line));
        while at < all.len() && !all[at].is(",") && !all[at].is("}") {
            at += 1;
        }
    }
    (names, at)
}

fn js_import(all: Tokens, start: usize, out: &mut Scan) -> usize {
    let mut at = start + 1;
    if is(all, at, "(") {
        return js_call(all, start, out);
    }
    if let Some(from) = text_at(all, at) {
        out.add(all, (start, at), from, vec![]);
        return at + 1;
    }
    let mut names = Vec::new();
    // `import type { a }`, but also `import type from "./type"`.
    if name_at(all, at) == Some("type")
        && name_at(all, at + 1) != Some("from")
        && !is(all, at + 1, ",")
    {
        at += 1;
    }
    while let Some(token) = all.get(at) {
        if token.is("{") {
            let (more, end) = js_list(all, at);
            names.extend(more);
            at = end + 1;
        } else if token.is("*") && name_at(all, at + 1) == Some("as") {
            names.extend(name_at(all, at + 2).map(|n| name("*", n, token.line)));
            at += 3;
        } else if token.is(",") {
            at += 1;
        } else if token.is("=") && name_at(all, at + 1) == Some("require") {
            // `import a = require("./a")` of TypeScript.
            names.iter_mut().for_each(|n| n.of = "*".into());
            at += 3;
        } else if let Some(from) = text_at(all, at) {
            out.add(all, (start, at), from, names);
            return at + 1;
        } else if token.is_name("from") && text_at(all, at + 1).is_some() {
            at += 1;
        } else if token.what == What::Name && names.is_empty() {
            names.push(name("default", token.text, token.line));
            at += 1;
        } else {
            // It is no import, or half of one.
            return start + 1;
        }
    }
    start + 1
}

/// `import("./cart")` and `require("./cart")`, with the names that are taken from it at once.
fn js_call(all: Tokens, start: usize, out: &mut Scan) -> usize {
    let Some(from) = text_at(all, start + 2).filter(|_| is(all, start + 1, "(")) else {
        return start + 1;
    };
    let mut names = Vec::new();
    let mut before = start;
    if before > 0 && all[before - 1].is_name("await") {
        before -= 1;
    }
    if before > 1 && all[before - 1].is("=") {
        let target = before - 2;
        if let Some(local) = name_at(all, target) {
            names.push(name("*", local, all[target].line));
        } else if all[target].is("}")
            && let Some(open) = all[..target].iter().rposition(|t| t.is("{"))
        {
            (names, _) = js_list(all, open);
        }
    }
    // `(await import("./cart")).total`
    let mut after = start + 3;
    while is(all, after, ")") {
        after += 1;
    }
    if let Some(of) = name_at(all, after + 1).filter(|_| is(all, after, "."))
        && !matches!(of, "then" | "default")
    {
        names = vec![name(of, "", all[after + 1].line)];
    }
    out.add(all, (start, start + 2), from, names);
    start + 3
}

fn js_export(all: Tokens, start: usize, out: &mut Scan) -> usize {
    let mut at = start + 1;
    if name_at(all, at) == Some("type") && (is(all, at + 1, "{") || is(all, at + 1, "*")) {
        at += 1;
    }
    let (names, end) = if is(all, at, "*") {
        match name_at(all, at + 2).filter(|_| name_at(all, at + 1) == Some("as")) {
            Some(local) => (vec![name("*", local, all[at].line)], at + 3),
            None => (vec![name("*", "", all[at].line)], at + 1),
        }
    } else if is(all, at, "{") {
        let (names, end) = js_list(all, at);
        (names, end + 1)
    } else if name_at(all, at) == Some("default") {
        let words = ["async", "function", "class", "abstract", "*"];
        let mut of = at + 1;
        while all.get(of).is_some_and(|t| words.contains(&t.text)) {
            of += 1;
        }
        if let Some(local) = name_at(all, of).filter(|n| !matches!(*n, "new" | "await" | "extends"))
            && (of > at + 1 || !is(all, of + 1, "(") && !is(all, of + 1, "."))
        {
            out.given.push(("default".into(), local.into()));
        }
        return at + 1;
    } else {
        return at;
    };
    let from = text_at(all, end + 1).filter(|_| name_at(all, end) == Some("from"));
    if let Some(from) = from {
        out.add(all, (start, end + 1), from, names);
        out.imports.last_mut().expect("just added").passes = true;
        return end + 2;
    }
    out.given.extend(names.into_iter().map(|n| (n.local, n.of)));
    end
}

// ---- Python ----

fn python(all: Tokens, out: &mut Scan) {
    let mut depth = 0;
    let mut at = 0;
    while at < all.len() {
        let token = all[at];
        match token.text {
            "(" | "[" | "{" if token.what == What::Sign => depth += 1,
            ")" | "]" | "}" if token.what == What::Sign => depth -= 1,
            _ => {}
        }
        let first = at == 0
            || all[at - 1].line < token.line && !all[at - 1].is("\\")
            || all[at - 1].is(";")
            || all[at - 1].is(":");
        at = match name_at(all, at) {
            Some("import") if first && depth == 0 => py_import(all, at, out),
            Some("from") if first && depth == 0 => py_from(all, at, out),
            Some("import_module" | "__import__") if is(all, at + 1, "(") => {
                if let Some(from) = text_at(all, at + 2) {
                    out.add(all, (at, at + 2), from, vec![]);
                }
                at + 1
            }
            _ => at + 1,
        };
    }
}

/// `..shop.cart`, and where it ends.
fn py_module(all: Tokens, mut at: usize) -> (String, usize) {
    let mut from = String::new();
    while let Some(token) = all.get(at) {
        let after_name = from.ends_with(|c: char| c != '.');
        let part =
            token.is(".") || token.what == What::Name && !after_name && token.text != "import";
        if !part {
            break;
        }
        from.push_str(token.text);
        at += 1;
    }
    (from, at)
}

/// Goes on after a line that ends with a `\`.
fn py_next(all: Tokens, at: usize) -> usize {
    if is(all, at, "\\") { at + 1 } else { at }
}

fn py_import(all: Tokens, start: usize, out: &mut Scan) -> usize {
    let mut at = start + 1;
    loop {
        let (from, end) = py_module(all, py_next(all, at));
        let Some(first) = from.split('.').next().filter(|f| !f.is_empty()) else { return end };
        let line = all[end - 1].line;
        at = end;
        if name_at(all, at) == Some("as") && name_at(all, at + 1).is_some() {
            out.add(all, (start, at + 1), &from, vec![name("*", all[at + 1].text, line)]);
            at += 2;
        } else {
            out.add(all, (start, at - 1), first, vec![name("*", first, line)]);
            if first != from {
                out.add(all, (start, at - 1), &from, vec![]);
            }
        }
        if !is(all, at, ",") {
            return at;
        }
        at += 1;
    }
}

fn py_from(all: Tokens, start: usize, out: &mut Scan) -> usize {
    let (from, at) = py_module(all, start + 1);
    let at = py_next(all, at);
    if from.is_empty() || name_at(all, at) != Some("import") {
        return start + 1;
    }
    let mut at = py_next(all, at + 1);
    let open = is(all, at, "(");
    at += usize::from(open);
    let (mut names, mut last) = (Vec::new(), at.min(all.len()) - 1);
    while let Some(token) = all.get(at) {
        if !open && token.line > all[last].line && !all[at - 1].is("\\") || token.is(")") {
            break;
        }
        last = at;
        at += 1;
        if token.is("*") {
            names.push(name("*", "", token.line));
        } else if token.what == What::Name {
            let local = name_at(all, at + 1).filter(|_| name_at(all, at) == Some("as"));
            names.push(name(token.text, local.unwrap_or(token.text), token.line));
            if local.is_some() {
                (last, at) = (at + 1, at + 2);
            }
        } else if token.is(";") {
            break;
        }
    }
    out.add(all, (start, last), &from, names);
    at + usize::from(open)
}

// ---- Go ----

fn go(all: Tokens, out: &mut Scan) {
    let mut at = 0;
    while at < all.len() {
        // Imports come before everything else.
        match name_at(all, at) {
            Some("package") if out.package.is_empty() => {
                out.package = name_at(all, at + 1).unwrap_or_default().into();
                at += 2;
            }
            Some("import") => {
                at += 1;
                let open = is(all, at, "(");
                at += usize::from(open);
                loop {
                    let first = at;
                    let dot = is(all, at, ".");
                    let alias = name_at(all, at);
                    at += usize::from(dot || alias.is_some());
                    let Some(from) = text_at(all, at) else { break };
                    let local = match alias {
                        _ if dot => "",
                        Some(a) => a,
                        None => go_name(from),
                    };
                    let names =
                        if local == "_" { vec![] } else { vec![name("*", local, all[at].line)] };
                    out.add(all, (first, at), from, names);
                    at += 1;
                    at += usize::from(is(all, at, ";"));
                    if !open {
                        break;
                    }
                }
                at += usize::from(open);
            }
            Some("func" | "type" | "var" | "const") => break,
            _ => at += 1,
        }
    }
}

/// What a package is mostly called: "cart" for "example.com/cart/v2".
fn go_name(from: &str) -> &str {
    let mut parts = from.rsplit('/');
    let last = parts.next().unwrap_or(from);
    let version = last.strip_prefix('v').is_some_and(|v| v.parse::<u32>().is_ok());
    if version { parts.next().unwrap_or(last) } else { last }
}

// ---- Rust ----

fn rust(all: Tokens, out: &mut Scan) {
    let mut braces = 0;
    // At which depths of braces a module began.
    let mut inner: Vec<i32> = Vec::new();
    let mut at = 0;
    while at < all.len() {
        let token = all[at];
        let first = at == 0
            || matches!(all[at - 1].text, ";" | "{" | "}" | "]" | ")" | "pub")
                && all[at - 1].what != What::Text;
        if token.is("{") {
            braces += 1;
        } else if token.is("}") {
            braces -= 1;
            inner.retain(|b| *b <= braces);
        }
        match (name_at(all, at), name_at(all, at + 1)) {
            (Some("mod"), Some(name)) if first => {
                if is(all, at + 2, ";") {
                    let path = rust_path_of(&all[..at]);
                    out.mods.push(Mod { name: name.into(), line: token.line, path });
                } else if is(all, at + 2, "{") {
                    inner.push(braces + 1);
                }
                at += 2;
            }
            (Some("use"), _) if first => {
                let mut leaves = Vec::new();
                let from = at + 1 + if colons(all, at + 1) { 2 } else { 0 };
                let end = rust_tree(all, from, &mut Vec::new(), &mut leaves);
                for (from, name) in leaves {
                    out.add(all, (at, end), &from, vec![name]);
                    out.imports.last_mut().expect("just added").depth = inner.len();
                }
                at = end.max(at + 1);
            }
            (Some("include" | "include_str" | "include_bytes"), _) if is(all, at + 1, "!") => {
                if let Some(path) = text_at(all, at + 3) {
                    out.add(all, (at, at + 3), &format!("./{path}"), vec![]);
                }
                at += 2;
            }
            _ => at += 1,
        }
    }
}

/// The path in the attribute before a `mod`.
fn rust_path_of(before: Tokens) -> Option<String> {
    let end = before.iter().rposition(|t| t.is("]"))?;
    // Only `pub(crate)` may be between them.
    let near = before.len() - end < 6 && end > 3;
    let is_path = near && before[end - 3].is_name("path") && before[end - 2].is("=");
    if is_path { text_at(before, end - 1).map(String::from) } else { None }
}

/// Everything that `a::{b, c as d, e::*}` brings in, each with where it is from.
fn rust_tree(
    all: Tokens,
    mut at: usize,
    path: &mut Vec<String>,
    out: &mut Vec<(String, Name)>,
) -> usize {
    let depth = path.len();
    let mut leaf = |path: &[String], of: &str, local: &str, line| {
        out.push((path.join("::"), name(of, local, line)));
    };
    while let Some(token) = all.get(at) {
        if token.is("{") {
            at += 1;
            while at < all.len() && !all[at].is("}") {
                let from = at;
                at = rust_tree(all, at, path, out);
                at += usize::from(is(all, at, ",") || at == from);
            }
            at += 1;
            break;
        }
        if token.is("*") {
            leaf(path, "*", "", token.line);
            at += 1;
            break;
        }
        let Some(of) = name_at(all, at) else { break };
        at += 1;
        if colons(all, at) {
            path.push(of.into());
            at += 2;
            continue;
        }
        let mut local = of;
        if let Some(other) = name_at(all, at + 1).filter(|_| name_at(all, at) == Some("as")) {
            (local, at) = (other, at + 2);
        }
        if of == "self"
            && let Some((last, before)) = path.split_last()
        {
            let local = if local == "self" { last } else { local };
            leaf(before, last, local, token.line);
        } else {
            leaf(path, of, local, token.line);
        }
        break;
    }
    path.truncate(depth);
    at
}

// ---- names on lines ----

/// Whether a name gets its meaning here: `total, err := …`, `total, tax int`, `cart *Cart`.
fn go_is_new(all: Tokens, at: usize) -> bool {
    let mut end = at + 1;
    while is(all, end, ",") && name_at(all, end + 1).is_some() {
        end += 2;
    }
    let line = all[at].line;
    // What has a capital may be a field that is called like its type.
    let is_small = all[at].text.starts_with(char::is_lowercase);
    let typed = ["*", "[", "."].iter().any(|s| is(all, end, s))
        && !all[end].close
        && all.get(end + 1).is_some_and(|t| t.close);
    is(all, end, ":") && is(all, end + 1, "=")
        || name_at(all, end).is_some() && all[end].line == line
        || is_small && typed && all[end].line == line
}

pub fn uses<'a>(kind: Kind, all: &[Token<'a>]) -> Vec<Use<'a>> {
    const NEW: &[&str] = &[
        "let",
        "const",
        "var",
        "val",
        "mut",
        "ref",
        "for",
        "as",
        "def",
        "fn",
        "func",
        "function",
        "class",
        "struct",
        "enum",
        "type",
        "interface",
        "trait",
        "mod",
        "macro_rules",
        "static",
        "package",
    ];
    let mut out = Vec::new();
    let (mut braces, mut inner) = (0, Vec::new());
    let mut at = 0;
    while at < all.len() {
        let token = all[at];
        if token.is("{") {
            braces += 1;
            if kind == Kind::Rust && at > 1 && all[at - 2].is_name("mod") {
                inner.push(braces);
            }
        } else if token.is("}") {
            inner.retain(|b| *b < braces);
            braces -= 1;
        }
        if token.what != What::Name {
            at += 1;
            continue;
        }
        let before = |n: usize| at.checked_sub(n).map(|i| all[i]);
        let after_colons = kind == Kind::Rust && at > 1 && colons(all, at - 2);
        // `..total` is a range, `...total` all of it.
        let member = before(1).is_some_and(|t| t.is("."))
            && !before(2).is_some_and(|t| t.is(".") && before(1).is_some_and(|t| t.close));
        let mut one = Use {
            line: token.line,
            path: vec![],
            members: vec![],
            depth: inner.len(),
            is_macro: false,
            is_new: false,
        };
        let is_new = before(1).is_some_and(|t| t.what == What::Name && NEW.contains(&t.text));
        if member || after_colons {
            one.members.push(token.text)
        } else {
            one.path.push(token.text)
        }
        at += 1;
        while kind == Kind::Rust
            && one.members.is_empty()
            && colons(all, at)
            && let Some(next) = name_at(all, at + 2)
        {
            one.path.push(next);
            at += 3;
        }
        one.is_macro = kind == Kind::Rust && is(all, at, "!") && all[at].close;
        let single = one.path.len() == 1;
        loop {
            let sign = at + usize::from(is(all, at, "?"));
            let Some(next) = name_at(all, sign + 1).filter(|_| is(all, sign, ".")) else { break };
            one.members.push(next);
            at = sign + 2;
        }
        let set = is(all, at, "=") && !is(all, at + 1, "=") && !is(all, at + 1, ">");
        let go = kind == Kind::Go && go_is_new(all, at - 1);
        one.is_new = single && one.members.is_empty() && (is_new || set || go);
        out.push(one);
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The daemon reads whatever somebody has just written, and must not end over it.
    #[test]
    fn half_a_file_is_no_trouble() {
        for (path, text) in [
            ("a.py", "= 1\n[a, b] = c\n)\nfrom .a import (b as c,\n d)\nasync def e(): pass\n"),
            ("a.rs", "]\nmod b;\n#[path = \"é.rs\"] mod c;\nuse a::{b, c as d, e::*};\nf!(\"g\")"),
            (
                "a.ts",
                "import a, { type b as c } from './d'\nexport * from `e${f}`\nconst {g: [h]} = i",
            ),
            ("a.go", "import (\n\tb \"c/d\"\n)\nconst (\n\te, f = 1, 2\n)\nfunc (g *H) I() {}\n"),
        ] {
            let cuts: Vec<usize> = (0..=text.len()).filter(|n| text.is_char_boundary(*n)).collect();
            for (n, &start) in cuts.iter().enumerate() {
                for &end in &cuts[n..] {
                    scan(path, &text[start..end]);
                    let all = crate::code::tokens(path, &text[start..end]);
                    uses(crate::code::kind(path).unwrap(), &all);
                }
            }
        }
    }

    fn said(path: &str, text: &str) -> Vec<String> {
        let names = |i: &Import| {
            let names = i.names.iter().map(|n| match n.of == n.local {
                true => n.of.clone(),
                false => format!("{}={}", n.local, n.of),
            });
            names.collect::<Vec<_>>().join(" ")
        };
        let one = |i: &Import| format!("{}: {}", i.from, names(i)).trim().to_string();
        scan(path, text).imports.iter().map(one).collect()
    }

    #[test]
    fn imports_of_javascript() {
        let text = "import a, { b as c, type d } from './a';\nimport * as e from \"./b\";\nimport type { f } from './c';\n\
            import './d.css';\nimport g = require('./e');\nconst { h, i: j } = require('./f');\nconst k = await import('./g');\n\
            (await import('./h')).l();\nexport * from './i';\nexport { m, n as o } from './j';\nexport * as p from './k';\n\
            mock('./l');\nimport.meta.url;\nimport type from './m';\nimport(`./${x}`);\n// import q from './n'\n";
        let want = [
            "./a: a=default c=b d",
            "./b: e=*",
            "./c: f",
            "./d.css:",
            "./e: g=*",
            "./f: h j=i",
            "./g: k=*",
            "./h: =l",
            "./i: =*",
            "./j: m o=n",
            "./k: p=*",
            "./l:",
            "./m: type=default",
        ];
        assert_eq!(said("a.ts", text), want);
        let given = scan("a.ts", "export { a, b as c };\nexport default function D() {}").given;
        let want = [("a", "a"), ("c", "b"), ("default", "D")].map(|(a, b)| (a.into(), b.into()));
        assert_eq!(given, want);
        let lines = scan("a.ts", "\nimport {\n  a,\n  b,\n} from './a';").imports[0].clone();
        assert_eq!((lines.lines, lines.names[1].line), ((1, 4), 3));
        assert!(said("a.ts", "import { a, from './b'\nimport").len() < 2);
    }

    #[test]
    fn imports_of_python() {
        let text = "import a, b.c, d.e as f\nfrom . import g\nfrom ..h.i import (j,  # x\n  k as l,\n)\n\
            from m import *\nif x: from n import o\nyield_ = 1\nfrom p \\\n  import q\nx = import_module('r.s')\nfrom t import u; v = 1\n";
        let want = [
            "a: a=*",
            "b: b=*",
            "b.c:",
            "d.e: f=*",
            ".: g",
            "..h.i: j l=k",
            "m: =*",
            "n: o",
            "p: q",
            "r.s:",
            "t: u",
        ];
        assert_eq!(said("a.py", text), want);
        assert_eq!(said("a.py", "def a():\n    yield from b\nfrom"), [""; 0]);
    }

    #[test]
    fn imports_of_go() {
        let text = "package a\nimport \"fmt\"\nimport (\n\tb \"x/c\"\n\t. \"x/d\"\n\t_ \"x/e\"\n\n\t\"x/f/v2\"\n)\nfunc g() {}\n";
        assert_eq!(
            said("a.go", text),
            ["fmt: fmt=*", "x/c: b=*", "x/d: =*", "x/e:", "x/f/v2: f=*"]
        );
        assert_eq!(scan("a.go", text).package, "a");
    }

    #[test]
    fn imports_of_rust() {
        let text = "pub(crate) use a::{self, b::{c as d, e}, f::*};\nuse g;\n#[path = \"x.rs\"]\npub(crate) mod h;\n\
            mod i {\n  use super::j;\n  fn x() {}\n}\nuse super::k;\nlet l = include_str!(\"m.txt\");\n";
        let want =
            [": a", "a::b: d=c", "a::b: e", "a::f: =*", ": g", "super: j", "super: k", "./m.txt:"];
        assert_eq!(said("a.rs", text), want);
        let all = scan("a.rs", text);
        assert_eq!((all.imports[5].depth, all.imports[6].depth), (1, 0));
        assert_eq!((&all.mods[0].name[..], all.mods[0].path.as_deref()), ("h", Some("x.rs")));
    }

    #[test]
    fn what_a_file_defines() {
        let has = |path: &str, text: &str, want: &str| {
            let mut all: Vec<String> = scan(path, text).defines.into_iter().collect();
            all.sort();
            assert_eq!(all.join(" "), want, "{text}");
        };
        has(
            "a.ts",
            "export async function* a() { const x = 1 }\nexport const { b: c, d } = e;\nlet [f, g] = h;\nexport type I = { x: 1 };",
            "I a c d f g",
        );
        has(
            "a.rs",
            "pub fn a() { fn x() {} }\nimpl B { fn y() {} }\nmacro_rules! c { () => {} }\nstatic mut D: u8 = 1;",
            "D a c",
        );
        has(
            "a.go",
            "func A() { var x int }\nfunc (b B) Y() {}\nconst (\n\tC = x(\n1)\n\tD, E = iota, F\n\tG\n)\ntype H struct {\n\tx int\n}\n",
            "A C D E G H",
        );
        has(
            "a.py",
            "def a(\n  x=1,\n):\n    y = 1\nB: int = 1\nc, d = 1, 2\nif z == 1:\n    e = 1\nclass F:\n    g = 1\nh.i = 1\n",
            "B F a c d e",
        );
    }

    #[test]
    fn names_on_lines() {
        let used = |path: &str, text: &str| {
            let one = |u: &Use| {
                let new = if u.is_new { "!" } else { "" };
                format!("{}.{}{new}", u.path.join(":"), u.members.join("."))
            };
            uses(kind(path).unwrap(), &tokens(path, text)).iter().map(one).collect::<Vec<_>>()
        };
        assert_eq!(used("a.ts", "a.b?.c(d).e = [...f]"), ["a.b.c", "d.", ".e", "f."]);
        assert_eq!(used("a.ts", "const a = b === c"), ["const.", "a.!", "b.", "c."]);
        assert_eq!(used("a.rs", "a::b::<C>::d(0..e, f!())"), ["a:b.", "C.", ".d", "e.", "f."]);
        assert_eq!(used("a.go", "a := b.C(d)"), ["a.!", "b.C", "d."]);
    }
}
