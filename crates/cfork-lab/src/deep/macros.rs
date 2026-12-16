//! What `macro_rules!` writes where it is called, so that the names it makes can be found.

use crate::deep::code::{Token, What, tokens};
use std::collections::HashMap;

/// In what a macro writes there are no more tokens than this.
const MOST: usize = 20_000;

/// A token that needs no file.
#[derive(Clone, Debug, PartialEq)]
pub struct Own {
    what: What,
    text: String,
    close: bool,
}

#[derive(Debug)]
pub struct Macro {
    /// What each rule takes, and what it writes.
    rules: Vec<(Vec<Own>, Vec<Own>)>,
}

#[derive(Debug)]
pub struct Expanded(Vec<Own>);

/// What stands for a name of a rule: some tokens, or several times some.
#[derive(Clone, Debug)]
enum Taken {
    One(Vec<Own>),
    Many(Vec<HashMap<String, Taken>>),
}

type Names = HashMap<String, Taken>;

fn own(all: &[Token]) -> Vec<Own> {
    let one = |t: &Token| Own { what: t.what, text: t.text.into(), close: t.close };
    all.iter().map(one).collect()
}

impl Own {
    fn is(&self, sign: &str) -> bool {
        self.what == What::Sign && self.text == sign
    }
}

fn opens(token: &Own) -> Option<&'static str> {
    if token.what != What::Sign {
        return None;
    }
    Some(match &token.text[..] {
        "(" => ")",
        "[" => "]",
        "{" => "}",
        _ => return None,
    })
}

/// The bracket that closes the one at a place.
fn close(all: &[Own], open: usize) -> Option<usize> {
    let mut depth = 0;
    for (at, token) in all.iter().enumerate().skip(open) {
        if opens(token).is_some() {
            depth += 1;
        } else if [")", "]", "}"].iter().any(|s| token.is(s)) {
            depth -= 1;
            if depth == 0 {
                return Some(at);
            }
        }
    }
    None
}

/// The macros that a file defines.
pub fn macros(path: &str, text: &str) -> HashMap<String, Macro> {
    let mut out = HashMap::new();
    if !text.contains("macro_rules!") {
        return out;
    }
    let all = own(&tokens(path, text));
    for at in 0..all.len() {
        let is = |n: usize, text: &str| all.get(n).is_some_and(|t| t.text == text);
        if !is(at, "macro_rules") || !is(at + 1, "!") {
            continue;
        }
        let (Some(name), Some(end)) = (all.get(at + 2), close(&all, at + 3)) else { continue };
        let (mut rules, mut next) = (Vec::new(), at + 4);
        while next < end {
            let Some(left) = close(&all, next).filter(|n| *n < end) else { break };
            let Some(right) = close(&all, left + 3).filter(|n| *n < end) else { break };
            rules.push((all[next + 1..left].to_vec(), all[left + 4..right].to_vec()));
            next = right + 1;
            next += usize::from(is(next, ";"));
        }
        out.insert(name.text.clone(), Macro { rules });
    }
    out
}

impl Macro {
    /// What it writes for this, if one of its rules takes it.
    pub fn expand(&self, given: &[Token]) -> Option<Expanded> {
        let given = own(given);
        self.rules.iter().find_map(|(takes, writes)| {
            let mut names = Names::new();
            let mut tries = MOST;
            let end = take(takes, &given, 0, &mut names, &mut tries, 0)?;
            if end < given.len() {
                return None;
            }
            let mut out = Vec::new();
            write(writes, &names, &mut out, 0);
            Some(Expanded(out))
        })
    }
}

impl Expanded {
    /// All as if it were in one line.
    pub fn tokens(&self, line: usize) -> Vec<Token<'_>> {
        let one = |t: &Own| (t.what, t.close, line);
        self.0
            .iter()
            .map(|t| {
                let (what, close, line) = one(t);
                Token { what, text: &t.text, line, close }
            })
            .collect()
    }
}

/// `$( … ) , *`: where the bracket closes, what is between two of them, how often, and where it
/// goes on.
fn repeated(all: &[Own], at: usize) -> Option<(usize, Option<&Own>, char, usize)> {
    let end = close(all, at + 1)?;
    let often = |n: usize| {
        let token = all.get(n).filter(|t| t.what == What::Sign)?;
        token.text.chars().next().filter(|c| matches!(c, '*' | '+' | '?'))
    };
    if let Some(sign) = often(end + 1) {
        return Some((end, None, sign, end + 2));
    }
    Some((end, all.get(end + 1), often(end + 2)?, end + 3))
}

