//! How a place uses a definition, and whether it fits another version of it. Only what can't be
//! otherwise counts as not fitting: a commit may be refused for it.

use crate::deep::code::{Kind, What, kind};
use crate::deep::defs::{
    Def, Fields, Form, Gives, Param, Shape, Takes, Tokens, angle, close, is, name_at, open, pair,
    said, split,
};
use std::collections::BTreeSet;

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Fit {
    Yes,
    /// Nobody can tell, why one might ask, and whether that is worth a look. In the history of ten
    /// projects every second place with such a doubt was changed soon, and of the others hardly
    /// one in ten.
    Open(String, bool),
    /// With whether it fails for certain. JavaScript takes whatever it is given.
    No(String, bool),
}

/// What is given to a function.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
struct Args {
    /// By their place, with the names in those that are written as an object.
    plain: Vec<Option<Fields>>,
    by_name: Vec<String>,
    /// `*rest` or `...rest` comes after so many, and `**more`.
    rest: Option<usize>,
    more: bool,
    /// The commas may mean something else.
    open: bool,
    /// The only one is a call, which in Go may give several.
    is_call: bool,
}

/// How a result is taken apart.
#[derive(Clone, Debug, PartialEq, Eq)]
enum Taken {
    /// Nobody looks at it.
    Not,
    /// As one thing, for whatever that is.
    Whole,
    /// In Go: as exactly one.
    One,
    /// By place. `true` if there may be more.
    Places(usize, bool),
    Names(BTreeSet<String>),
    Member(String),
    Place(usize),
    Key,
    Index,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Way {
    Wait,
    /// `?` and `unwrap()`.
    Try,
}

#[derive(Clone, Debug, PartialEq, Eq)]
enum How {
    Call {
        args: Args,
        new: bool,
        by_path: bool,
        ways: Vec<Way>,
        taken: Taken,
    },
    /// `Cart { a, b }`, or `<Cart a={b}>` if it is a tag.
    Fields {
        given: Fields,
        tag: bool,
        plain: usize,
    },
    /// As a value, or a type.
    Other,
}

/// A place that uses a definition.
#[derive(Clone, Debug)]
pub struct Place {
    kind: Kind,
    /// Whoever wrote it has a compiler that looks at types.
    typed: bool,
    how: How,
    /// All of it as one line, the same however it is laid out.
    pub said: String,
    /// The first and the last line.
    pub lines: (usize, usize),
}

pub fn is_typed(path: &str) -> bool {
    !matches!(kind(path), Some(Kind::Python))
        && ![".js", ".jsx", ".mjs", ".cjs"].iter().any(|e| path.ends_with(e))
        && ![".vue", ".svelte", ".astro"].iter().any(|e| path.ends_with(e))
}

/// Where a chain begins that goes on as far as this name: `shop.cart.total`.
fn start_of(all: Tokens, mut at: usize) -> usize {
    while at > 1 {
        let dots = if is(all, at - 1, ":") && is(all, at - 2, ":") {
            2
        } else if is(all, at - 1, ".") {
            1 + usize::from(at > 2 && is(all, at - 2, "?"))
        } else {
            return at;
        };
        let Some(before) = (at - dots).checked_sub(1) else { return at };
        at = match name_at(all, before) {
            Some(_) => before,
            None if is(all, before, ")") || is(all, before, "]") => {
                let Some(open) = open(all, before) else { return at };
                match open.checked_sub(1).filter(|&n| name_at(all, n).is_some()) {
                    Some(name) => name,
                    None => return open,
                }
            }
            None if is(all, before, ">") => return before,
            None => return at,
        };
    }
    at
}

/// How the name at `at` is used there.
pub fn place(path: &str, all: Tokens, at: usize) -> Option<Place> {
    let kind = kind(path)?;
    let start = start_of(all, at);
    let mut next = at + 1;
    if kind == Kind::Rust && pair(all, next, "::") {
        next = angle(all, next + 2).map_or(next, |end| end + 1);
    } else if kind == Kind::Js && is(all, next, "<") {
        next = angle(all, next).map(|end| end + 1).filter(|&n| is(all, n, "(")).unwrap_or(next);
    } else if kind == Kind::Js && pair(all, next, "?.") && is(all, next + 2, "(") {
        next += 2;
    } else if kind == Kind::Go && is(all, next, "[") {
        let end = close(all, next) + 1;
        next = if is(all, end, "(") { end } else { next };
    }
    let before =
        |n: usize, word: &str| start.checked_sub(n).and_then(|n| name_at(all, n)) == Some(word);
    let near = all.get(next).is_some_and(|t| t.line == all[next - 1].line || kind != Kind::Js);
    let (mut from, mut end) = (start, at);
    let how = if is(all, next, "(") && near && !is_definition(kind, all, start, next) {
        end = close(all, next);
        let args = args(kind, all, next, end);
        let new = before(1, "new");
        from -= usize::from(new);
        let by_path = at > 1 && is(all, at - 1, ":");
        let (ways, taken, (a, b)) = taken(kind, all, from, end);
        (from, end) = (a, b);
        How::Call { args, new, by_path, ways, taken }
    } else if is(all, next, "{") && matches!(kind, Kind::Rust | Kind::Go) {
        match literal(kind, all, start, next) {
            Some((given, plain)) => {
                end = close(all, next);
                How::Fields { given, tag: false, plain }
            }
            None => How::Other,
        }
    } else if kind == Kind::Js
        && is(all, at + 1, "=")
        && is(all, at + 2, "{")
        && start > 0
        && is(all, start - 1, ":")
    {
        // `const cart: Cart = { … }`
        end = close(all, at + 2);
        How::Fields { given: object(all, at + 2, end), tag: false, plain: 0 }
    } else if kind == Kind::Js
        && start > 0
        && is(all, start - 1, "<")
        && (path.ends_with('x') || !is_typed(path))
        && let Some((given, to)) = tag(all, at + 1)
    {
        end = to;
        How::Fields { given, tag: true, plain: 0 }
    } else {
        How::Other
    };
    let end = end.min(all.len() - 1);
    let said = said(all, from, end + 1);
    let lines = (all[from].line, all[end].line);
    Some(Place { kind, typed: is_typed(path), how, said, lines })
}

/// `fn total(`, `total(a) {` in a class.
fn is_definition(kind: Kind, all: Tokens, start: usize, next: usize) -> bool {
    let words = ["fn", "func", "function", "def", "class", "macro_rules"];
    let before = start.checked_sub(1).and_then(|n| name_at(all, n));
    before.is_some_and(|w| words.contains(&w))
        || kind == Kind::Js && {
            let end = close(all, next);
            let word = name_at(all, next - 1).unwrap_or_default();
            is(all, end + 1, "{")
                && all[end + 1].line == all.get(end).map_or(0, |t| t.line)
                && !matches!(word, "if" | "for" | "while" | "switch")
                && start > 0
                && (is(all, start - 1, "{")
                    || is(all, start - 1, "}")
                    || is(all, start - 1, ",")
                    || is(all, start - 1, ";"))
        }
}

// ---- what is given ----

fn args(kind: Kind, all: Tokens, start: usize, end: usize) -> Args {
    let mut out = Args::default();
    let to = end.min(all.len());
    // Where commas belong to something else.
    let mut parts = Vec::new();
    let (mut from, mut at) = (start + 1, start + 1);
    while at < to {
        let token = all[at];
        let first = at == from || is(all, at - 1, "=") || name_at(all, at - 1) == Some("move");
        if token.is(",") {
            parts.push((from, at));
            from = at + 1;
        } else if token.is("(") || token.is("[") || token.is("{") {
            at = close(all, at);
        } else if kind == Kind::Rust && token.is("|") && first {
            at = (at + 1..to).find(|&n| is(all, n, "|")).unwrap_or(to);
        } else if kind == Kind::Python && token.what == What::Name && token.text == "lambda" {
            at = (at + 1..to).find(|&n| is(all, n, ":")).unwrap_or(to);
        } else if token.is("<") && matches!(kind, Kind::Rust | Kind::Js) {
            let turbo = at > 1 && pair(all, at - 2, "::") && kind == Kind::Rust;
            match angle(all, at).filter(|e| *e < to) {
                Some(end) if turbo || first && kind == Kind::Rust => at = end,
                // `new Map<string, Cart>()`
                Some(end) if kind == Kind::Js && is(all, end + 1, "(") => at = end,
                Some(end) => out.open |= (at..end).any(|n| is(all, n, ",")),
                None => {}
            }
            // The text between two tags may have anything in it.
            let tag = kind == Kind::Js && first && name_at(all, at + 1).is_some();
            out.open |= tag && (at..to).any(|n| is(all, n, ","));
        } else if token.is("$") && kind == Kind::Rust {
            out.open = true;
        }
        at += 1;
    }
    if from < to {
        parts.push((from, to));
    }
    for &(a, b) in &parts {
        let stars = (a..b).take_while(|&n| is(all, n, "*")).count();
        let dots = (a..b).take_while(|&n| is(all, n, ".")).count();
        if kind == Kind::Python && stars == 2 {
            out.more = true;
        } else if kind == Kind::Python && stars == 1 || kind == Kind::Js && dots == 3 {
            out.rest.get_or_insert(out.plain.len());
        } else if kind == Kind::Rust && b == a + 2 && pair(all, a, "..") {
            // `Kind::Broken(..)` in a pattern
            out.rest.get_or_insert(out.plain.len());
        } else if kind == Kind::Go && (1..=3).all(|n| b >= a + 4 && is(all, b - n, ".")) {
            out.plain.push(None);
            out.rest = Some(out.plain.len());
        } else if kind == Kind::Python && is(all, a + 1, "=") && !is(all, a + 2, "=") {
            out.by_name.extend(name_at(all, a).map(String::from));
        } else {
            let whole = kind == Kind::Js && is(all, a, "{") && close(all, a) + 1 == b;
            out.plain.push(whole.then(|| object(all, a, b - 1)));
        }
        if a == b {
            out.open = true;
        }
    }
    // `total(x for x in y)` is one, and `total($a)` in a macro may be many.
    if let [(_, b)] = parts[..] {
        out.is_call = is(all, b - 1, ")");
    }
    out
}

/// The names in `{ a, b: c, ...d }`.
fn object(all: Tokens, start: usize, end: usize) -> Fields {
    let mut out = Fields::default();
    for (a, b) in split(all, start + 1, end) {
        let token = all.get(a).filter(|t| a < b && matches!(t.what, What::Name | What::Text));
        let token = token.filter(|_| {
            a + 1 == b || is(all, a + 1, ":") || is(all, a + 1, "(") || is(all, a + 1, "=")
        });
        match token {
            Some(token) => out.all.push((token.text.into(), false)),
            None => out.open = true,
        }
    }
    out
}

/// `Cart { a: 1, ..b }` and `Cart{A: 1}`, and how many there are without a name. `None` if the
/// bracket begins something else.
fn literal(kind: Kind, all: Tokens, start: usize, at: usize) -> Option<(Fields, usize)> {
    let before = start.checked_sub(1).map(|n| all[n]);
    let is_value = match kind {
        Kind::Rust => before.is_none_or(|t| match t.what {
            What::Name => matches!(
                t.text,
                "let" | "return" | "in" | "match" | "if" | "else" | "ref" | "mut" | "box" | "while"
            ),
            What::Sign => {
                !matches!(t.text, "<" | "+")
                    && !(t.text == ">" && t.close && start > 1 && is(all, start - 2, "-"))
                // `T: Cart {`, but `a: Cart { … }` is a value.
            }
            _ => false,
        }),
        _ => before.is_some_and(|t| match t.what {
            What::Name => matches!(t.text, "return" | "case"),
            What::Sign => {
                matches!(t.text, "&" | "=" | "(" | "," | ":" | "{" | "}") && t.text != ")"
            }
            _ => false,
        }),
    };
    if !is_value {
        return None;
    }
    let end = close(all, at);
    if end >= all.len() {
        return None;
    }
    let (mut out, mut plain) = (Fields::default(), 0);
    for (mut a, b) in split(all, at + 1, end) {
        while is(all, a, "#") && kind == Kind::Rust {
            a = close(all, a + 1) + 1;
        }
        if kind == Kind::Rust && pair(all, a, "..") {
            out.open = true;
            continue;
        }
        while matches!(name_at(all, a), Some("ref" | "mut")) && a + 1 < b {
            a += 1;
        }
        let name = match all.get(a) {
            Some(t) if t.what == What::Name => t.text,
            // `Pair { 0: a }`
            Some(_) if kind == Kind::Rust => return None,
            _ => "",
        };
        let colon = is(all, a + 1, ":") && !pair(all, a + 1, "::");
        match kind {
            Kind::Rust if !colon && a + 1 != b => return None,
            Kind::Go if !colon => plain += 1,
            _ => out.all.push((name.into(), false)),
        }
    }
    Some((out, plain))
}

/// What a tag is given: `<Cart a={b} c {...d}>`, and where that ends.
fn tag(all: Tokens, mut at: usize) -> Option<(Fields, usize)> {
    let mut out = Fields::default();
    if is(all, at, "<") {
        at = angle(all, at)? + 1;
    }
    loop {
        let token = all.get(at)?;
        if token.is(">") || token.is("/") && is(all, at + 1, ">") {
            // What is between the tags is given as `children`.
            if token.is(">") {
                out.open = true;
            }
            return Some((out, at));
        }
        if token.is("{") {
            out.open = true;
            at = close(all, at) + 1;
            continue;
        }
        if token.what != What::Name {
            return None;
        }
        let mut name = token.text.to_string();
        at += 1;
        while is(all, at, "-") && all[at].close && name_at(all, at + 1).is_some() {
            name = format!("{name}-{}", all[at + 1].text);
            at += 2;
        }
        if is(all, at, "=") {
            at = if is(all, at + 1, "{") { close(all, at + 1) + 1 } else { at + 2 };
        }
        if !matches!(&name[..], "key" | "ref") && !name.contains('-') {
            out.all.push((name, false));
        }
    }
}

// ---- what becomes of the result ----

/// From the first token of a call to its last: how the result is taken, and what belongs to that.
fn taken(kind: Kind, all: Tokens, start: usize, end: usize) -> (Vec<Way>, Taken, (usize, usize)) {
    let (mut a, mut b) = (start, end);
    let mut ways = Vec::new();
    loop {
        let before = a.checked_sub(1);
        let word = before.and_then(|n| name_at(all, n));
        if kind != Kind::Rust && word == Some("await") {
            ways.push(Way::Wait);
            a -= 1;
        } else if kind == Kind::Rust && is(all, b + 1, ".") && name_at(all, b + 2) == Some("await")
        {
            ways.push(Way::Wait);
            b += 2;
        } else if kind == Kind::Rust && is(all, b + 1, "?") {
            ways.push(Way::Try);
            b += 1;
        } else if kind == Kind::Rust
            && is(all, b + 1, ".")
            && matches!(name_at(all, b + 2), Some("unwrap" | "expect"))
            && is(all, b + 3, "(")
        {
            ways.push(Way::Try);
            b = close(all, b + 3);
        } else if before.is_some_and(|n| is(all, n, "("))
            && is(all, b + 1, ")")
            && a.checked_sub(2).is_none_or(|n| {
                all[n].what == What::Sign && !matches!(all[n].text, ")" | "]" | ">" | "!")
                    || matches!(all[n].text, "return" | "in")
            })
        {
            // `(total())`
            (a, b) = (a - 1, b + 1);
        } else if let Some(n) = once(kind, all, a, b) {
            (a, b) = (n, b + 1);
        } else {
            break;
        }
        if b >= all.len() {
            break;
        }
    }
    let line = all[b.min(all.len() - 1)].line;
    let near = |n: usize| all.get(n).is_some_and(|t| t.line == line || kind == Kind::Rust);
    let dot = b + 1 + usize::from(pair(all, b + 1, "?."));
    // In JavaScript and Rust a chain goes on in the next line.
    let chained = kind != Kind::Python && kind != Kind::Go || near(dot);
    if is(all, dot, ".") && chained {
        match all.get(dot + 1) {
            Some(t) if t.what == What::Name => {
                return (ways, Taken::Member(t.text.into()), (a, dot + 1));
            }
            Some(t) if t.what == What::Number => {
                let place = t.text.parse().map_or(Taken::Whole, Taken::Place);
                return (ways, place, (a, dot + 1));
            }
            _ => {}
        }
    }
    if is(all, b + 1, "[") && near(b + 1) {
        let (inside, stop) = (b + 2, close(all, b + 1));
        let one = all.get(inside).filter(|_| stop == inside + 1);
        let taken = match one {
            Some(t) if t.what == What::Text => Taken::Key,
            Some(t) if t.what == What::Number => t.text.parse().map_or(Taken::Index, Taken::Place),
            _ => Taken::Index,
        };
        return (ways, taken, (a, stop));
    }
    let next = all.get(b + 1);
    let over = next.is_none_or(|t| {
        [";", "}"].iter().any(|s| t.is(s))
            || kind != Kind::Rust && t.line > line
            || kind == Kind::Go && t.is("{")
            || kind == Kind::Rust && t.what == What::Name && t.text == "else"
    });
    let before = a.checked_sub(1);
    let set = before.filter(|&n| {
        let more = ["=", "!", "<", ">", "+", "-", "*", "/", "|", "&", "%", "^"];
        is(all, n, "=") && !(n > 0 && all[n].close && more.iter().any(|s| is(all, n - 1, s)))
    });
    if let Some(equals) = set.filter(|_| over) {
        let (taken, from) = pattern(kind, all, equals);
        return (ways, taken, (from, b));
    }
    let begins = before.is_none_or(|n| {
        [";", "{", "}"].iter().any(|s| is(all, n, s))
            || kind != Kind::Rust && all[n].line < all[a].line
    });
    let ends = match kind {
        // Without a `;` it is what the block gives.
        Kind::Rust => next.is_some_and(|t| t.is(";")),
        _ => over,
    };
    if begins
        && ends
        && !before.is_some_and(|n| is(all, n, "\\") || is(all, n, ",") || is(all, n, "("))
    {
        return (ways, Taken::Not, (a, b));
    }
    let one = kind == Kind::Go && {
        let sign = |t: &crate::deep::code::Token| {
            t.what == What::Sign
                && ["+", "-", "*", "/", "=", "!", "<", ">", "&", "|", "%"].contains(&t.text)
        };
        next.is_some_and(|t| t.line == line && (sign(t) || t.is(",")))
            || before.is_some_and(|n| {
                all[n].line == all[a].line && (sign(&all[n]) && !is(all, n, "=") || is(all, n, ","))
                    || name_at(all, n) == Some("if")
            })
    };
    (ways, if one { Taken::One } else { Taken::Whole }, (a, b))
}

/// `SHELLS.get_or_init(|| total())` gives what the call gives. Where that begins.
fn once(kind: Kind, all: Tokens, a: usize, b: usize) -> Option<usize> {
    let name = a.checked_sub(4)?;
    let fits = kind == Kind::Rust
        && pair(all, a - 2, "||")
        && is(all, a - 3, "(")
        && is(all, b + 1, ")")
        && matches!(name_at(all, name), Some("get_or_init" | "get_or_insert_with"));
    fits.then(|| start_of(all, name))
}

/// What is before a `=`, and where that begins.
fn pattern(kind: Kind, all: Tokens, equals: usize) -> (Taken, usize) {
    let line = all[equals].line;
    let starts = |n: usize| n == 0 || [";", "{", "}"].iter().any(|s| is(all, n - 1, s));
    let Some(mut last) = equals.checked_sub(1) else { return (Taken::Whole, equals) };
    match kind {
        Kind::Go => {
            if is(all, last, ":") && last > 0 {
                last -= 1;
            }
            // `if a, err := total(); err != nil {`
            let word = |n: usize| {
                matches!(name_at(all, n), Some("if" | "for" | "switch" | "var" | "case"))
            };
            let mut from = last;
            while from > 0 && !starts(from) && !word(from - 1) && all[from - 1].line == line {
                from = match is(all, from - 1, ")") || is(all, from - 1, "]") {
                    true => open(all, from - 1).unwrap_or(from - 1),
                    false => from - 1,
                };
            }
            match split(all, from, last + 1).len() {
                1 => (Taken::One, from),
                n => (Taken::Places(n, false), from),
            }
        }
        Kind::Python => {
            let mut from = last;
            while from > 0 && !starts(from) {
                let before = from - 1;
                if is(all, before, ")") || is(all, before, "]") {
                    from = open(all, before).unwrap_or(before);
                } else if all[before].line == line && !is(all, before, "=") {
                    from = before;
                } else {
                    break;
                }
            }
            let (mut a, mut b) = (from, last + 1);
            let mut list = false;
            if (is(all, a, "(") || is(all, a, "[")) && close(all, a) == last {
                list = is(all, a, "[");
                (a, b) = (a + 1, last);
            }
            let parts = split(all, a, b);
            let several = parts.len() > 1 || is(all, b - 1, ",") || list;
            // `total: int = …`, `a[b, c] = …`
            let plain = !(a..b).any(|n| is(all, n, ":"));
            let rest = parts.iter().filter(|p| is(all, p.0, "*")).count();
            match several && plain {
                true => (Taken::Places(parts.len() - rest, rest > 0), from),
                false => (Taken::Whole, from),
            }
        }
        Kind::Js | Kind::Rust => {
            // As far as the `let`.
            let mut from = last;
            loop {
                let word = name_at(all, from);
                if matches!(word, Some("let" | "const" | "var")) {
                    break;
                }
                if is(all, from, ")") || is(all, from, "]") || is(all, from, "}") {
                    match open(all, from) {
                        Some(n) => from = n,
                        None => return (Taken::Whole, equals),
                    }
                }
                if from == 0 || starts(from) || equals - from > 200 {
                    break;
                }
                from -= 1;
            }
            let word = matches!(name_at(all, from), Some("let" | "const" | "var"));
            // `({ a } = total())`
            if !word && kind == Kind::Rust || !word && !is(all, from, "(") {
                return (Taken::Whole, from);
            }
            let a = from + usize::from(word);
            let end = close(all, a);
            // After it there may be its type.
            if end + 1 != equals && !is(all, end + 1, ":") {
                return (Taken::Whole, from);
            }
            let dots = |p: &(usize, usize)| is(all, p.0, ".");
            let parts = split(all, a + 1, end);
            let rest = parts.iter().filter(|p| dots(p)).count();
            let taken = if kind == Kind::Rust && is(all, a, "(") && !parts.is_empty() {
                let one = parts.len() == 1 && !is(all, end - 1, ",");
                if one { Taken::Whole } else { Taken::Places(parts.len() - rest, rest > 0) }
            } else if kind == Kind::Js && is(all, a, "[") {
                Taken::Places(parts.len() - rest, true)
            } else if kind == Kind::Js && is(all, a, "{") {
                let names = parts.iter().filter(|p| !dots(p));
                // What has a value for when it isn't there may be missing.
                let names = names.filter(|p| !(p.0..p.1).any(|n| is(all, n, "=")));
                let names = names.filter_map(|p| name_at(all, p.0).map(String::from));
                Taken::Names(names.collect())
            } else {
                Taken::Whole
            };
            (taken, from)
        }
    }
}

// ---- whether it fits ----

fn some(n: usize, what: &str) -> String {
    format!("{n} {what}{}", if n == 1 { "" } else { "s" })
}

/// A count as it is said: "2 arguments", "at least 1 argument", "1 to 3 arguments".
fn wanted(least: usize, most: Option<usize>) -> String {
    match most {
        Some(most) if most == least => some(most, "argument"),
        Some(most) if least == 0 => format!("at most {}", some(most, "argument")),
        Some(most) => format!("{least} to {most} arguments"),
        None => format!("at least {}", some(least, "argument")),
    }
}

impl Place {
    /// Whether it is called or made here, and not just a word that may be something else.
    pub fn is_call(&self) -> bool {
        !matches!(self.how, How::Other)
    }

