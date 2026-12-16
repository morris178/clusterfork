//! Which values the arms of a `match` in Rust take. An enum that gets a variant breaks each `match`
//! that names its variants and has no arm for the rest.

use crate::deep::code::{Token, What};
use crate::deep::defs::{Tokens, angle, close, is, name_at, pair, said, split};
use std::collections::BTreeSet;

/// Patterns in patterns are read so far down. Nobody writes more, but a damaged file may have it.
const DEEP: usize = 12;
/// So many places in the patterns of one `match` are compared with all its arms.
const PLACES: usize = 50;

/// What an arm takes, as far as that can be read.
#[derive(Debug)]
enum Pattern {
    /// Anything: `_`, `x`, and what `..` leaves out.
    Any,
    /// `Step::Name(a, b)`, by the token of its last name, and whether it has a path before that. A
    /// tuple has no name.
    Of {
        name: Option<(usize, bool)>,
        parts: Vec<(Part, Pattern)>,
        rest: bool,
    },
    Either(Vec<Pattern>),
    /// One value, such as a number.
    One,
    /// A macro, a list or something else that may take a lot.
    Open,
}

/// Where a pattern is in the one around it.
#[derive(Clone, Debug, PartialEq, Eq)]
enum Part {
    At(usize),
    /// After a `..` nobody knows which one it is.
    Late,
    Field(String),
}

/// The names around a pattern and its place in each, from outside.
type Way = Vec<(String, Part)>;

pub struct Match {
    /// The token `match`, and the one that closes it.
    pub at: usize,
    pub end: usize,
    /// Where its arms begin.
    start: usize,
    /// Each pattern, and whether it has no condition.
    arms: Vec<(Pattern, bool)>,
}

/// How the arms of a `match` take a variant that they don't name.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub enum Takes {
    No,
    /// Perhaps, or not each value of it.
    Some,
    All,
}

/// Where each bracket is closed.
fn closes(all: Tokens) -> Vec<usize> {
    let mut out = vec![all.len(); all.len()];
    let mut open = Vec::new();
    for (at, token) in all.iter().enumerate().filter(|(_, t)| t.what == What::Sign) {
        match token.text {
            "(" | "[" | "{" => open.push(at),
            ")" | "]" | "}" => {
                if let Some(start) = open.pop() {
                    out[start] = at;
                }
            }
            _ => {}
        }
    }
    out
}

fn opens(all: Tokens, at: usize) -> bool {
    ["(", "[", "{"].iter().any(|s| is(all, at, s))
}

/// Every `match` of a file that could be read to its end.
pub fn matches(all: Tokens) -> Vec<Match> {
    let closes = closes(all);
    let starts = (0..all.len()).filter(|&at| {
        // Not `r#match`, and not the name of something.
        all[at].is_name("match") && !(at > 0 && (is(all, at - 1, ".") || is(all, at - 1, "#")))
    });
    starts.filter_map(|at| read(all, &closes, at)).collect()
}

fn read(all: Tokens, closes: &[usize], at: usize) -> Option<Match> {
    let mut from = at + 1;
    loop {
        // What is looked at comes before the arms, and may have a block of its own.
        while !is(all, from, "{") {
            let token = all.get(from)?;
            if token.is_name("match") || [";", ",", ")", "]", "}"].iter().any(|s| token.is(s)) {
                return None;
            }
            from = if opens(all, from) { closes[from] + 1 } else { from + 1 };
        }
        let end = closes[from];
        if end >= all.len() {
            return None;
        }
        if let Some(arms) = arms(all, closes, from + 1, end) {
            return Some(Match { at, end, start: from, arms });
        }
        // `match if a { b } else { c } { … }`, `match unsafe { a }.b { … }`
        from = end + 1;
        if !["{", "."].iter().any(|s| is(all, from, s)) && name_at(all, from) != Some("else") {
            return None;
        }
    }
}

