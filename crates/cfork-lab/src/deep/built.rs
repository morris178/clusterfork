//! Imports whose path is put together while the program runs: `import("./pages/" + name)`. What
//! is fixed of it is read here. If that is all of it, it is an import like any other. If it names
//! a folder, every file in there that fits may be meant, and nobody can say which.

use crate::deep::code::{Kind, Token, What};

/// A path with a `*` for what nobody knows of it.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Built {
    pub path: String,
    /// The first and the last one.
    pub lines: (usize, usize),
    /// Written with `*` and `**` in the code, as for `import.meta.glob`.
    pub is_glob: bool,
}

type Tokens<'t, 'a> = &'t [Token<'a>];

/// What stands for the directory of a crate.
pub const CRATE: &str = "$crate";

/// No path is made of more tokens than this.
const MOST: usize = 200;

fn is(all: Tokens, at: usize, sign: &str) -> bool {
    all.get(at).is_some_and(|t| t.is(sign))
}

fn is_name(all: Tokens, at: usize, names: &[&str]) -> bool {
    all.get(at).is_some_and(|t| t.what == What::Name && names.contains(&t.text))
}

/// The bracket that closes the one at a place.
pub fn close(all: Tokens, open: usize) -> Option<usize> {
    let mut depth = 0;
    for (at, token) in all.iter().enumerate().skip(open).take(MOST) {
        if ["(", "[", "{"].iter().any(|s| token.is(s)) {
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

/// The parts between two places that are parted by a sign, which is not in a bracket.
fn split<'t, 'a>(all: Tokens<'t, 'a>, sign: &str) -> Vec<Tokens<'t, 'a>> {
    let (mut out, mut from, mut depth) = (Vec::new(), 0, 0);
    for (at, token) in all.iter().enumerate() {
        if ["(", "[", "{"].iter().any(|s| token.is(s)) {
            depth += 1;
        } else if [")", "]", "}"].iter().any(|s| token.is(s)) {
            depth -= 1;
        } else if depth == 0 && token.is(sign) {
            out.push(&all[from..at]);
            from = at + 1;
        }
    }
    out.push(&all[from..]);
    out.retain(|p| !p.is_empty());
    out
}

/// The first thing that a call gets, from its bracket on, and where the call is over.
pub fn first<'t, 'a>(all: Tokens<'t, 'a>, open: usize) -> Option<(Tokens<'t, 'a>, usize)> {
    let end = close(all, open).filter(|_| is(all, open, "("))?;
    Some((*split(&all[open + 1..end], ",").first()?, end))
}

/// What is fixed of a path, with a `*` for the rest.
pub fn path(kind: Kind, all: Tokens) -> String {
    let parts = split(all, "+");
    let mut out = String::new();
    for part in parts {
        let more = piece(kind, part);
        if !(more == "*" && out.ends_with('*')) {
            out.push_str(&more);
        }
    }
    out
}

fn piece(kind: Kind, all: Tokens) -> String {
    let unknown = || "*".to_string();
    match all {
        [one] if one.what == What::Text => return one.text.into(),
        [one] if one.is_name("__dirname") => return ".".into(),
        // "a/{}.b" with what is filled in.
        [one, rest @ ..] if one.what == What::Text && kind == Kind::Python => {
            let fills = is(rest, 0, "%") || is(rest, 0, ".") && is_name(rest, 1, &["format"]);
            return if fills { filled(one.text) } else { unknown() };
        }
        [first, .., last] if first.what == What::Start && last.what == What::End => {
            return format!("{}*{}", first.text, last.text);
        }
        _ => {}
    }
    let Some(open) = all.iter().position(|t| t.is("(")) else { return unknown() };
    if close(all, open) != Some(all.len() - 1) {
        return unknown();
    }
    let inside = &all[open + 1..all.len() - 1];
    let each = || split(inside, ",").into_iter().map(|p| path(kind, p));
    match kind {
        // `path.join(__dirname, "a")`
        Kind::Js if open > 0 && is_name(all, open - 1, &["join", "resolve"]) => {
            let all: Vec<String> = each().collect();
            all.join("/").replace("//", "/")
        }
        Kind::Rust if open == 2 && is_name(all, 0, &["concat"]) => each().collect(),
        Kind::Rust if open == 2 && is_name(all, 0, &["env"]) => match inside {
            [of] if of.text == "CARGO_MANIFEST_DIR" => CRATE.into(),
            _ => unknown(),
        },
        _ => unknown(),
    }
}

/// `shop.%s` and `shop.{}`
fn filled(text: &str) -> String {
    let mut out = String::new();
    let mut rest = text;
    while let Some(at) = rest.find(['%', '{']) {
        out.push_str(&rest[..at]);
        let after = &rest[at + 1..];
        let len = match rest.as_bytes()[at] {
            b'{' => after.find('}').map_or(after.len(), |n| n + 1),
            _ => after.chars().next().map_or(0, char::len_utf8),
        };
        out.push('*');
        rest = &after[len..];
    }
    out + rest
}

/// The folder that is fixed of a path with a `*`, and what comes after it. Only one that has a
/// name of its own: `"./" + name` could be anything that is near.
pub fn folder(kind: Kind, path: &str) -> Option<(String, String)> {
    let sign = if kind == Kind::Python { '.' } else { '/' };
    let fixed = path.split('*').next().unwrap_or(path);
    let (folder, _) = fixed.rsplit_once(sign)?;
    let named = folder.split(sign).any(|p| !matches!(p, "" | "." | ".."));
    let rest = path[folder.len() + 1..].to_string();
    named.then(|| (folder.to_string(), rest))
}

/// What Go puts into the program: `//go:embed page.html parts/*.html`.
pub fn embedded(text: &str) -> Vec<(String, usize)> {
    let mut out = Vec::new();
    for (line, text) in text.lines().enumerate() {
        let Some(all) = text.strip_prefix("//go:embed ") else { continue };
        let all = all.split_whitespace().map(|p| p.trim_matches(['"', '`']));
        out.extend(all.map(|p| (p.strip_prefix("all:").unwrap_or(p).to_string(), line)));
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::deep::code::{kind, tokens};

    #[test]
    fn what_is_fixed_of_a_path() {
        let of = |file: &str, text: &str| path(kind(file).unwrap(), &tokens(file, text));
        for (file, text, want) in [
            ("a.ts", "'./a' + '/b'", "./a/b"),
            ("a.ts", "`./a/${b}/c/${d}.ts`", "./a/*.ts"),
            ("a.ts", "'./a/' + b + c", "./a/*"),
            ("a.ts", "path.join(__dirname, 'a', b)", "./a/*"),
            ("a.ts", "__dirname + '/a.js'", "./a.js"),
            ("a.ts", "a(b)", "*"),
            ("a.ts", "a('b')", "*"),
            ("a.py", "f'a.{b}.c'", "a.*.c"),
            ("a.py", "'a.%s' % b", "a.*"),
            ("a.py", "'a.{}.c'.format(b)", "a.*.c"),
            ("a.py", "'a.' + b", "a.*"),
            ("a.rs", "concat!(\"a/\", \"b.rs\")", "a/b.rs"),
            ("a.rs", "concat!(env!(\"CARGO_MANIFEST_DIR\"), \"/b.rs\")", "$crate/b.rs"),
            ("a.rs", "concat!(env!(\"OUT_DIR\"), \"/b.rs\")", "*/b.rs"),
        ] {
            assert_eq!(of(file, text), want, "{text}");
        }
        let folder = |kind, path| folder(kind, path).map(|(a, b)| format!("{a} {b}"));
        assert_eq!(folder(Kind::Js, "./a/b-*.ts").as_deref(), Some("./a b-*.ts"));
        assert_eq!(folder(Kind::Js, "@/a/*").as_deref(), Some("@/a *"));
        assert_eq!(folder(Kind::Js, "../*.ts"), None);
        assert_eq!(folder(Kind::Js, "*/a"), None);
        assert_eq!(folder(Kind::Python, "a.b.*").as_deref(), Some("a.b *"));
        assert_eq!(folder(Kind::Python, ".*"), None);
        assert_eq!(
            embedded("//go:embed a.txt all:b \"c/*\"\nvar d string\n// go:embed e\n"),
            [("a.txt".into(), 0), ("b".into(), 0), ("c/*".into(), 0)]
        );
    }
}