    /// Whether it fits one version of a definition, which has another one as well. What both have
    /// alike is not asked for: that the work fits neither is nobody's change.
    pub fn fits(&self, here: &[Def], other: &[Def]) -> Fit {
        if here.is_empty() {
            return Fit::No("is gone".into(), true);
        }
        if let ([here], [other]) = (here, other) {
            return self.fits_one(here, other);
        }
        // One for each system, or one for each way to call it: which one counts, nobody can tell.
        let mut left: Vec<&Def> = here.iter().collect();
        let stays = |o: &Def| {
            let found = left.iter().position(|d| same(d, o));
            found.map(|n| left.swap_remove(n)).is_some()
        };
        if other.iter().all(stays) {
            return Fit::Yes;
        }
        let pairs = here.iter().zip(other).map(|(d, o)| self.fits_one(d, o));
        let mut odd = pairs.filter_map(|fit| match fit {
            Fit::Yes => None,
            Fit::Open(why, worth) => Some((why, worth)),
            Fit::No(why, _) => Some((why, true)),
        });
        match odd.next() {
            Some((why, worth)) => Fit::Open(why, worth),
            None if here.len() == other.len() => Fit::Yes,
            None => Fit::Open("has other versions".into(), false),
        }
    }

    fn fits_one(&self, here: &Def, other: &Def) -> Fit {
        if same(here, other) {
            return Fit::Yes;
        }
        match (&here.what, &other.what, &self.how) {
            // `<Cart a={b}>` gives one object.
            (Form::Call { params, open, .. }, _, How::Fields { given, tag: true, .. }) => {
                match params.first() {
                    Some(Param { fields: Some(fields), .. }) if !open => {
                        self.fields(fields, given, true)
                    }
                    _ => Fit::Open("takes something else".into(), false),
                }
            }
            (Form::Fields(fields), _, How::Fields { given, tag: false, plain }) => {
                if self.kind == Kind::Go && *plain > 0 {
                    let n = fields.all.len();
                    return match *plain == n {
                        true => Fit::Open("has other fields".into(), false),
                        false => Fit::No(format!("has {}, gets {plain}", some(n, "field")), true),
                    };
                }
                self.fields(fields, given, false)
            }
            // Where a type only is named, what is in it makes no difference.
            (Form::Fields(_), Form::Fields(_), _) => Fit::Yes,
            (Form::Value | Form::Enum(_), Form::Value | Form::Enum(_), _) => Fit::Yes,
            (
                Form::Call { params, open, gives, own, .. },
                Form::Call { params: old, open: was_open, gives: gave, own: owned, .. },
                How::Call { args, by_path, ways, taken, .. },
            ) => {
                let was: &[Param] = old;
                let more = usize::from(*own && *by_path);
                let args = self.args(params, *open, was, *was_open, args, more);
                let both = own == owned || !by_path;
                let args = match args {
                    Fit::Yes if !both => Fit::Open("is called on something else".into(), false),
                    args => args,
                };
                let same_time = gives.later == gave.later;
                // Whoever uses what only the other one has is found by that name.
                let more = |a: &Gives, b: &Gives| same_time && grows(&a.shape, &b.shape);
                let only_more = more(gave, gives) || more(gives, gave);
                let result = match alike(self.kind, gives, gave) {
                    true => Fit::Yes,
                    false => match self.result(gives, ways, taken) {
                        Fit::Open(..) if only_more => Fit::Yes,
                        Fit::Open(why, _) if self.typed && differs(&gave.shape, &gives.shape) => {
                            Fit::Open(why, true)
                        }
                        result => result,
                    },
                };
                match (args, result) {
                    (Fit::No(why, true), _) | (_, Fit::No(why, true)) => Fit::No(why, true),
                    (Fit::No(why, _), _) | (_, Fit::No(why, _)) => Fit::No(why, false),
                    (Fit::Open(why, worth), other) | (other, Fit::Open(why, worth)) => {
                        Fit::Open(why, worth || matches!(other, Fit::Open(_, true)))
                    }
                    _ if here.more() != other.more() => Fit::Open("has another head".into(), false),
                    _ => Fit::Yes,
                }
            }
            (Form::Call { .. }, Form::Call { .. }, _) => {
                Fit::Open("takes or gives something else".into(), false)
            }
            _ => Fit::Open("is something else".into(), false),
        }
    }