/// `None` if it isn't clear where an arm begins.
fn arms(all: Tokens, closes: &[usize], mut at: usize, end: usize) -> Option<Vec<(Pattern, bool)>> {
    let mut out = Vec::new();
    while at < end {
        while is(all, at, "#") && is(all, at + 1, "[") {
            at = closes[at + 1] + 1;
        }
        let (from, mut when) = (at, None);
        while !pair(all, at, "=>") {
            if at >= end || is(all, at, ",") || is(all, at, ";") {
                return None;
            }
            if when.is_none() && all[at].is_name("if") {
                when = Some(at);
            }
            at = if opens(all, at) { closes[at] + 1 } else { at + 1 };
        }
        let to = when.unwrap_or(at);
        out.push((pattern(all, from, to, 0), when.is_none()));
        at = after(all, closes, at + 2, end);
    }
    (!out.is_empty()).then_some(out)
}

/// Where the arm after this one begins, whose code starts at `at`.
fn after(all: Tokens, closes: &[usize], mut at: usize, end: usize) -> usize {
    let blocks = ["if", "match", "loop", "while", "for", "unsafe"];
    if is(all, at, "{") || name_at(all, at).is_some_and(|w| blocks.contains(&w)) {
        loop {
            while at < end && !is(all, at, "{") {
                at = if opens(all, at) { closes[at] + 1 } else { at + 1 };
            }
            at = closes.get(at).map_or(end, |n| n + 1);
            if name_at(all, at) != Some("else") {
                break;
            }
        }
        // `{ … }.len()` goes on, anything else is the next arm.
        if !is(all, at, ".") && !is(all, at, "?") {
            return at + usize::from(is(all, at, ","));
        }
    }
    let mut look = true;
    while at < end && !is(all, at, ",") {
        at = if opens(all, at) {
            closes[at] + 1
        } else if look && is(all, at, "<") && at > 0 && is(all, at - 1, ":") {
            // `list::<A, B>()`
            let end = angle(all, at);
            look = end.is_some();
            end.unwrap_or(at) + 1
        } else {
            at + 1
        };
    }
    at + 1
}

/// The places of `|` outside of brackets.
fn either(all: Tokens, from: usize, to: usize) -> Vec<(usize, usize)> {
    let (mut out, mut start, mut at) = (Vec::new(), from, from);
    while at < to {
        if is(all, at, "|") {
            out.push((start, at));
            start = at + 1;
        }
        at = if opens(all, at) { close(all, at) + 1 } else { at + 1 };
    }
    out.push((start, to));
    out.retain(|(a, b)| a < b);
    out
}

fn pattern(all: Tokens, mut from: usize, to: usize, deep: usize) -> Pattern {
    let to = to.min(all.len());
    if deep > DEEP {
        return Pattern::Open;
    }
    if let parts @ [_, _, ..] = &either(all, from, to)[..] {
        return Pattern::Either(parts.iter().map(|p| pattern(all, p.0, p.1, deep + 1)).collect());
    }
    let skip = |at: usize| {
        is(all, at, "&")
            || is(all, at, "|")
            || matches!(name_at(all, at), Some("ref" | "mut" | "box")) && at + 1 < to
    };
    while from < to && skip(from) {
        from += 1;
    }
    if from >= to {
        return Pattern::Open;
    }
    // `step @ Step::Name(..)`
    if name_at(all, from).is_some() && is(all, from + 1, "@") {
        return pattern(all, from + 2, to, deep + 1);
    }
    if is(all, from, "(") {
        let end = close(all, from);
        if end + 1 != to {
            return Pattern::Open;
        }
        let parts = split(all, from + 1, end);
        if let [one] = parts[..]
            && !is(all, end - 1, ",")
            && !is(all, one.0, ".")
        {
            return pattern(all, one.0, one.1, deep + 1);
        }
        return tuple(all, None, &parts, deep);
    }
    path(all, from, to, deep)
}