/// Takes tokens as a rule says, from a place on, and says where it got to.
fn take(
    rule: &[Own],
    given: &[Own],
    from: usize,
    names: &mut Names,
    tries: &mut usize,
    deep: usize,
) -> Option<usize> {
    let (mut at, mut to) = (0, from);
    while at < rule.len() {
        *tries = tries.checked_sub(1)?;
        if deep > 20 {
            return None;
        }
        if !rule[at].is("$") {
            let same = given.get(to)?;
            if same.what != rule[at].what || same.text != rule[at].text {
                return None;
            }
            (at, to) = (at + 1, to + 1);
            continue;
        }
        if rule.get(at + 1)?.is("(") {
            let (end, between, often, next) = repeated(rule, at)?;
            let mut all = Vec::new();
            loop {
                let mut start = to;
                if !all.is_empty()
                    && let Some(between) = between
                {
                    if given.get(to).is_none_or(|t| t.text != between.text) {
                        break;
                    }
                    start += 1;
                }
                let mut inner = Names::new();
                match take(&rule[at + 2..end], given, start, &mut inner, tries, deep + 1) {
                    Some(over) if over > start => {
                        all.push(inner);
                        to = over;
                    }
                    _ => break,
                }
                if often == '?' {
                    break;
                }
            }
            if often == '+' && all.is_empty() {
                return None;
            }
            for name in inside(&rule[at + 2..end]) {
                names.insert(name, Taken::Many(all.clone()));
            }
            at = next;
            continue;
        }
        let name = rule[at + 1].text.clone();
        let kind = &rule.get(at + 3)?.text;
        let over = part(kind, given, to)?;
        names.insert(name, Taken::One(given[to..over].to_vec()));
        (at, to) = (at + 4, over);
    }
    Some(to)
}

/// The names that a part of a rule takes.
fn inside(rule: &[Own]) -> Vec<String> {
    let is_name = |w: &[Own]| w[0].is("$") && w[1].what == What::Name && w[2].is(":");
    rule.windows(3).filter(|w| is_name(w)).map(|w| w[1].text.clone()).collect()
}

/// Where something of a kind ends that begins here: `$x:ty`.
fn part(kind: &str, given: &[Own], from: usize) -> Option<usize> {
    let first = given.get(from)?;
    let ends = |signs: &[&str]| {
        let (mut at, mut angles) = (from, 0);
        while let Some(token) = given.get(at) {
            if angles == 0 && signs.iter().any(|s| token.is(s)) {
                break;
            }
            if token.is("<") {
                angles += 1;
            } else if token.is(">") && angles > 0 && !(at > 0 && given[at - 1].is("-")) {
                angles -= 1;
            }
            at = if opens(token).is_some() { close(given, at)? + 1 } else { at + 1 };
        }
        (at > from).then_some(at)
    };
    match kind {
        "ident" => (first.what == What::Name).then_some(from + 1),
        "tt" => Some(if opens(first).is_some() { close(given, from)? + 1 } else { from + 1 }),
        "literal" => {
            let at = from + usize::from(first.is("-"));
            let what = given.get(at)?.what;
            if what == What::Start {
                let end = given[at..].iter().position(|t| t.what == What::End)?;
                return Some(at + end + 1);
            }
            matches!(what, What::Text | What::Number).then_some(at + 1)
        }
        // It has no token of its own.
        "lifetime" => Some(from),
        "block" => first.is("{").then(|| close(given, from)).flatten().map(|n| n + 1),
        "vis" => {
            if first.text != "pub" {
                return Some(from);
            }
            let open = given.get(from + 1).is_some_and(|t| t.is("("));
            let of_crate = given
                .get(from + 2)
                .is_some_and(|t| matches!(&t.text[..], "crate" | "super" | "self" | "in"));
            Some(if open && of_crate { close(given, from + 1)? + 1 } else { from + 1 })
        }
        "ty" | "path" => ends(&[",", ";", "=", "{", ")", "]", "}", "|"]).map(|end| {
            // `$a:ty => …` and `$a:ty where`
            let word = |t: &Own| matches!(&t.text[..], "where" | "as") && t.what == What::Name;
            given[from..end].iter().position(word).map_or(end, |n| from + n)
        }),
        "meta" => ends(&[",", "]"]),
        "expr" | "pat" | "pat_param" => {
            let mut at = from;
            while let Some(token) = given.get(at) {
                let arrow = token.is("=") && given.get(at + 1).is_some_and(|t| t.is(">"));
                if token.is(",") || token.is(";") || arrow {
                    break;
                }
                at = if opens(token).is_some() { close(given, at)? + 1 } else { at + 1 };
            }
            (at > from).then_some(at)
        }
        "stmt" => ends(&[";"]),
        "item" => {
            let mut at = from;
            while let Some(token) = given.get(at) {
                if token.is(";") {
                    return Some(at + 1);
                }
                if token.is("{") {
                    return Some(close(given, at)? + 1);
                }
                at = if opens(token).is_some() { close(given, at)? + 1 } else { at + 1 };
            }
            None
        }
        _ => None,
    }
}

