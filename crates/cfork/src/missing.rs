//! What a compiler or a program did not find, and whether it is in others' work that was left out.
//! Nothing is run again by itself: a command may do more than look.

use crate::code::kind;
use crate::core::Core;
use crate::follow::Step;
use crate::found::{Have, Hit, Theirs, module};
use crate::uses::asked;
use crate::util;
use cfork_core::{At, Id, View};
use serde::{Deserialize, Serialize};
use std::collections::{BTreeMap, BTreeSet};

/// A name that is missing, or a module if it is one.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct Missing {
    pub name: String,
    /// What it should be in, if that is said.
    pub from: String,
    pub place: Option<(String, usize)>,
}

/// So many are looked up.
const MOST: usize = 20;

/// How it is said. `{}` is anything.
const SAID: &[&str] = &[
    // rustc
    "cannot find {} `{name}` in {} `{from}`",
    "cannot find {} `{name}`",
    "unresolved import `{name}`",
    "unresolved module or unlinked crate `{name}`",
    "undeclared crate or module `{name}`",
    "undeclared type `{name}`",
    "could not find `{name}` in `{from}`",
    "file not found for module `{name}`",
    "no method named `{name}` found",
    "no function or associated item named `{name}` found",
    "no associated function or constant named `{name}` found",
    "no variant or associated item named `{name}` found",
    "no associated item named `{name}` found",
    "no variant named `{name}` found",
    "no field `{name}` on type",
    "has no field named `{name}`",
    "couldn't read `{name}`",
    // TypeScript
    "Cannot find name '{name}'",
    "Module '\"{from}\"' has no exported member '{name}'",
    "has no exported member named '{name}'",
    "has no exported member '{name}'",
    "Property '{name}' does not exist on type",
    "and '{name}' does not exist in type",
    // Node, bundlers, ESLint
    "module '{from}' does not provide an export named '{name}'",
    "ReferenceError: {name} is not defined",
    "TypeError: {name} is not a function",
    "TypeError: {name} is not a constructor",
    "Cannot find module '{name}'",
    "Could not resolve \"{name}\"",
    "Can't resolve '{name}'",
    "Failed to resolve import \"{name}\"",
    "No matching export in \"{from}\" for import \"{name}\"",
    "\"{name}\" is not exported by \"{from}\"",
    "export '{name}' {} was not found in '{from}'",
    "Export named '{name}' not found in module '{from}'",
    "Export {name} doesn't exist in target module",
    // Python and what checks it
    "cannot import name '{name}' from '{from}'",
    "No module named '{name}'",
    "module '{from}' has no attribute '{name}'",
    "object has no attribute '{name}'",
    "Module \"{from}\" has no attribute \"{name}\"",
    "\" has no attribute \"{name}\"",
    "stub for module named \"{name}\"",
    "Name \"{name}\" is not defined",
    "name '{name}' is not defined",
    "'{name}' is not defined",
    "\"{name}\" is not defined",
    "Undefined name `{name}`",
    "\"{name}\" is unknown import symbol",
    "Import \"{name}\" could not be resolved",
    "Cannot access attribute \"{name}\" for class",
    // Go
    "undefined: {name}",
    "undeclared name: {name}",
    "unknown field {name} in struct literal",
    "missing method {name}",
    "package {name} is not in std",
    "no required module provides package {name}",
    "cannot find module providing package {name}",
];

/// What a pattern of `SAID` finds in a line: the name and what it should be in.
fn find<'a>(said: &str, line: &'a str) -> Option<(&'a str, &'a str)> {
    let (first, mut rest) = said.split_once('{')?;
    let mut line = &line[line.find(first)? + first.len()..];
    let (mut name, mut from) = ("", "");
    while let Some((hole, after)) = rest.split_once('}') {
        let (until, next) = after.split_once('{').unwrap_or((after, ""));
        let end = if until.is_empty() {
            line.find(|c: char| c.is_whitespace() || ",;:)(".contains(c)).unwrap_or(line.len())
        } else {
            line.find(until)?
        };
        match hole {
            "name" => name = &line[..end],
            "from" => from = &line[..end],
            _ => {}
        }
        line = &line[end + until.len()..];
        rest = next;
    }
    // Quotes in it: what was found is more than one thing.
    let is_one = !name.is_empty() && name.len() < 300 && !name.contains(['\'', '"', '`']);
    is_one.then_some((name, from))
}