fn tuple(
    all: Tokens,
    name: Option<(usize, bool)>,
    parts: &[(usize, usize)],
    deep: usize,
) -> Pattern {
    let (mut out, mut rest) = (Vec::new(), false);
    for (n, &(a, b)) in parts.iter().enumerate() {
        if b == a + 2 && pair(all, a, "..") {
            rest = true;
            continue;
        }
        let part = if rest { Part::Late } else { Part::At(n) };
        out.push((part, pattern(all, a, b, deep + 1)));
    }
    Pattern::Of { name, parts: out, rest }
}

/// What begins with a name, or is a value.
fn path(all: Tokens, from: usize, to: usize, deep: usize) -> Pattern {
    let mut at = from + if pair(all, from, "::") { 2 } else { 0 };
    let Some(first) = name_at(all, at) else {
        return match all[from].what {
            What::Text | What::Number => Pattern::One,
            _ if is(all, from, "-") => Pattern::One,
            _ => Pattern::Open,
        };
    };
    let start = at;
    while pair(all, at + 1, "::") && name_at(all, at + 3).is_some() && at + 3 < to {
        at += 3;
    }
    let (next, name) = (at + 1, Some((at, at > start)));
    if next >= to {
        let is_value = first.starts_with(char::is_uppercase) || matches!(first, "true" | "false");
        return match at > start || is_value {
            true => Pattern::Of { name, parts: vec![], rest: false },
            false => Pattern::Any,
        };
    }
    if !opens(all, next) || close(all, next) + 1 != to {
        // `1..=9` is no variant, a macro may be anything.
        return if pair(all, next, "..") { Pattern::One } else { Pattern::Open };
    }
    let parts = split(all, next + 1, to - 1);
    if is(all, next, "(") {
        return tuple(all, name, &parts, deep);
    }
    if !is(all, next, "{") {
        return Pattern::Open;
    }
    let mut out = Vec::new();
    for (mut a, b) in parts {
        while matches!(name_at(all, a), Some("ref" | "mut")) && a + 1 < b {
            a += 1;
        }
        if let Some(field) = name_at(all, a) {
            let one = match is(all, a + 1, ":") && a + 2 < b {
                true => pattern(all, a + 2, b, deep + 1),
                false => Pattern::Any,
            };
            out.push((Part::Field(field.into()), one));
        }
    }
    Pattern::Of { name, parts: out, rest: true }
}

impl Pattern {
    fn takes_all(&self) -> bool {
        match self {
            Pattern::Any => true,
            Pattern::Either(all) => all.iter().any(Pattern::takes_all),
            Pattern::Of { name: None, parts, .. } => parts.iter().all(|p| p.1.takes_all()),
            _ => false,
        }
    }

    /// Goes through all names in it, with the way to each.
    fn each(&self, all: Tokens, way: &mut Way, what: &mut dyn FnMut(&Way, usize, bool)) {
        match self {
            Pattern::Either(some) => some.iter().for_each(|p| p.each(all, way, what)),
            Pattern::Of { name, parts, .. } => {
                if let Some((at, by_path)) = *name {
                    what(way, at, by_path);
                }
                for (part, pattern) in parts.iter().filter(|p| p.0 != Part::Late) {
                    way.push((called(all, *name), part.clone()));
                    pattern.each(all, way, what);
                    way.pop();
                }
            }
            _ => {}
        }
    }

