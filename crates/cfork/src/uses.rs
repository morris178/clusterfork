//! What some lines of a file refer to: the steps from each of their names to where it is defined,
//! as far as the imports of the file say.

use crate::code::{Kind, kind, tokens};
use crate::follow::{Found, Place, Project, Step};
use crate::imports::{Import, Scan, Use, scan, uses};
use std::collections::{BTreeSet, HashMap};

/// `cart.total`, of which only a compiler knows what `cart` is.
#[derive(Debug, PartialEq, Eq, PartialOrd, Ord)]
pub struct Member {
    pub name: String,
    /// Of `self` or `this`.
    pub own: bool,
}

/// What lines need.
#[derive(Debug, Default)]
pub struct Asked {
    pub steps: BTreeSet<Step>,
    pub members: BTreeSet<Member>,
    /// What is imported from a place that nobody could find, and the name that is taken from it.
    pub unclear: BTreeSet<(String, String)>,
    /// What comes from elsewhere, if somebody says so in a `package.json` or the like.
    pub packages: BTreeSet<String>,
    /// Files whose types these lines have to do with.
    pub direct: BTreeSet<String>,
}

struct Asking<'a, 'p> {
    project: &'a Project<'p>,
    path: &'a str,
    kind: Kind,
    scan: Scan,
    out: Asked,
}

/// What the given lines of a file need. `text` is all of the file, which may be another version
/// of it than the project has.
pub fn asked(project: &Project, path: &str, text: &str, lines: &BTreeSet<usize>) -> Option<Asked> {
    asked_about(project, path, text, lines, None)
}

/// The same for some names only, as the file calls them. To follow all others takes longer. `text`
/// is the one that the project has.
pub fn asked_about(
    project: &Project,
    path: &str,
    text: &str,
    lines: &BTreeSet<usize>,
    names: Option<&BTreeSet<String>>,
) -> Option<Asked> {
    let kind = kind(path)?;
    let matters = |name: &str| names.is_none_or(|all| all.contains(name));
    let scan = match names {
        Some(_) => (*project.scan(path)).clone(),
        None => scan(path, text),
    };
    let mut one = Asking { project, path, kind, scan, out: Asked::default() };
    // Every line may have to do with the types of what the file imports.
    let imports = std::mem::take(&mut one.scan.imports);
    for import in imports.iter().filter(|_| names.is_none()) {
        if let Found::Here(place) = project.resolve(path, import) {
            one.out.direct.extend(project.files_at(&place));
        }
    }
    let modules = one.scan.mods.iter().filter(|m| lines.contains(&m.line));
    let modules = modules.filter_map(|m| project.rust_child(path, &m.name));
    let modules: Vec<Step> = modules.map(Step::File).collect();
    one.add(&modules);
    let all = tokens(path, text);
    let all = uses(kind, &all);
    let new: BTreeSet<&str> = all.iter().filter(|u| u.is_new).map(|u| u.path[0]).collect();
    let mut bound: HashMap<String, (&Import, &str)> = HashMap::new();
    for import in &imports {
        let mine = lines.range(import.lines.0..=import.lines.1).next().is_some();
        if mine {
            one.file(import);
        }
        for name in &import.names {
            let asks = matters(&name.of) || matters(&name.local);
            if asks && lines.contains(&name.line) && !name.of.is_empty() {
                one.take(import, &name.of, &[]);
            }
            let mut local = name.local.clone();
            if kind == Kind::Go
                && let Found::Here(Place::Dir(dir)) = project.resolve(path, import)
                && import.from.ends_with(&local)
                && let Some(package) = project.go_package(&dir)
            {
                local = package;
            }
            if !import.passes && !local.is_empty() {
                bound.insert(local, (import, &name.of));
            }
        }
    }
    let in_import = |line: usize| imports.iter().any(|i| (i.lines.0..=i.lines.1).contains(&line));
    let asks = |u: &&Use| u.path.iter().chain(&u.members).any(|n| matters(n));
    let used = all.iter().filter(|u| lines.contains(&u.line) && !in_import(u.line));
    for used in used.filter(asks) {
        let Some(&first) = used.path.first() else {
            one.members(&used.members, false);
            continue;
        };
        if let Some((import, of)) = bound.get(first) {
            let rest: Vec<&str> = used.path[1..].iter().chain(&used.members).copied().collect();
            one.take(import, of, &rest);
            continue;
        }
        let own = matches!(first, "self" | "this" | "Self") && used.path.len() == 1;
        one.members(&used.members, own);
        if used.is_new || own {
            continue;
        }
        if used.path.len() > 1 {
            one.rust(used.depth, &used.path);
        } else if !new.contains(first) && !one.scan.defines.contains(first) {
            one.bare(used, first);
        }
    }
    Some(one.out)
}