fn write(rule: &[Own], names: &Names, out: &mut Vec<Own>, deep: usize) {
    let mut at = 0;
    while at < rule.len() && out.len() < MOST && deep < 20 {
        if !rule[at].is("$") {
            out.push(rule[at].clone());
            at += 1;
            continue;
        }
        let Some(next) = rule.get(at + 1) else { break };
        if next.is("(") {
            let Some((end, between, _, over)) = repeated(rule, at) else { break };
            let body = &rule[at + 2..end];
            // As often as the names in there were given.
            let used = body.windows(2).filter(|w| w[0].is("$")).map(|w| &w[1].text);
            let many = used.filter_map(|n| match names.get(n) {
                Some(Taken::Many(all)) => Some(all),
                _ => None,
            });
            let many: Vec<&Vec<Names>> = many.collect();
            let count = many.iter().map(|m| m.len()).max().unwrap_or(0);
            for n in 0..count {
                if n > 0 {
                    out.extend(between.cloned());
                }
                let mut inner = names.clone();
                for all in &many {
                    inner.extend(all.get(n).cloned().unwrap_or_default());
                }
                write(body, &inner, out, deep + 1);
            }
            at = over;
            continue;
        }
        match names.get(&next.text) {
            Some(Taken::One(all)) => out.extend(all.iter().cloned()),
            Some(Taken::Many(_)) => {}
            // `$crate::shop`
            None => out.push(Own { close: false, ..next.clone() }),
        }
        at += 2;
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn written(text: &str, call: &str) -> Option<String> {
        let all = macros("a.rs", text);
        let made = all["make"].expand(&tokens("a.rs", call))?;
        Some(made.0.iter().map(|t| &t.text[..]).collect::<Vec<_>>().join(" "))
    }

    #[test]
    fn what_a_macro_writes() {
        let text = "macro_rules! make {\n    ($a:ident) => { fn $a() -> $crate::B { 1 } };\n    \
            ($($(#[$m:meta])* $v:vis $a:ident: $t:ty = $e:expr),+ $(,)?) => { $($v fn $a(self) -> $t { $e })* };\n    \
            (@x $($b:tt)*) => { $($b)* };\n}";
        assert_eq!(written(text, "b").unwrap(), "fn b ( ) - > crate : : B { 1 }");
        assert_eq!(
            written(text, "#[c(d)] pub(crate) e: Vec<u8, F> = g(1, 2), h: &[i] = 2,").unwrap(),
            "pub ( crate ) fn e ( self ) - > Vec < u8 , F > { g ( 1 , 2 ) } fn h ( self ) - > & [ i ] { 2 }"
        );
        assert_eq!(written(text, "@x struct A;").unwrap(), "struct A ;");
        assert_eq!(written(text, "1 2"), None);
    }

    /// A macro with half of its rules, and calls of it that end anywhere.
    #[test]
    fn half_a_macro() {
        let text = "macro_rules! make { ($($a:ident $(= $b:expr)?),* ; $c:item $d:block) => { $($a $(= $b)?),* $c $d $(é }; }";
        let call = "a = \"é{b}\", c = (d); fn e() { f } { g }";
        for end in (0..=text.len()).filter(|n| text.is_char_boundary(*n)) {
            let all = macros("a.rs", &text[..end]);
            for over in (0..=call.len()).filter(|n| call.is_char_boundary(*n)) {
                all.values().for_each(|m| _ = m.expand(&tokens("a.rs", &call[..over])));
            }
        }
    }
}