    /// Names that are given, where an object with these fields is asked for.
    fn fields(&self, fields: &Fields, given: &Fields, tag: bool) -> Fit {
        let odd = given.all.iter().find(|g| !fields.open && !fields.has(&g.0));
        if let Some((name, _)) = odd.filter(|(n, _)| !(tag && n == "children")) {
            return Fit::No(format!("has no `{name}`"), self.typed);
        }
        let lacks = fields.all.iter().find(|f| !f.1 && !given.open && !given.has(&f.0));
        match lacks {
            Some((name, _)) if self.typed => Fit::No(format!("needs a `{name}`"), true),
            Some((name, _)) => Fit::Open(format!("may need a `{name}`"), true),
            None => Fit::Yes,
        }
    }

    fn args(
        &self,
        params: &[Param],
        open: bool,
        old: &[Param],
        was_open: bool,
        args: &Args,
        more: usize,
    ) -> Fit {
        if params == old && open == was_open {
            return Fit::Yes;
        }
        if open || args.open {
            return Fit::Open("takes something else".into(), false);
        }
        let by_place: Vec<&Param> =
            params.iter().filter(|p| p.takes == Takes::One && !p.by_name).collect();
        let endless = params.iter().any(|p| p.takes == Takes::Rest);
        let any_name = params.iter().any(|p| p.takes == Takes::Named);
        let count = args.plain.len();
        let given = args.rest.unwrap_or(count);
        let most = (!endless).then_some(by_place.len() + more);
        let needed = |p: &&&Param| !p.optional && !args.by_name.contains(&p.name);
        let least = by_place.iter().filter(needed).count() + more;
        if self.kind == Kind::Go && args.is_call && count == 1 && (least > 1 || most != Some(1)) {
            return Fit::Open("takes something else".into(), true);
        }
        let hard = self.kind != Kind::Js || self.typed;
        let total = count + args.by_name.len();
        let gets = |why: String| format!("takes {why}, gets {total}");
        if most.is_some_and(|m| given > m) {
            let least = params.iter().filter(|p| !p.optional && p.takes == Takes::One).count();
            let most = most.map(|m| m + params.iter().filter(|p| p.by_name).count());
            return Fit::No(gets(wanted(least + more, most)), hard);
        }
        // `total(a, b...)` has one for each.
        let list = self.kind == Kind::Go && args.rest.is_some();
        if list && !endless {
            return Fit::No("takes no list".into(), true);
        }
        for name in &args.by_name {
            let found = params.iter().position(|p| p.name == *name && p.takes == Takes::One);
            match found.map(|n| &params[n]) {
                None if !any_name => return Fit::No(format!("takes no `{name}`"), true),
                Some(p) if p.by_place && !any_name => {
                    return Fit::No(format!("takes `{name}` by its place only"), true);
                }
                _ => {}
            }
            let place = by_place.iter().position(|p| p.name == *name);
            if place.is_some_and(|n| n + more < given) && !any_name {
                return Fit::No(format!("gets `{name}` twice"), true);
            }
        }
        if list || args.rest.is_none() && !args.more {
            let by_name = params.iter().filter(|p| p.by_name && !p.optional);
            if let Some(p) = by_name.into_iter().find(|p| !args.by_name.contains(&p.name)) {
                return Fit::No(format!("needs `{}`", p.name), true);
            }
            let missing = by_place.iter().skip(count.saturating_sub(more)).find(|p| needed(p));
            if count < more || missing.is_some() {
                let all = params.iter().filter(|p| p.takes == Takes::One);
                let least = all.clone().filter(|p| !p.optional).count() + more;
                let why = gets(wanted(least, (!endless).then_some(all.count() + more)));
                return if hard { Fit::No(why, true) } else { Fit::Open(why, true) };
            }
        } else if params.len() != old.len() && self.kind != Kind::Rust {
            return Fit::Open("takes something else".into(), true);
        }
        // All that is given has a place. Whether it is the right thing is another matter.
        let strict = self.typed && self.kind != Kind::Go;
        let shared =
            |a: &Param, b: &Param| a.name == b.name || a.name.is_empty() || b.name.is_empty();
        let names = |all: &[Param]| all.iter().map(|p| p.name.clone()).collect::<BTreeSet<_>>();
        for (n, param) in by_place.iter().enumerate().take(given.saturating_sub(more)) {
            if let (Some(fields), Some(Some(given))) = (&param.fields, args.plain.get(n + more)) {
                match self.fields(fields, given, false) {
                    Fit::Yes => continue,
                    other => return other,
                }
            }
            let Some(was) = old.get(n) else { continue };
            if !shared(param, was) && names(params) == names(old) {
                return Fit::Open("takes them in another order".into(), true);
            }
            if !widens(self.kind, &was.text, &param.text) {
                let name =
                    if param.name.is_empty() { "what".into() } else { format!("`{}`", param.name) };
                return Fit::Open(format!("takes another type for {name}"), strict);
            }
        }
        for name in &args.by_name {
            let text = |all: &[Param]| all.iter().find(|p| p.name == *name).map(|p| p.text.clone());
            if let (Some(was), Some(now)) = (text(old), text(params))
                && !widens(self.kind, &was, &now)
            {
                return Fit::Open(format!("takes another type for `{name}`"), strict);
            }
        }
        Fit::Yes
    }