impl Asking<'_, '_> {
    fn members(&mut self, names: &[&str], own: bool) {
        let all = names.iter().enumerate();
        self.out
            .members
            .extend(all.map(|(n, name)| Member { name: name.to_string(), own: own && n == 0 }));
    }

    fn add(&mut self, steps: &[Step]) {
        for step in steps {
            if let Step::Name(file, _) | Step::File(file) = step {
                self.out.direct.insert(file.clone());
            }
            self.out.steps.insert(step.clone());
        }
    }

    /// Whatever an import takes from it, the file has to be there.
    fn file(&mut self, import: &Import) {
        match self.project.resolve(self.path, import) {
            Found::Here(Place::File(file)) if self.kind != Kind::Rust => {
                self.add(&[Step::File(file)])
            }
            Found::Here(Place::File(file)) if import.names.is_empty() => {
                self.add(&[Step::File(file)])
            }
            Found::Unknown if import.names.is_empty() => {
                self.out.unclear.insert((import.from.clone(), "*".into()));
                self.package(&import.from);
            }
            Found::Elsewhere => self.package(&import.from),
            _ => {}
        }
    }

    /// A name that comes with an import, and what is taken of it in turn.
    fn take(&mut self, import: &Import, of: &str, rest: &[&str]) {
        if self.kind == Kind::Rust {
            let path = import.from.split("::").filter(|p| !p.is_empty());
            let path: Vec<&str> =
                path.chain([of]).filter(|p| *p != "*").chain(rest.iter().copied()).collect();
            return self.rust(import.depth, &path);
        }
        let mut place = match self.project.resolve(self.path, import) {
            Found::Here(place) => place,
            Found::Elsewhere => return self.package(&import.from),
            Found::Unknown => {
                self.package(&import.from);
                let name = if of == "*" { rest.first().unwrap_or(&"*") } else { of };
                self.out.unclear.insert((import.from.clone(), name.into()));
                return;
            }
        };
        let names = [of].into_iter().filter(|n| *n != "*").chain(rest.iter().copied());
        let mut names = names.peekable();
        while let Some(name) = names.next() {
            let found = self.project.look(&place, name);
            self.add(&found.1);
            // `shop.cart.total` goes through packages of Python.
            match self.project.module_in(&place, name) {
                Some(next) if names.peek().is_some() => place = next,
                _ => break,
            }
        }
        let rest: Vec<&str> = names.collect();
        self.members(&rest, false);
    }

    fn package(&mut self, from: &str) {
        let name = match self.kind {
            Kind::Python | Kind::Rust => from.split(['.', ':']).next().unwrap_or(from),
            _ => from,
        };
        if !name.is_empty() && !matches!(name, "crate" | "self" | "super") {
            self.out.packages.insert(name.into());
        }
    }

    /// `shop::cart::total`, and `Cart::new` if `Cart` is not a module.
    fn rust(&mut self, depth: usize, path: &[&str]) {
        let Some((file, rest)) = self.project.rust_path(self.path, depth, path, 0) else {
            // `Cart::new()` with `Cart` from a `use super::*`.
            if let [first, rest @ ..] = path
                && !matches!(*first, "std" | "core" | "alloc" | "Self")
            {
                let found = self.project.look(&Place::File(self.path.into()), first);
                if found.0 {
                    self.add(&found.1);
                    self.members(rest, false);
                } else {
                    self.package(first);
                }
            }
            return;
        };
        let Some((first, rest)) = rest.split_first() else {
            return self.add(&[Step::File(file)]);
        };
        self.add(&self.project.look(&Place::File(file), first).1);
        let rest: Vec<&str> = rest.iter().map(|r| &r[..]).collect();
        self.members(&rest, false);
    }