/// What the output of a failed command says is missing. `place` finds a place in a line.
pub fn missing(lines: &[String], place: impl Fn(&str) -> Option<(String, usize)>) -> Vec<Missing> {
    let mut out: Vec<Missing> = Vec::new();
    let mut last = None;
    for (n, line) in lines.iter().enumerate() {
        let here = place(line);
        let found = SAID.iter().find_map(|s| find(s, line));
        // "c.Total undefined (type Cart has no field or method Total)"
        let of_go = || Some((line.split_once(" undefined (type ")?.0.rsplit(' ').next()?, ""));
        if let Some((name, from)) = found.or_else(of_go) {
            // rustc names the place in the next line, Python in one before.
            let next = || {
                let next = lines.get(n + 1).filter(|l| l.trim_start().starts_with("-->"));
                next.and_then(|l| place(l))
            };
            let place = here.clone().or_else(next).or_else(|| last.clone());
            // `(0 , cart.total)`
            let name = name.rsplit([' ', '(']).next().unwrap_or(name).trim_end_matches([')', '.']);
            let one = Missing { name: name.into(), from: from.into(), place };
            if !out.iter().any(|m| (&m.name, &m.from) == (&one.name, &one.from)) {
                out.push(one);
            }
            if out.len() == MOST {
                break;
            }
        }
        last = here.or(last);
    }
    out
}

/// The last part of a path, a module or a name, without the kind of a file.
fn last(text: &str) -> &str {
    const KINDS: &[&str] = &[
        ".ts", ".tsx", ".js", ".jsx", ".mjs", ".cjs", ".json", ".py", ".rs", ".go", ".vue",
        ".svelte", ".css",
    ];
    let text = KINDS.iter().find_map(|k| text.strip_suffix(k)).unwrap_or(text);
    let text = text.strip_suffix("/index").unwrap_or(text);
    text.rsplit(['/', '.', ':']).next().unwrap_or(text)
}

/// Whether something that is called like this could be in a file.
pub fn is_from(from: &str, path: &str) -> bool {
    let dir = path.rsplit_once('/').map_or("", |p| p.0);
    let dir = dir.rsplit('/').next().unwrap_or(dir);
    let last = last(from);
    !last.is_empty() && (last == module(path) || last == dir)
}

impl Core {
    /// Which of these are in others' uncommitted work that a view doesn't have, in words. `again`
    /// is the command that had the view, as far as more can be asked for, and what it ran.
    pub fn who_has(&self, at: &At, all: &[Missing], again: &[String], me: &str) -> String {
        let has = |e: &Id| match &at.view {
            View::Set(all) => all.contains(e),
            _ => true,
        };
        let shown = self.model.branches().filter(|b| !self.model.is_hidden(b));
        let open = shown.flat_map(|b| self.model.unlanded(b));
        let absent: BTreeSet<Id> = open.filter(|e| !has(e)).collect();
        if absent.is_empty() || all.is_empty() {
            return String::new();
        }
        let paths = absent.iter().map(|&e| self.model.path_of_edit(e)).collect();
        let mut theirs = self.lines_in(&self.model.merged(), &paths);
        theirs.retain(|l| absent.contains(&l.edit));
        let theirs = Theirs::new(theirs);
        let (files, project) = (self.model.files(at), self.project(at));
        let text = |path: &str| self.text_at(at, path);
        let taken = BTreeSet::new();
        let mut have = Have::new(&files, &text, &project, &theirs, &taken);
        // By file and author.
        let mut out: BTreeMap<(String, String, bool), Vec<String>> = BTreeMap::new();
        for one in all {
            for hit in have.missing(one) {
                let line = &theirs.lines[hit.line];
                let done = self.is_finished(line.edit, me);
                let key = (line.path.clone(), self.author_of(line.edit), done);
                let names = out.entry(key).or_default();
                let name = last(&one.name).to_string();
                if !names.contains(&name) {
                    names.push(name);
                }
            }
        }
        if out.is_empty() {
            return String::new();
        }
        let mut said =
            "missing there, but in uncommitted work of others that was left out:".to_string();
        for ((path, author, done), names) in out.iter().take(6) {
            let names: Vec<String> = names.iter().take(4).map(|n| format!("`{n}`")).collect();
            let state = if *done { "who has finished" } else { "who is still at work" };
            said.push_str(&format!("\n  {}: {path} of {author}, {state}", names.join(", ")));
        }
        if out.len() > 6 {
            said.push_str(&format!("\n  and {}", util::plural(out.len() - 6, "more file")));
        }
        if let [start, command @ ..] = again {
            // Of many files it is simpler to take everything.
            let files: BTreeSet<&String> = out.keys().map(|k| &k.0).collect();
            let authors: BTreeSet<&String> = out.keys().map(|k| &k.1).collect();
            let is_branch = |a: &&String| self.model.branches().any(|b| b == *a);
            let with = match files.len() > 3 && authors.iter().all(is_branch) {
                true => authors,
                false => files,
            };
            let with: String =
                with.iter().map(|w| format!(" --with {}", util::quoted(w))).collect();
            let command: Vec<String> = command.iter().map(|c| util::quoted(c)).collect();
            let command = if command.is_empty() {
                String::new()
            } else {
                format!(" -- {}", command.join(" "))
            };
            said.push_str(&format!("\nWith that: `{start}{with}{command}`"));
        }
        said
    }
}