    fn result(&self, gives: &Gives, ways: &[Way], taken: &Taken) -> Fit {
        let mut shape = &gives.shape;
        let mut later = gives.later;
        let other = || Fit::Open("gives something else".into(), false);
        let no = |why: &str| Fit::No(why.into(), self.typed || self.kind == Kind::Python);
        let known = |s: &Shape| !matches!(s, Shape::Open | Shape::Named(_));
        for way in ways {
            match way {
                Way::Wait if later => later = false,
                // `await 1` is fine there.
                Way::Wait if self.kind == Kind::Js => {}
                Way::Wait if known(shape) => return no("is not async"),
                Way::Wait => return other(),
                Way::Try if later => return no("is async"),
                Way::Try => match shape {
                    Shape::Maybe(inner) | Shape::Result(inner) => shape = inner,
                    Shape::Open | Shape::Named(_) => return other(),
                    _ => return no("gives neither an Option nor a Result"),
                },
            }
        }
        if later {
            return match taken {
                Taken::Member(name) if matches!(&name[..], "then" | "catch" | "finally") => {
                    Fit::Yes
                }
                Taken::Not | Taken::Whole | Taken::One => Fit::Open("is async".into(), true),
                Taken::Member(_) if self.kind != Kind::Js => Fit::Open("is async".into(), true),
                _ => no("is async"),
            };
        }
        let gone = |what: &str| no(&format!("gives {what}"));
        let (python, rust) = (self.kind == Kind::Python, self.kind == Kind::Rust);
        match (taken, shape) {
            (Taken::Not, _) => Fit::Yes,
            (Taken::Whole, _) | (_, Shape::Open) => other(),
            (Taken::One, Shape::Tuple(n)) => gone(&some(*n, "value")),
            (_, Shape::Nothing) if self.kind == Kind::Go || *taken != Taken::One => match taken {
                Taken::Member(_) if rust => other(),
                _ => gone("nothing"),
            },
            (Taken::One, _) => other(),
            (Taken::Places(n, more), Shape::Tuple(m)) => match n == m || *more && n <= m {
                true => Fit::Yes,
                // `const [a] = total()` may take less, and gets nothing for what isn't there.
                false => gone(&some(*m, "value")),
            },
            (Taken::Places(..), Shape::One) => gone("one value"),
            (Taken::Places(..), Shape::List) if rust => gone("a list"),
            (Taken::Places(..), Shape::Maybe(_)) => gone("an Option"),
            (Taken::Places(..), Shape::Result(_)) => gone("a Result"),
            (Taken::Places(..), Shape::Fields(..)) if !python => gone("no list"),
            (Taken::Names(names), Shape::Fields(all, open)) => {
                match names.iter().find(|n| !all.contains(*n) && !open) {
                    Some(name) => gone(&format!("no `{name}`")),
                    None => Fit::Yes,
                }
            }
            (Taken::Names(names), Shape::Tuple(_) | Shape::List | Shape::One)
                if !names.contains("length") && !names.contains("size") =>
            {
                gone("no names")
            }
            (Taken::Member(name), Shape::Fields(all, open)) if !python => {
                let usual = ["toString", "hasOwnProperty", "valueOf", "then"];
                match all.contains(name) || *open {
                    true => Fit::Yes,
                    false if usual.contains(&&name[..]) => other(),
                    false => gone(&format!("no `{name}`")),
                }
            }
            (Taken::Member(name), Shape::Tuple(_)) if rust || python => {
                let usual: &[&str] = match rust {
                    true => &[
                        "clone",
                        "into",
                        "cmp",
                        "eq",
                        "ne",
                        "partial_cmp",
                        "hash",
                        "borrow",
                        "try_into",
                        "to_owned",
                    ],
                    false => &["count", "index"],
                };
                if usual.contains(&&name[..]) { other() } else { gone("several values") }
            }
            (Taken::Member(name), Shape::Maybe(_))
                if matches!(&name[..], "is_ok" | "is_err" | "map_err") =>
            {
                gone("an Option")
            }
            (Taken::Member(name), Shape::Result(_))
                if matches!(&name[..], "is_some" | "is_none" | "ok_or" | "ok_or_else") =>
            {
                gone("a Result")
            }
            (Taken::Member(name), Shape::One | Shape::List)
                if rust
                    && matches!(
                        &name[..],
                        "is_some"
                            | "is_none"
                            | "is_ok"
                            | "is_err"
                            | "unwrap_or"
                            | "ok"
                            | "ok_or"
                            | "unwrap_or_default"
                            | "unwrap_or_else"
                            | "map_err"
                    ) =>
            {
                gone("neither an Option nor a Result")
            }
            (Taken::Place(n), Shape::Tuple(m)) => match n < m {
                true => Fit::Yes,
                false => gone(&some(*m, "value")),
            },
            (Taken::Key, Shape::Tuple(_)) => gone("several values"),
            (Taken::Key | Taken::Index | Taken::Place(_), Shape::One) if python => {
                gone("one value")
            }
            (Taken::Index, Shape::Tuple(_)) if rust => gone("several values"),
            _ => other(),
        }
    }
}

impl Def {
    fn more(&self) -> &str {
        match &self.what {
            Form::Call { more, .. } => more,
            _ => "",
        }
    }
}

/// Whether both look the same from elsewhere.
pub fn same(a: &Def, b: &Def) -> bool {
    let called = |p: &Param| (p.takes, p.optional, p.by_place, p.by_name, p.text.clone());
    let by_name = a.by_name || b.by_name;
    match (&a.what, &b.what) {
        (
            Form::Call { params: x, open: m, gives: g, more: i, own: s },
            Form::Call { params: y, open: n, gives: h, more: j, own: t },
        ) => {
            // Where arguments go by their place, a parameter may be called anything, unless two of
            // them change places.
            let has = |all: &[Param], name: &str| all.iter().any(|p| p.name == name);
            let named = |a: &Param, b: &Param| {
                by_name && !a.by_place && a.takes == Takes::One
                    || has(y, &a.name)
                    || has(x, &b.name)
            };
            x.len() == y.len()
                && x.iter().zip(y).all(|(a, b)| {
                    called(a) == called(b)
                        && a.fields == b.fields
                        && (a.name == b.name || !named(a, b))
                })
                && (m, i, s) == (n, j, t)
                && g.later == h.later
                && g.text == h.text
                && (g.shape == h.shape)
        }
        // Each variant counts for itself. What one more breaks is in `arms`.
        (Form::Value | Form::Enum(_), Form::Value | Form::Enum(_)) => true,
        (x, y) => x == y,
    }
}

/// Whether whoever takes what one version gave gets the same here.
fn alike(kind: Kind, here: &Gives, was: &Gives) -> bool {
    if here == was {
        return true;
    }
    if here.later != was.later || !matches!(kind, Kind::Js | Kind::Python) {
        return false;
    }
    // Nothing is written down, and what the body has says nothing against it: `return total`
    // became `return other`.
    let open = here.shape == Shape::Open && here.text.is_empty();
    // Somebody only wrote down what it gives.
    let one = here.text.is_empty() != was.text.is_empty();
    open || one && (here.shape == was.shape || was.shape == Shape::Open)
}

/// Whether something has all that another one had.
fn grows(was: &Shape, here: &Shape) -> bool {
    match (was, here) {
        (Shape::Nothing, _) => true,
        (Shape::Fields(a, false), Shape::Fields(b, _)) => a.is_subset(b),
        _ => false,
    }
}

/// Whether it is another sort of thing: a list and not one, two and not a list.
fn differs(was: &Shape, here: &Shape) -> bool {
    let sort = |of: &Shape| match of {
        Shape::Open => 0,
        Shape::Named(_) | Shape::One | Shape::Fields(..) => 1,
        Shape::Nothing => 2,
        Shape::Tuple(_) => 3,
        Shape::List => 4,
        Shape::Maybe(_) => 5,
        Shape::Result(_) => 6,
    };
    let (was, here) = (sort(was), sort(here));
    was != here && was != 0 && here != 0
}

/// Whether what fits one type fits the other one for certain.
fn widens(kind: Kind, was: &str, now: &str) -> bool {
    if was == now {
        return true;
    }
    match kind {
        // Types were only added or taken away.
        Kind::Python | Kind::Js if was.is_empty() || now.is_empty() => true,
        Kind::Python | Kind::Js => {
            let all: Vec<&str> = now.split(" | ").collect();
            matches!(now, "any" | "unknown" | "Any" | "object")
                || all.len() > 1 && was.split(" | ").all(|w| all.contains(&w))
                || now.strip_prefix("Optional [ ").and_then(|n| n.strip_suffix(" ]")) == Some(was)
        }
        _ => false,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::deep::code::tokens;
    use crate::deep::defs::defs;

    fn one(fit: Fit) -> &'static str {
        match fit {
            Fit::Yes => "yes",
            Fit::Open(..) => "open",
            Fit::No(_, true) => "no",
            Fit::No(_, false) => "soft",
        }
    }

    /// The last `total` in some code, or the last `Cart`, and how it fits both versions.
    fn fits(path: &str, code: &str, old: &str, new: &str) -> (Fit, Fit, Place) {
        let all = tokens(path, code);
        let named = |n: &str| all.iter().rposition(|t| t.is_name(n));
        let (name, at) =
            named("total").map(|n| ("total", n)).or(named("Cart").map(|n| ("Cart", n))).unwrap();
        let of = |text: &str| defs(path, text).remove(name).unwrap_or_default();
        let place = place(path, &all, at).unwrap();
        let (old, new) = (of(old), of(new));
        (place.fits(&old, &new), place.fits(&new, &old), place)
    }

    fn check(path: &str, old: &str, new: &str, cases: &[(&str, &str, &str)]) {
        for (code, was, now) in cases {
            let (a, b, place) = fits(path, code, old, new);
            assert_eq!(
                (one(a.clone()), one(b.clone())),
                (*was, *now),
                "{code}\n{a:?}\n{b:?}\n{place:?}"
            );
        }
    }

    #[test]
    fn a_result_in_rust() {
        let (old, new) = (
            "pub fn total(h: Option<i32>) -> Vec<String> {}",
            "pub fn total(h: Option<i32>) -> (Vec<String>, bool) {}",
        );
        check(
            "a.rs",
            old,
            new,
            &[
                // What happened here: `started_by` in running.rs, and its caller in client.rs.
                (
                    "let (shells, whole) = SHELLS.get_or_init(|| crate::running::total(claude));",
                    "no",
                    "yes",
                ),
                (
                    "env[\"shells\"] = json!(SHELLS.get_or_init(|| crate::running::total(claude)));",
                    "open",
                    "open",
                ),
                ("let (a, b) = total(c);", "no", "yes"),
                ("let (a, b): (X, bool) = total(c);", "no", "yes"),
                ("let (a, ..) = total(c);", "no", "yes"),
                ("let (a, b, c) = total(c);", "no", "no"),
                ("let a = total(c);", "open", "open"),
                ("total(c);", "yes", "yes"),
                ("let a = total(c).is_empty();", "open", "no"),
                ("let a = total(c).1;", "open", "yes"),
                ("let a = &total(c)[..];", "open", "no"),
                ("if let Some(x) = total(c) {}", "open", "open"),
                ("f(total)", "open", "open"),
                ("fn x() -> u8 { total(c) }", "open", "open"),
            ],
        );
        check(
            "a.rs",
            "fn total() -> Option<u8> {}",
            "fn total() -> Result<(u8, u8), E> {}",
            &[
                ("let (a, b) = total()?;", "no", "yes"),
                ("let a = total().is_some();", "open", "no"),
                ("let a = total().is_ok();", "no", "open"),
                ("let a = total().unwrap();", "open", "open"),
                ("let (a, b) = total();", "no", "no"),
            ],
        );
        check(
            "a.rs",
            "fn total() -> u8 {}",
            "async fn total() -> u8 {}",
            &[("let a = total().await;", "no", "open"), ("let a = total();", "open", "open")],
        );
    }

    #[test]
    fn arguments_in_rust() {
        check(
            "a.rs",
            "fn total(a: u8, b: &str) {}",
            "fn total(a: u8, b: &str, c: Cart) {}",
            &[
                ("total(1, \"a, b\");", "yes", "no"),
                ("total('a', ',',);", "yes", "no"),
                ("total(1, b, c);", "no", "yes"),
                ("x.map(|total| super::total(|a, b| a + b, 1, |c| c));", "no", "yes"),
                ("total(a::<B, C>(), d < e, f > g);", "open", "open"),
                ("total(a::<B, C>(), d);", "yes", "no"),
                ("total(1, format!(\"{a} {b}\", c));", "yes", "no"),
                ("total($a, $b)", "open", "open"),
                ("crate::shop::total(Cart { a, b }, [1, 2], (3, 4))", "no", "yes"),
            ],
        );
        // Another name for it is nobody's business, and neither is how it is laid out.
        check(
            "a.rs",
            "fn total(a: u8, b: Vec<(A, B)>) -> X { 1 }",
            "fn total(\n    first: u8, // the first\n    mut b: Vec<(A, B,)>,\n) -> X {\n    2\n}",
            &[("let x = total(1);", "yes", "yes")],
        );
        check(
            "a.rs",
            "fn total(a: u8, b: u8) {}",
            "fn total(b: u8, a: u8) {}",
            &[("total(1, 2);", "open", "open")],
        );
        check(
            "a.rs",
            "fn total(a: &str) {}",
            "fn total(a: String) {}",
            &[("total(a);", "open", "open"), ("total();", "no", "no")],
        );
        check(
            "a.rs",
            "fn total(a: u8) {}",
            "fn other() {}",
            &[("total(1);", "yes", "no"), ("use a::total;", "yes", "no")],
        );
        // One for each system.
        check(
            "a.rs",
            "#[cfg(unix)] fn total(a: u8) {} #[cfg(windows)] fn total(a: u8) {}",
            "#[cfg(unix)] fn total(a: u8, b: u8) {} #[cfg(windows)] fn total(a: u8) {}",
            &[("total(1);", "yes", "open"), ("total(1, 2);", "open", "yes")],
        );
    }

    #[test]
    fn fields_in_rust_and_go() {
        check(
            "a.rs",
            "struct Cart { a: u8 }",
            "struct Cart { a: u8, b: u8 }",
            &[
                ("let c = Cart { a: 1 };", "yes", "no"),
                ("let c = Cart { a, b: x::y(1, 2) };", "no", "yes"),
                ("let c = shop::Cart { a, ..d };", "yes", "yes"),
                ("let Cart { a, .. } = d;", "yes", "yes"),
                ("impl Cart { fn x() {} }", "yes", "yes"),
                ("fn x() -> Cart { a }", "yes", "yes"),
                ("fn x(c: Cart) {}", "yes", "yes"),
                ("impl X for Cart { }", "yes", "yes"),
            ],
        );
        check(
            "a.rs",
            "struct Cart(u8);",
            "struct Cart(u8, u8);",
            &[("let c = Cart(1);", "yes", "no")],
        );
        check(
            "a.go",
            "type Cart struct {\n\tA int\n}",
            "type Cart struct {\n\tA int\n\tB int\n}",
            &[
                ("c := shop.Cart{A: 1}", "yes", "yes"),
                ("c := &Cart{A: 1, B: 2}", "no", "yes"),
                ("c := Cart{1}", "open", "no"),
                ("func x() Cart {\n\treturn d\n}", "yes", "yes"),
                ("x := []Cart{{1}}", "yes", "yes"),
            ],
        );
    }

    #[test]
    fn calls_in_go() {
        check(
            "a.go",
            "func total(a int) int { return 1 }",
            "func total(a int) (int, error) { return 1, nil }",
            &[
                ("x, err := total(1)", "no", "yes"),
                ("if x, err := total(1); err != nil {\n}", "no", "yes"),
                ("x := total(1)", "open", "no"),
                ("return total(1)", "open", "open"),
                ("y := total(1) + 2", "open", "no"),
                ("f(total(1), 2)", "open", "no"),
                ("f(total(1))", "open", "open"),
                ("total(1)", "yes", "yes"),
                ("var x, err = total(1)", "no", "yes"),
                ("for i, x := range total(1) {\n}", "open", "open"),
                ("go total(1)", "open", "open"),
            ],
        );
        check(
            "a.go",
            "func total(a, b int) {}",
            "func total(a, b int, c ...string) {}",
            &[
                ("total(1, 2)", "yes", "yes"),
                ("shop.total(1, ',', c, d)", "no", "yes"),
                ("total(1, 2, c...)", "no", "yes"),
                ("total(f())", "open", "open"),
                ("total(1)", "no", "no"),
            ],
        );
    }

    #[test]
    fn calls_in_python() {
        check(
            "a.py",
            "def total(items): return 1",
            "def total(items, rate, *, round=False): return 1",
            &[
                ("total(x)", "yes", "no"),
                ("a = total(x, 0.2)", "no", "yes"),
                ("total(x, rate=2, round=True)", "no", "yes"),
                ("total(x, lambda a, b: a)", "no", "yes"),
                ("total(*x)", "open", "open"),
                ("total(**x)", "open", "open"),
                ("total(x, y, z)", "no", "no"),
                ("total(x for x in y)", "yes", "no"),
                ("map(total, x)", "open", "open"),
                ("@total\ndef x(): pass", "open", "open"),
            ],
        );
        check(
            "a.py",
            "def total(a, b=1): pass",
            "def total(a, b=1, c=2): pass",
            &[
                ("total(1)", "yes", "yes"),
                ("total(1, 2)", "yes", "yes"),
                ("total(1, c=2)", "no", "yes"),
            ],
        );
        check(
            "a.py",
            "def total(a): return a, 1",
            "def total(a): return a, 1, 2",
            &[
                ("x, y = total(1)", "yes", "no"),
                ("x, y, z = total(1)", "no", "yes"),
                ("x, *y = total(1)", "yes", "yes"),
                ("(x, y, z) = await total(1)", "no", "no"),
                ("x = total(1)[2]", "no", "yes"),
                ("x = total(1)", "open", "open"),
                ("for x, y in total(1): pass", "open", "open"),
            ],
        );
        // What is only known of one of them says nothing for certain.
        check(
            "a.py",
            "def total(a): return a",
            "def total(a): return a, 1",
            &[
                ("x, y = total(1)", "yes", "yes"),
                ("x, y, z = total(1)", "yes", "no"),
                ("x = total(1)", "yes", "open"),
            ],
        );
        // A body is nobody else's.
        check(
            "a.py",
            "def total(a):\n    return a + 1",
            "def total(a):\n    b = a\n    return b",
            &[("x, y = total(1, 2)", "yes", "yes")],
        );
        check(
            "a.py",
            "def total(a): return a",
            "def total(a: int) -> int: return a",
            &[("x = total(1)", "yes", "yes")],
        );
        check(
            "a.py",
            "def total(a, b): pass",
            "def total(amount, b): pass",
            &[
                ("total(1, 2)", "yes", "yes"),
                ("total(a=1, b=2)", "yes", "no"),
                ("total(amount=1, b=2)", "no", "yes"),
            ],
        );
        check(
            "a.py",
            "def total(a): pass",
            "@wraps(x)\ndef total(a): pass",
            &[("total(1)", "yes", "open")],
        );
        check(
            "a.py",
            "@dataclass\nclass Cart:\n    a: int",
            "@dataclass\nclass Cart:\n    a: int\n    b: int",
            &[
                ("Cart(1)", "yes", "no"),
                ("Cart(a=1, b=2)", "no", "yes"),
                ("x: Cart = y", "open", "open"),
            ],
        );
    }

    #[test]
    fn calls_in_typescript() {
        check(
            "a.ts",
            "export function total(items: Item[]): number {}",
            "export function total(items: Item[], rate: number, more?: X): number {}",
            &[
                ("const a = total(x);", "yes", "no"),
                ("const a = total(x, 2)", "no", "yes"),
                ("total(...x)", "open", "open"),
                ("total(new Map<A, B>(), 1)", "no", "yes"),
                ("total<A, B>(x, 1)", "no", "yes"),
                ("total((a, b) => a, 1)", "no", "yes"),
                ("x.map(total)", "open", "open"),
                ("shop?.total?.(x)", "yes", "no"),
                ("total(`a ${b}, c`, { d, e })", "no", "yes"),
            ],
        );
        check(
            "a.js",
            "export function total(items) {}",
            "export function total(items, rate) {}",
            &[("total(x)", "yes", "open"), ("total(x, 2)", "soft", "yes")],
        );
        check(
            "a.ts",
            "const total = ({ a, b }: { a: string; b?: string }) => 1",
            "const total = ({ a, c }: { a: string; c: string }) => 1",
            &[
                ("total({ a, b: 1 })", "yes", "no"),
                ("total({ a })", "yes", "no"),
                ("total({ a, 'c': 1 })", "no", "yes"),
                ("total({ ...a })", "yes", "yes"),
                ("total(x)", "open", "open"),
            ],
        );
        check(
            "a.ts",
            "const total = () => ({ a: 1 })",
            "const total = () => { return { a: 1, b: 2 } }",
            &[
                ("const { a, b: c } = total()", "no", "yes"),
                ("const { a } = total()", "yes", "yes"),
                ("const { a, ...b } = total()", "yes", "yes"),
                ("total().b", "no", "yes"),
                ("const [a] = total()", "no", "no"),
            ],
        );
        check(
            "a.ts",
            "function total(): A {}",
            "async function total(): Promise<A> {}",
            &[
                ("const a = await total();", "open", "open"),
                ("const a = total();", "open", "open"),
                ("const { a } = total();", "open", "no"),
                ("total().then(f)", "open", "yes"),
            ],
        );
        check(
            "a.ts",
            "function total(a: string) {}",
            "function total(a: string | number) {}",
            &[("total(x)", "open", "yes")],
        );
        check(
            "a.tsx",
            "type Props = { a: string };\nexport function Cart({ a }: Props) {}",
            "type Props = { a: string; b: string };\nexport function Cart({ a, b }: Props) {}",
            &[
                ("<p>It's <Cart a=\"1\" /></p>", "yes", "no"),
                ("<Cart a={x} b='1' key={1}></Cart>; ", "open", "open"),
                ("<Cart a={x} b='1' key={1} data-x=\"1\" />", "no", "yes"),
                ("<Cart a={x} {...y} />", "yes", "yes"),
            ],
        );
        check(
            "a.ts",
            "class Cart { constructor(a: string) {} }",
            "class Cart { constructor(a: string, b: number) {} }",
            &[
                ("new Cart(a)", "yes", "no"),
                ("new Cart(a, 1)", "no", "yes"),
                ("let x: Cart;", "open", "open"),
            ],
        );
        check(
            "a.ts",
            "interface Cart { a: string }",
            "interface Cart { a: string; b: string }",
            &[
                ("const c: Cart = { a };", "yes", "no"),
                ("const c: Cart = { a, b };", "no", "yes"),
                ("function f(a: Cart) {}", "yes", "yes"),
            ],
        );
    }

    /// Wherever a file is cut, its places can be read.
    #[test]
    fn half_of_a_place() {
        for (path, text) in [
            (
                "a.rs",
                "let (a, b): C = d.get_or_init(|| e::total::<F, G>(h, |i, j| k)?.await).unwrap(); Cart { a: 1, ..b }",
            ),
            ("a.go", "if a, b := c.total[D](e, f...)[0]; g != nil { return Cart{A: 1} }"),
            ("a.py", "(a, *b) = await (total(c, *d, e=1, **f))[0].g\nx = [total(lambda a: b)]"),
            (
                "a.tsx",
                "const { a, b: [c] = 1, ...d } = (await e?.total?.<F>({ g, ...h }, (i) => j)).k;\n<Cart a={1} b-c='d' {...e}>f</Cart>",
            ),
        ] {
            let cuts: Vec<usize> = (0..=text.len()).filter(|n| text.is_char_boundary(*n)).collect();
            for (n, &start) in cuts.iter().enumerate() {
                for &end in &cuts[n..] {
                    let all = tokens(path, &text[start..end]);
                    for at in (0..all.len()).filter(|&n| all[n].what == What::Name) {
                        place(path, &all, at);
                    }
                }
            }
        }
    }
}