    /// A name that nothing in this version of the file explains. Somebody else may have written
    /// what does, here or where everything is taken from.
    fn bare(&mut self, used: &Use, name: &str) {
        let here = Place::File(self.path.into());
        match self.kind {
            Kind::Go => {
                let dir = self.path.rsplit_once('/').map_or("", |p| p.0);
                let found = self.project.look(&Place::Dir(dir.into()), name);
                self.add(&found.1);
            }
            Kind::Js => {
                let scan = self.project.scan(self.path);
                let import = scan.imports.iter().filter(|i| !i.passes);
                let found = import.flat_map(|i| i.names.iter().map(move |n| (i, n)));
                if let Some((import, one)) = found.into_iter().find(|(_, n)| n.local == name) {
                    self.add(&[Step::Lines(self.path.into(), import.lines, name.into())]);
                    self.take(import, &one.of, &[]);
                } else if scan.defines.contains(name) {
                    self.add(&[Step::Name(self.path.into(), name.into())]);
                }
            }
            Kind::Python | Kind::Rust => {
                let found = self.project.look(&here, name);
                // `format!` is no use of a function `format`.
                let makes = format!("macro_rules! {name}");
                let is_made = |f: &str| {
                    self.project.text(f).contains(&makes)
                        && self.project.scan(f).defines.contains(name)
                };
                let fits = |s: &Step| matches!(s, Step::Name(f, _) if is_made(f));
                if found.0 && (!used.is_macro || found.1.iter().any(fits)) {
                    self.add(&found.1);
                } else if used.is_macro {
                    // A macro needs no import.
                    let files = self.project.macro_files().into_iter().filter(|f| is_made(f));
                    let files: Vec<Step> =
                        files.map(|f| Step::Name(f.into(), name.into())).collect();
                    self.add(&files);
                }
            }
        }
    }
}

/// Members that so many types have that the name says nothing.
pub fn is_usual(name: &str) -> bool {
    const ALL: &[&str] = &[
        "add",
        "all",
        "and_then",
        "any",
        "append",
        "apply",
        "as_bytes",
        "as_mut",
        "as_ref",
        "as_str",
        "at",
        "bind",
        "borrow",
        "call",
        "catch",
        "chain",
        "clear",
        "clone",
        "close",
        "cmp",
        "collect",
        "concat",
        "contains",
        "contains_key",
        "copy",
        "count",
        "data",
        "default",
        "delete",
        "drain",
        "encode",
        "end",
        "ends_with",
        "endswith",
        "entries",
        "entry",
        "eq",
        "error",
        "every",
        "exec",
        "exists",
        "expect",
        "extend",
        "fill",
        "filter",
        "finally",
        "find",
        "first",
        "flat",
        "flat_map",
        "flatMap",
        "flush",
        "fmt",
        "fold",
        "forEach",
        "format",
        "from",
        "abs",
        "arg",
        "args",
        "as_deref",
        "as_slice",
        "bytes",
        "cast",
        "char_indices",
        "chars",
        "chunks",
        "cloned",
        "copied",
        "dedup",
        "difference",
        "display",
        "elapsed",
        "enumerate",
        "env",
        "err",
        "extension",
        "file_name",
        "filter_map",
        "find_map",
        "focus",
        "group",
        "intersection",
        "is_dir",
        "is_file",
        "is_finished",
        "is_some_and",
        "kill",
        "lower",
        "map_err",
        "map_or",
        "metadata",
        "min_by_key",
        "ok_or",
        "or_else",
        "or_insert",
        "output",
        "parent",
        "partition",
        "peek",
        "powi",
        "query",
        "range",
        "ready",
        "repeat",
        "rfind",
        "round",
        "select",
        "seek",
        "shutdown",
        "skip",
        "split_at",
        "split_once",
        "stderr",
        "stdin",
        "stdout",
        "step_by",
        "strip_prefix",
        "strip_suffix",
        "timeout",
        "to_string_lossy",
        "truncate",
        "try_into",
        "union",
        "unwrap_or_default",
        "unwrap_or_else",
        "upper",
        "windows",
        "zfill",
        "get",
        "get_mut",
        "has",
        "hash",
        "id",
        "includes",
        "index",
        "indexOf",
        "insert",
        "into",
        "into_iter",
        "is_empty",
        "is_err",
        "is_none",
        "is_ok",
        "is_some",
        "items",
        "iter",
        "iter_mut",
        "join",
        "key",
        "keys",
        "last",
        "len",
        "length",
        "lines",
        "lock",
        "log",
        "map",
        "match",
        "max",
        "message",
        "min",
        "name",
        "new",
        "next",
        "ok",
        "on",
        "open",
        "parse",
        "path",
        "pop",
        "position",
        "push",
        "push_str",
        "read",
        "read_text",
        "recv",
        "reduce",
        "remove",
        "replace",
        "reset",
        "resolve",
        "retain",
        "rev",
        "reverse",
        "run",
        "search",
        "send",
        "set",
        "shift",
        "size",
        "slice",
        "some",
        "sort",
        "sort_by",
        "spawn",
        "splice",
        "split",
        "start",
        "starts_with",
        "startsWith",
        "startswith",
        "status",
        "stop",
        "strip",
        "sum",
        "swap",
        "take",
        "test",
        "text",
        "then",
        "title",
        "toString",
        "to_owned",
        "to_string",
        "to_vec",
        "trim",
        "type",
        "unwrap",
        "unwrap_or",
        "update",
        "url",
        "value",
        "values",
        "wait",
        "with",
        "write",
        "zip",
        "Add",
        "Close",
        "Error",
        "Get",
        "Len",
        "Name",
        "New",
        "Next",
        "Read",
        "Run",
        "Set",
        "String",
        "Write",
    ];
    ALL.contains(&name)
}