    /// How it takes a value that has the new variant at the end of the way.
    fn takes(&self, all: Tokens, way: &[(String, Part)], new: &str) -> Takes {
        match self {
            Pattern::Any => Takes::All,
            Pattern::Open => Takes::Some,
            Pattern::One => Takes::No,
            Pattern::Either(some) => {
                some.iter().map(|p| p.takes(all, way, new)).max().unwrap_or(Takes::No)
            }
            Pattern::Of { name, parts, rest } => {
                let Some(((of, part), way)) = way.split_first() else {
                    return match called(all, *name) == new {
                        true => Takes::All,
                        false => Takes::No,
                    };
                };
                if called(all, *name) != *of {
                    return Takes::No;
                }
                let here = match parts.iter().find(|p| p.0 == *part) {
                    Some((_, pattern)) => pattern.takes(all, way, new),
                    None if *rest && parts.iter().any(|p| p.0 == Part::Late) => Takes::Some,
                    None if *rest => Takes::All,
                    None => Takes::Some,
                };
                let others = parts.iter().filter(|p| p.0 != *part).all(|p| p.1.takes_all());
                if others { here } else { here.min(Takes::Some) }
            }
        }
    }
}

fn called(all: Tokens, name: Option<(usize, bool)>) -> String {
    name.and_then(|(at, _)| name_at(all, at)).unwrap_or_default().into()
}

/// A place in the patterns of a `match` where variants of one enum stand.
pub struct Spot {
    way: Way,
    /// Those that are named there by an arm without a condition.
    pub named: BTreeSet<String>,
}

impl Match {
    /// Where its arms name variants of an enum. `is_one` says that of the token with the name of
    /// a variant, and is told whether there is a path before it.
    pub fn spots(&self, all: Tokens, is_one: &dyn Fn(usize, bool) -> bool) -> Vec<Spot> {
        let mut out: Vec<Spot> = Vec::new();
        for (pattern, always) in &self.arms {
            pattern.each(all, &mut vec![], &mut |way, at, by_path| {
                if !is_one(at, by_path) {
                    return;
                }
                let n = out.iter().position(|s| s.way == *way).unwrap_or(out.len());
                if n == PLACES {
                    return;
                }
                if n == out.len() {
                    out.push(Spot { way: way.clone(), named: BTreeSet::new() });
                }
                if *always {
                    out[n].named.insert(all[at].text.into());
                }
            });
        }
        out
    }

    /// How its arms take a variant there. An arm with a condition never counts for the compiler.
    pub fn takes(&self, all: Tokens, spot: &Spot, new: &str) -> Takes {
        let always = self.arms.iter().filter(|a| a.1);
        always.map(|a| a.0.takes(all, &spot.way, new)).max().unwrap_or(Takes::No)
    }

    /// The same for a `match` that only has other names for what it takes out, or other code.
    pub fn said(&self, all: Tokens, spot: &Spot) -> String {
        let names: Vec<&str> = spot.named.iter().map(|n| &n[..]).collect();
        format!("{} {}", said(all, self.at, self.start), names.join(" "))
    }
}