impl Have<'_> {
    /// Others' lines that have what is missing.
    pub fn missing(&mut self, one: &Missing) -> Vec<Hit> {
        let name = last(&one.name);
        let path = &one.name[..one.name.len() - name.len().min(one.name.len())];
        let from =
            if one.from.is_empty() { path.trim_end_matches([':', '.', '/']) } else { &one.from };
        let mut hits = self.makes(name);
        let modules = self.theirs.paths().filter(|p| is_from(&one.name, p));
        let modules: Vec<String> = modules.map(String::from).collect();
        for path in modules {
            hits.extend(self.step(&Step::File(path)).iter().cloned());
        }
        let theirs = self.theirs;
        let path_of = |hit: &Hit| &theirs.lines[hit.line].path[..];
        // Others may have the same name. Those that fit better come first.
        if hits.iter().any(|h| is_from(from, path_of(h))) {
            hits.retain(|h| is_from(from, path_of(h)));
        }
        if let Some((file, line)) = &one.place {
            let text = (self.read)(file).unwrap_or_default();
            let lines = BTreeSet::from([line.saturating_sub(1)]);
            let close = asked(self.project, file, &text, &lines).map(|a| self.answer(file, &a));
            let close: BTreeSet<usize> = close.into_iter().flatten().map(|h| h.line).collect();
            if hits.iter().any(|h| close.contains(&h.line)) {
                hits.retain(|h| close.contains(&h.line));
            }
            let same = |h: &Hit| kind(path_of(h)) == kind(file);
            if hits.iter().any(same) {
                hits.retain(same);
            }
        }
        hits
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn what_is_said_to_be_missing() {
        let one = |line: &str| {
            let found = missing(&[line.to_string()], |_| None);
            assert!(found.len() < 2);
            found.first().map(|m| format!("{} {}", m.name, m.from).trim().to_string())
        };
        for (line, want) in [
            ("error[E0425]: cannot find function `total` in this scope", "total"),
            ("error[E0425]: cannot find function `total` in module `cart`", "total cart"),
            ("error: cannot find macro `sum` in this scope", "sum"),
            ("error[E0432]: unresolved import `crate::cart::total`", "crate::cart::total"),
            ("error[E0433]: failed to resolve: could not find `cart` in the crate root", ""),
            ("error[E0433]: cannot find module or crate `cart` in this scope", "cart"),
            ("error[E0583]: file not found for module `cart`", "cart"),
            (
                "error[E0599]: no method named `total` found for struct `Cart` in the current scope",
                "total",
            ),
            ("a.ts(1,2): error TS2304: Cannot find name 'total'.", "total"),
            (
                "a.ts(1,2): error TS2305: Module '\"./cart\"' has no exported member 'total'.",
                "total ./cart",
            ),
            (
                "a.ts(1,2): error TS2307: Cannot find module './cart' or its corresponding type declarations.",
                "./cart",
            ),
            ("a.ts:1:2 - error TS2339: Property 'total' does not exist on type 'Cart'.", "total"),
            (
                "SyntaxError: The requested module './cart.js' does not provide an export named 'total'",
                "total ./cart.js",
            ),
            ("ReferenceError: total is not defined", "total"),
            ("TypeError: (0 , cart.total) is not a function", "cart.total"),
            (
                "ImportError: cannot import name 'total' from 'shop.cart' (/a/shop/cart.py)",
                "total shop.cart",
            ),
            ("ModuleNotFoundError: No module named 'shop.cart'", "shop.cart"),
            ("NameError: name 'total' is not defined. Did you mean: 'tot'?", "total"),
            ("AttributeError: 'Cart' object has no attribute 'total'", "total"),
            (
                "a.py:1: error: Module \"cart\" has no attribute \"total\"  [attr-defined]",
                "total cart",
            ),
            ("./a.go:3:2: undefined: cart.Total", "cart.Total"),
            ("./a.go:3:4: c.Total undefined (type *Cart has no field or method Total)", "c.Total"),
            (
                "a.go:4:2: package example.com/shop/cart is not in std (/usr/lib/go/src/…)",
                "example.com/shop/cart",
            ),
            (
                "a.go:4:2: no required module provides package example.com/cart; to add it:",
                "example.com/cart",
            ),
            ("all is well", ""),
        ] {
            let want = Some(want.to_string()).filter(|w| !w.is_empty());
            assert_eq!(one(line), want, "{line}");
        }
    }

    #[test]
    fn where_it_is_missing() {
        let lines: Vec<String> = [
            "File 1",
            "File 2",
            "NameError: name 'a' is not defined",
            "error[E0425]: cannot find value `b` in this scope",
            " --> File 3",
        ]
        .map(String::from)
        .into();
        let place = |line: &str| Some(("f".to_string(), line.split_once("File ")?.1.parse().ok()?));
        let found: Vec<usize> =
            missing(&lines, place).into_iter().map(|m| m.place.unwrap().1).collect();
        assert_eq!(found, [2, 3]);
        assert!(
            is_from("/tmp/x/src/cart.js", "src/cart.js")
                && is_from("./cart/index.js", "cart/index.ts")
        );
        assert!(
            is_from("example.com/shop/cart", "cart/sum.go") && !is_from("./cart/sum", "cart.ts")
        );
    }
}