// ---- what types have ----

/// A type or the like in a file, and how deep its parts are, once there was one.
struct Type {
    depth: usize,
    parts: Option<usize>,
}

/// The line of each member that a file defines: methods, fields, variants.
pub fn members<'a>(path: &str, text: &'a str) -> Vec<(usize, &'a str)> {
    let Some(kind) = kind(path) else { return vec![] };
    let mut types: Vec<Type> = Vec::new();
    let mut out = Vec::new();
    for (n, line) in text.lines().enumerate() {
        let depth = line.len() - line.trim_start().len();
        let code = line.trim();
        if code.is_empty()
            || line.len() > 2000
            || code.starts_with(['#', '/', '*']) && kind != Kind::Js
        {
            continue;
        }
        if !code.starts_with(['}', ')', ']']) {
            types.retain(|t| t.depth < depth);
        }
        let direct = types.last_mut().is_some_and(|t| *t.parts.get_or_insert(depth) == depth);
        let name = member(kind, code, direct, depth > 0);
        out.extend(name.map(|name| (n, name)));
        if opens(kind, code) {
            types.push(Type { depth, parts: None });
        }
    }
    out
}

fn first_word(code: &str) -> (&str, &str) {
    let inside = |c: char| c.is_alphanumeric() || matches!(c, '_' | '$');
    code.split_at(code.find(|c| !inside(c)).unwrap_or(code.len()))
}

fn without<'a>(mut code: &'a str, words: &[&str]) -> &'a str {
    while let (word, rest) = first_word(code)
        && words.contains(&word)
        && rest.starts_with([' ', '('])
    {
        // `pub(crate)`
        let rest = rest.strip_prefix('(').and_then(|r| r.split_once(')')).map_or(rest, |r| r.1);
        code = rest.trim_start();
    }
    code
}

fn opens(kind: Kind, code: &str) -> bool {
    let code = without(code, &["export", "default", "declare", "abstract", "pub", "unsafe"]);
    let (word, rest) = first_word(code);
    let open = code.ends_with('{');
    match kind {
        Kind::Python => word == "class",
        Kind::Go => word == "type" && open || rest.ends_with(" struct {"),
        Kind::Rust => matches!(word, "struct" | "enum" | "trait" | "union") && open,
        // `const cart = {` has parts as well.
        Kind::Js => {
            matches!(word, "class" | "interface" | "enum") && open
                || matches!(word, "type" | "const")
                    && open
                    && !code.contains("=>")
                    && !code.contains("function")
        }
    }
}