/// Whether a name is in the `use` of what comes before: `use Step::*`, `use Step::{Name, File}`.
pub fn used_from(all: Tokens, at: usize, name: &str) -> bool {
    let Some(next) = all.get(at + 3).filter(|_| pair(all, at + 1, "::")) else { return false };
    let is_it = |t: &Token| t.is("*") || t.is_name(name);
    if !next.is("{") {
        return is_it(next);
    }
    all[at + 3..close(all, at + 3).min(all.len())].iter().any(is_it)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::deep::code::tokens;

    /// How each `match` takes a `New` where its arms name something of `Step`.
    fn takes(text: &str) -> Vec<Takes> {
        let all = tokens("a.rs", text);
        let is_one =
            |at: usize, by_path: bool| by_path && name_at(&all, at.wrapping_sub(3)) == Some("Step");
        let mut out = Vec::new();
        for one in matches(&all) {
            let spots = one.spots(&all, &is_one);
            out.extend(spots.iter().map(|s| one.takes(&all, s, "New")));
        }
        out
    }

    #[test]
    fn what_arms_take() {
        use Takes::{All, No, Some};
        let cases = [
            ("match s { Step::A => 1, Step::B(x) => 2 }", No),
            ("match s { Step::A => 1, _ => 2 }", All),
            ("match s { Step::A => 1, other => 2 }", All),
            ("match s { Step::A => 1, ref mut other => 2 }", All),
            ("match s { Step::A => 1, other @ (Step::B | Step::New) => 2 }", All),
            ("match s { Step::A => 1, other @ Step::B => 2 }", No),
            ("match s { Step::A => 1, _ if late => 2, Step::B => 3 }", No),
            ("match s { Step::A | Step::B => 1 }", No),
            ("match s { | &Step::A => 1, | &Step::B { x: 1, .. } => 1 }", No),
            ("match s { Step::A => 1, MAX => 2 }", No),
            ("match s { Step::A => 1, any!() => 2 }", Some),
            // Around it is something else.
            ("match s { Some(Step::A) => 1, Some(Step::B) => 2, None => 3 }", No),
            ("match s { Some(Step::A) => 1, Some(_) => 2, None => 3 }", All),
            ("match s { Some(Step::A) => 1, Some(Step::B) => 2, _ => 3 }", All),
            ("match s { (Step::A, _) => 1, (Step::B, x) => 2 }", No),
            ("match s { (Step::A, _) => 1, (_, 1) => 2, (Step::B, _) => 3 }", Some),
            ("match s { (Step::A, 1) => 1, (.., 2) => 2, (Step::B, _) => 3 }", Some),
            ("match s { (Step::A, 1) => 1, (..) => 2 }", All),
            ("match s { Use { step: Step::A, .. } => 1, Use { at, .. } => 2 }", All),
            ("match s { Use { step: Step::A, .. } => 1, Use { step: Step::B, at } => 2 }", No),
            // Code that looks like arms, or hides where one ends.
            ("match s { Step::A => { x } Step::B => if a { b } else { c } Step::C => 1 }", No),
            ("match s { Step::A => match x { _ => 1 }, Step::B => list::<A, B>(), }", No),
            ("match s { Step::A => { x }.len(), _ => |a| a }", All),
            ("match if a { b } else { c } { Step::A => 1, Step::B => 2 }", No),
            ("match unsafe { a }.b { Step::A => 1, _ => 2 }", All),
            ("match s { #[cfg(test)] Step::A => 1, #[x] _ => 2 }", All),
        ];
        for (text, want) in cases {
            let found = takes(&format!("fn a() {{ {text} }}"));
            assert_eq!(found.last(), Option::Some(&want), "{text}: {found:?}");
        }
    }

    #[test]
    fn what_has_no_arms() {
        for text in [
            "matches!(s, Step::A | Step::B)",
            "if let Step::A = s { }",
            "let Step::A = s else { return };",
            "while let Some(Step::A) = s { }",
            "s.r#match { Step::A }",
            // Not clear, so nothing is said.
            "match s { Step::A => |a, b| a, Step::B => 1 }",
        ] {
            assert_eq!(takes(text), vec![], "{text}");
        }
    }

    /// Nothing that is typed may end the daemon, or keep it.
    #[test]
    fn half_of_it() {
        let text = "match if a { b } else { c } { #[x] Step::A { b: ref c, .. } | (1..=2, ..) if d => match e { _ => {}.f() }, Some(g @ &[Step::B, ..]) => a::<B, C>(), 'x' => 1 }";
        let cuts: Vec<usize> = (0..=text.len()).collect();
        for &start in &cuts {
            for &end in &cuts[start..] {
                takes(&text[start..end]);
            }
        }
        for part in ["(", "match a {", "match ", "Some(", "a | ", "::<", "{ a => ", "match {"] {
            takes(&format!("match a {{ {} => 1 }}", part.repeat(20_000)));
            takes(&format!("match a {{ {}", part.repeat(20_000)));
        }
        let deep = format!("{}Step::A{}", "(".repeat(20_000), ",)".repeat(20_000));
        takes(&format!("match a {{ {deep} => 1 }}"));
    }
}