/// What a line defines as a part of something.
fn member(kind: Kind, code: &str, direct: bool, deep: bool) -> Option<&str> {
    let named = |code| Some(first_word(code).0).filter(|w| !w.is_empty());
    match kind {
        Kind::Rust => {
            let code = without(code, &["pub", "default", "const", "async", "unsafe"]);
            if let Some(rest) = code.strip_prefix("fn ") {
                return named(rest).filter(|_| deep);
            }
            let (_, rest) = first_word(code);
            let part =
                rest.starts_with([',', '(', ':']) || rest.is_empty() || rest.starts_with(" {");
            named(code).filter(|_| direct && part && !rest.starts_with("::"))
        }
        Kind::Go => {
            if let Some(rest) = code.strip_prefix("func (") {
                return named(rest.split_once(") ")?.1);
            }
            named(code).filter(|_| direct)
        }
        Kind::Python => {
            if let Some(rest) = code.strip_prefix("self.") {
                let (name, rest) = first_word(rest);
                let set =
                    rest.starts_with(" =") && !rest.starts_with(" ==") || rest.starts_with(':');
                return set.then_some(name);
            }
            let code = code.strip_prefix("async ").unwrap_or(code);
            if let Some(rest) = code.strip_prefix("def ") {
                return named(rest).filter(|_| deep && direct);
            }
            let rest = first_word(code).1;
            let set = rest.starts_with(':') || rest.starts_with(" =");
            named(code).filter(|_| direct && set)
        }
        Kind::Js => {
            const BEFORE: &[&str] = &[
                "public",
                "private",
                "protected",
                "static",
                "readonly",
                "abstract",
                "async",
                "get",
                "set",
                "override",
                "declare",
            ];
            let code = without(code, BEFORE).trim_start_matches('*');
            let (word, rest) = first_word(code);
            let not = ["if", "for", "while", "switch", "return", "catch", "constructor"];
            let part = rest.starts_with(['(', ':', '?', '<', ';', '!', ','])
                || rest.starts_with(" =")
                || rest.is_empty();
            named(code).filter(|_| direct && part && !not.contains(&word))
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use cfork_core::FileId;
    use std::collections::BTreeMap;

    fn ask(files: &[(&str, &str)], path: &str, lines: &[usize]) -> Vec<String> {
        let all: BTreeMap<String, String> =
            files.iter().map(|(p, t)| (p.to_string(), t.to_string())).collect();
        let names = all.keys().enumerate().map(|(n, p)| (p.clone(), FileId(n as u32))).collect();
        let project = Project::new(names, Box::new(|p| all.get(p).cloned()));
        let found = asked(&project, path, &all[path], &lines.iter().copied().collect()).unwrap();
        let step = |s: &Step| match s {
            Step::Name(p, n) => format!("{p} {n}"),
            Step::Lines(p, (a, _), n) => format!("{p}:{a} {n}"),
            Step::File(p) => p.clone(),
        };
        let members = found.members.iter().map(|m| format!(".{}", m.name));
        let unclear = found.unclear.iter().map(|(a, b)| format!("?{a} {b}"));
        found.steps.iter().map(step).chain(members).chain(unclear).collect()
    }

    #[test]
    fn where_names_of_javascript_lead() {
        let files = [
            (
                "a/page.ts",
                "import { b, c as d } from '../lib';\nimport * as e from './e.js';\nimport f from 'f';\nimport g from '@/lib/g';\nb.x(d);\ne.y.z();\nf.q();\ng();\nh();",
            ),
            ("lib/index.ts", "export * from './b';\nimport i from './c';\nexport { i as c };\n"),
            ("lib/b.ts", "export const b = 1;"),
            ("lib/c.ts", "export default class C {}"),
            ("a/e.tsx", "export function y() {}"),
            ("src/lib/g/index.js", "export default 1;"),
            ("package.json", "{\"dependencies\": {\"f\": \"1\"}}"),
        ];
        let ask = |line| ask(&files, "a/page.ts", &[line]);
        let b = [
            "lib/b.ts b",
            "lib/c.ts C",
            "lib/c.ts default",
            "lib/index.ts c",
            "lib/index.ts:0 ./b",
            "lib/index.ts:1 i",
        ];
        assert_eq!(ask(0), [&b[..], &["lib/index.ts"]].concat());
        assert_eq!(ask(4), [&b[..], &[".x"]].concat());
        assert_eq!(ask(5), ["a/e.tsx y", ".z"]);
        assert_eq!(ask(6), [""; 0]);
        assert_eq!(ask(7), ["src/lib/g/index.js default"]);
        assert_eq!(ask(8), [""; 0]);
        // Two places it could be.
        let more = [&files[..], &[("other/lib/g.ts", "")]].concat();
        assert_eq!(self::ask(&more, "a/page.ts", &[7]), ["?@/lib/g default"]);
    }

    #[test]
    fn where_names_of_python_lead() {
        let files = [
            ("shop/__init__.py", "from .b import *\n"),
            (
                "shop/a.py",
                "from . import b, total\nfrom .b import c as d\nimport shop.b\nimport json\nimport far.away as e\n\nd.x()\nshop.b.c()\njson.y()\ne.z()\ntotal\n",
            ),
            ("shop/b.py", "def c():\n    pass\ntotal = 1\n"),
            ("shop/json.py", "y = 1\n"),
            ("bin/run.py", "import help\nhelp.go\n"),
            ("bin/help.py", "go = 1\n"),
        ];
        let ask = |line| ask(&files, "shop/a.py", &[line]);
        assert_eq!(ask(6), ["shop/b.py c", ".x"]);
        assert_eq!(ask(7), ["shop/b.py c", "shop/b.py"]);
        assert_eq!(ask(8), [""; 0]);
        assert_eq!(ask(9), ["?far.away z"]);
        assert_eq!(ask(10), ["shop/b.py total", "shop/__init__.py:0 .b"]);
        assert_eq!(self::ask(&files, "bin/run.py", &[1]), ["bin/help.py go"]);
    }

    #[test]
    fn where_names_of_rust_lead() {
        let files = [
            ("Cargo.toml", "[package]\nname = \"a-b\"\n"),
            ("src/lib.rs", "pub mod c;\nmod d;\npub use c::e;\npub struct F;\n"),
            (
                "src/c.rs",
                "mod g;\npub use g::h as e;\nuse super::*;\nfn i() {\n    F::new(1);\n    crate::d::j();\n    std::fs::read(x);\n    g::K::L.m();\n}\nmod tests {\n    use super::*;\n    fn n() {\n        i();\n        h();\n    }\n}\n",
            ),
            ("src/c/g.rs", "pub fn h() {}\npub enum K { L }\n"),
            ("src/d/mod.rs", "pub fn j() {}\n"),
            ("tests/o.rs", "mod p;\nuse p::q;\nuse a_b::e;\nfn r() {\n    q();\n    e();\n}\n"),
            ("tests/p/mod.rs", "pub fn q() {}\n"),
        ];
        let ask = |path, line| ask(&files, path, &[line]);
        assert_eq!(ask("src/c.rs", 4), ["src/lib.rs F", "src/c.rs:2 super", ".new"]);
        assert_eq!(ask("src/c.rs", 5), ["src/d/mod.rs j"]);
        assert_eq!(ask("src/c.rs", 6), [""; 0]);
        assert_eq!(ask("src/c.rs", 7), ["src/c/g.rs K", ".L", ".m"]);
        assert_eq!(ask("src/c.rs", 12), [""; 0]);
        assert_eq!(ask("tests/o.rs", 4), ["tests/p/mod.rs q"]);
        assert_eq!(ask("tests/o.rs", 5), ["src/c/g.rs h", "src/c.rs:1 e", "src/lib.rs:2 e"]);
    }

    #[test]
    fn where_names_of_go_lead() {
        let files = [
            ("go.mod", "module x.org/y\n"),
            (
                "a.go",
                "package main\n\nimport (\n\t\"strings\"\n\t\"x.org/y/b-c\"\n)\n\nfunc d() {\n\te()\n\tcash.F().g()\n\tstrings.Index()\n\th := 1\n\tprintln(h)\n}\n",
            ),
            ("e.go", "package main\n\nfunc e() {}\nfunc h() {}\n"),
            ("b-c/f.go", "package cash\n\nfunc F() {}\n"),
            ("old/f.go", "package cash\n\nfunc F() {}\n"),
        ];
        let ask = |line| ask(&files, "a.go", &[line]);
        assert_eq!(ask(8), ["e.go e"]);
        assert_eq!(ask(10), [""; 0]);
        assert_eq!(ask(12), [""; 0]);
    }

    #[test]
    fn what_types_have() {
        let has = |path: &str, text: &str, want: &str| {
            let all: Vec<&str> = members(path, text).into_iter().map(|m| m.1).collect();
            assert_eq!(all.join(" "), want, "{text}");
        };
        has(
            "a.ts",
            "export class A {\n  private b = 1;\n  async c() {\n    d();\n    e = 1;\n  }\n  get f(): string {\n  }\n}\ninterface G {\n  h?: string;\n}\nconst i = {\n  j: 1,\n  k() {},\n};\nfunction l() {\n  m();\n}\n",
            "b c f h j k",
        );
        has(
            "a.rs",
            "pub struct A {\n    pub(crate) b: u8,\n    c: u8,\n}\nimpl A {\n    pub async fn d() {\n        e(1);\n    }\n}\nenum F {\n    G,\n    H(u8),\n}\nfn i() {}\n",
            "b c d G H",
        );
        has(
            "a.py",
            "class A:\n    b: int = 1\n    def c(self):\n        self.d = 1\n        e = 1\ndef f():\n    g = 1\n",
            "b c d",
        );
        has(
            "a.go",
            "type A struct {\n\tB int\n\tc string\n}\nfunc (a *A) D() {\n\tx()\n}\ntype E interface {\n\tF() int\n}\nfunc G() {}\n",
            "B c D F",
        );
    }
}
