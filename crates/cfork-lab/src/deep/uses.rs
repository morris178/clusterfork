//! What some lines of a file refer to: the steps from each of their names to where it is defined,
//! as far as the imports of the file say.

use crate::deep::code::{Kind, kind, tokens};
use crate::deep::follow::{Found, Place, Project, Step};
use crate::deep::imports::{Import, Scan, Use, scan_of, uses};
use crate::deep::outline::{Access, Expr, Outline, Type};
use crate::deep::types::{Home, Looked, Ty, Types};
use std::cell::OnceCell;
use std::collections::{BTreeSet, HashMap};

/// `cart.total`, of which nothing that is known here says what `cart` is.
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
    /// Files that an import may mean whose path is put together while the program runs.
    pub maybe: BTreeSet<String>,
    /// What comes from elsewhere, if somebody says so in a `package.json` or the like.
    pub packages: BTreeSet<String>,
    /// Files whose types these lines have to do with.
    pub direct: BTreeSet<String>,
    /// Where each of the names leads by itself.
    pub led: Vec<Led>,
}

/// A name in the lines, and the steps to what it stands for.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Led {
    pub line: usize,
    /// Which token of the file it is. An import has none: nothing is done with the name there.
    pub at: Option<usize>,
    pub steps: Vec<Step>,
}

struct Asking<'a, 'p> {
    project: &'a Project<'p>,
    path: &'a str,
    kind: Kind,
    scan: Scan,
    out: Asked,
    /// Where the names lead that were looked up last, and how many names come after them.
    last: (Vec<Step>, usize),
}

/// What the given lines of a file need. `text` is all of the file, which may be another version
/// of it than the project has.
pub fn asked(project: &Project, path: &str, text: &str, lines: &BTreeSet<usize>) -> Option<Asked> {
    asked_about(project, path, text, lines, &|_| true)
}

/// The same, with only those methods and fields whose name is asked about. To work out types takes
/// longer than all the rest.
pub fn asked_about(
    project: &Project,
    path: &str,
    text: &str,
    lines: &BTreeSet<usize>,
    about: &dyn Fn(&str) -> bool,
) -> Option<Asked> {
    let kind = kind(path)?;
    let tokens = tokens(path, text);
    let (scan, out) = (scan_of(path, text, &tokens), Asked::default());
    let mut one = Asking { project, path, kind, scan, out, last: Default::default() };
    // Every line may have to do with the types of what the file imports.
    let imports = std::mem::take(&mut one.scan.imports);
    for import in &imports {
        if let Found::Here(place) = project.resolve(path, import) {
            one.out.direct.extend(project.files_at(&place));
        }
    }
    let modules = one.scan.mods.iter().filter(|m| lines.contains(&m.line));
    let modules = modules.filter_map(|m| Some((m.line, project.rust_child(path, &m.name)?)));
    let modules: Vec<(usize, Step)> = modules.map(|(n, file)| (n, Step::File(file))).collect();
    for (line, step) in modules {
        one.add(&[step]);
        one.led(line, None);
    }
    let all = uses(kind, &tokens);
    let new: BTreeSet<&str> = all.iter().filter(|u| u.is_new).map(|u| u.path[0]).collect();
    let mut bound: HashMap<String, (&Import, &str)> = HashMap::new();
    for import in &imports {
        let mine = lines.range(import.lines.0..=import.lines.1).next().is_some();
        if mine {
            one.file(import);
            one.led(import.lines.0, None);
        }
        for name in &import.names {
            if lines.contains(&name.line) && !name.of.is_empty() {
                one.take(import, &name.of, &[]);
                one.led(name.line, None);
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
    for built in &one.scan.built {
        if lines.range(built.lines.0..=built.lines.1).next().is_some() {
            one.out.maybe.extend(project.built(path, built));
        }
    }
    let in_import = |line: usize| imports.iter().any(|i| (i.lines.0..=i.lines.1).contains(&line));
    let read = OnceCell::new();
    let outline = || read.get_or_init(|| project.outline_of(path, text, lines));
    for used in all.iter().filter(|u| lines.contains(&u.line) && !in_import(u.line)) {
        let Some(&first) = used.path.first() else { continue };
        // A parameter or a variable may be called like an import or something else in the file.
        let is_local = || {
            let names = || used.path.iter().chain(&used.members);
            used.path.len() == 1
                && names().any(|n| about(n))
                && outline().0.is_local(first, used.at[0])
        };
        if let Some((import, of)) = bound.get(first) {
            if is_local() {
                continue;
            }
            // What comes after a dot in Rust is never of a module.
            let members = if kind == Kind::Rust { &[][..] } else { &used.members };
            let rest: Vec<&str> = used.path[1..].iter().chain(members).copied().collect();
            one.take(import, of, &rest);
            one.led(used.line, Some(used));
            continue;
        }
        let own = matches!(first, "self" | "this" | "Self") && used.path.len() == 1;
        if used.is_new || own {
            continue;
        }
        if used.path.len() > 1 {
            one.rust(used.depth, &used.path);
        } else if one.scan.defines.contains(first) {
            one.last = (vec![Step::Name(path.into(), first.into())], 0);
        } else if !new.contains(first) && !is_local() {
            one.bare(used, first);
        }
        one.last.1 += used.members.len();
        one.led(used.line, Some(used));
    }
    if !tokens.iter().any(|t| lines.contains(&t.line) && about(t.text)) {
        return Some(one.out);
    }
    outline();
    let Some((outline, mut used)) = read.into_inner() else { return Some(one.out) };
    used.retain(|u| !in_import(u.line) && about(&u.name));
    let scan = Scan { imports, ..std::mem::take(&mut one.scan) };
    one.typed(outline, scan, used);
    Some(one.out)
}

impl Asking<'_, '_> {
    /// Methods and fields, by the type of what is before the dot. If that is known, they lead to
    /// what it has, whatever they are called. If not, only the name is left.
    fn typed(&mut self, outline: Outline, scan: Scan, used: Vec<Access>) {
        let names = scan.imports.iter().flat_map(|i| &i.names);
        let modules = names.filter(|n| n.of == "*" && !n.local.is_empty());
        let modules: BTreeSet<String> = modules.map(|n| n.local.clone()).collect();
        // `cart.total` with a module that nobody could find is in `unclear`.
        let in_module = |used: &Access| match &used.of {
            Expr::Name(path, _) if path.len() == 1 => {
                modules.contains(&path[0]) && !outline.is_local(&path[0], used.at)
            }
            _ => false,
        };
        let used: Vec<(bool, Access)> = used.into_iter().map(|u| (in_module(&u), u)).collect();
        let Some(types) = Types::new(self.project, self.path, outline, scan) else { return };
        for (in_module, Access { line, at, name, of, is_field, is_called }) in used {
            let own = matches!(&of, Expr::Name(path, _) if matches!(&path[..], [one] if one == "self" || one == "this"))
                || matches!(&of, Expr::Itself(Type::Named(..)));
            let (mut steps, mut unclear) = (Vec::new(), false);
            let all = types.of(&of);
            for one in &all {
                if let Ty::Module(place) = one {
                    steps.extend(self.project.look(place, &name).1.iter().cloned());
                    continue;
                }
                let homes = match types.look_for(one, &name, is_called) {
                    Looked::Here(homes, _) => homes,
                    // Only a class that extends this one may have it.
                    Looked::Absent(homes)
                        if own
                            && matches!(self.kind, Kind::Js | Kind::Python)
                            && homes.iter().all(|h| !h.file.is_empty()) =>
                    {
                        unclear = true;
                        homes
                    }
                    Looked::Absent(homes) => homes,
                    Looked::Unclear => {
                        unclear = true;
                        vec![]
                    }
                };
                let part = |home: Home| Step::Part(home.file, home.of, home.name);
                // Only in Rust somebody can add to a type from elsewhere.
                let ours = |h: &Home| self.kind == Kind::Rust || !h.file.is_empty();
                steps.extend(homes.into_iter().filter(ours).map(part));
            }
            if (unclear || all.is_empty()) && !is_field && !in_module {
                self.out.members.insert(Member { name, own });
            }
            if !steps.is_empty() {
                self.out.steps.extend(steps.iter().cloned());
                self.out.led.push(Led { line, at: Some(at), steps });
            }
        }
    }

    /// Notes where the last names led, which were these.
    fn led(&mut self, line: usize, used: Option<&Use>) {
        let (steps, after) = std::mem::take(&mut self.last);
        let at = used.and_then(|u| u.at.get(u.at.len().checked_sub(1 + after)?).copied());
        if !steps.is_empty() && (at.is_some() || used.is_none()) {
            self.out.led.push(Led { line, at, steps });
        }
    }

    fn add(&mut self, steps: &[Step]) {
        self.last = (steps.to_vec(), 0);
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
        self.last.1 = names.count();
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
                    self.last.1 = rest.len();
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
        self.last.1 = rest.len();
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
                if found.0 {
                    self.add(&found.1);
                }
                if used.is_macro && !found.0 {
                    // A macro needs no import.
                    let files = self.project.of_kind(Kind::Rust);
                    let files = files.filter(|f| self.project.text(f).contains("macro_rules!"));
                    let files: Vec<Step> = files
                        .filter(|f| self.project.scan(f).defines.contains(name))
                        .map(|f| Step::Name(f.into(), name.into()))
                        .collect();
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
            Step::Part(p, t, n) => format!("{p} {t}.{n}"),
        };
        let members = found.members.iter().map(|m| format!(".{}", m.name));
        let unclear = found.unclear.iter().map(|(a, b)| format!("?{a} {b}"));
        let maybe = found.maybe.iter().map(|f| format!("~{f}"));
        found.steps.iter().map(step).chain(members).chain(unclear).chain(maybe).collect()
    }

    /// A variable is nothing that another file has, though it may be called the same.
    #[test]
    fn what_is_only_called_like_something_else() {
        let files = [
            ("src/lib.rs", "mod names;\nmod a;\n"),
            ("src/names.rs", "pub fn iter() {}\npub fn all() {}\n"),
            (
                "src/a.rs",
                "use crate::names;\nfn b(names: &[u8]) {\n    names.iter();\n}\nfn c() {\n    names::iter();\n}\n",
            ),
            ("go.mod", "module x\n"),
            ("user/user.go", "package user\n\nfunc New() int { return 1 }\nfunc Name() {}\n"),
            (
                "main.go",
                "package main\n\nimport \"x/user\"\n\nfunc a() {\n\tuser := user.New()\n\tuser.Name()\n}\nfunc b() {\n\tuser.Name()\n}\n",
            ),
            ("cart.py", "def total():\n    pass\n"),
            (
                "page.py",
                "import cart\n\ndef a(cart):\n    cart.total()\n\ndef b():\n    cart.total()\n",
            ),
            ("cart.ts", "export function total() {}\n"),
            (
                "page.ts",
                "import * as cart from './cart';\nconst a = (cart) => {\n  cart.total();\n};\nfunction b() {\n  cart.total();\n}\n",
            ),
        ];
        let ask = |path, line| ask(&files, path, &[line]);
        // Only what a trait adds to lists.
        assert_eq!(ask("src/a.rs", 2), [" [].iter"]);
        assert_eq!(ask("src/a.rs", 5), ["src/names.rs iter"]);
        assert_eq!(ask("main.go", 5), ["user/user.go New"]);
        assert_eq!(ask("main.go", 6), [""; 0]);
        assert_eq!(ask("main.go", 9), ["user/user.go Name"]);
        assert_eq!(ask("page.py", 3), [".total"]);
        assert_eq!(ask("page.py", 6), ["cart.py total"]);
        assert_eq!(ask("page.ts", 2), [".total"]);
        assert_eq!(ask("page.ts", 5), ["cart.ts total"]);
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
        // What `b` is says the code: a number has no `x` of anybody.
        assert_eq!(ask(4), b);
        assert_eq!(ask(5), ["a/e.tsx y"]);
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
        assert_eq!(ask(6), ["shop/b.py c"]);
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
        assert_eq!(ask("src/c.rs", 4), ["src/lib.rs F", "src/c.rs:2 super", "src/lib.rs F.new"]);
        assert_eq!(ask("src/c.rs", 5), ["src/d/mod.rs j"]);
        assert_eq!(ask("src/c.rs", 6), [""; 0]);
        assert_eq!(ask("src/c.rs", 7), ["src/c/g.rs K", "src/c/g.rs K.L", "src/c/g.rs K.m"]);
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
    fn where_paths_lead_that_are_put_together() {
        let files = [
            ("package.json", "{}"),
            ("tsconfig.json", "{\"compilerOptions\": {\"paths\": {\"@/*\": [\"./src/*\"]}}}"),
            (
                "src/a.ts",
                "import(`./pages/${b}`);\nimport('@/pages/' + b + '.tsx');\nimport(`./${b}`);\nrequire('./pages' + '/one');\n\
                 import.meta.glob(['./pages/*.ts', '!./c']);\nrequire.context('./pages', true, /d/);\nimport(b);\nimport.meta.glob('/src/pages/*.tsx');\n\
                 const { one: e } = await import('./pages/' + 'one');\n",
            ),
            ("src/pages/one.ts", "export const one = 1;"),
            ("src/pages/two.tsx", ""),
            ("src/pages/in/three.ts", ""),
            ("src/pages/style.css", ""),
        ];
        let js = |line| ask(&files, "src/a.ts", &[line]);
        let all = ["~src/pages/in/three.ts", "~src/pages/one.ts", "~src/pages/two.tsx"];
        assert_eq!(js(0), all);
        assert_eq!(js(1), ["~src/pages/two.tsx"]);
        assert_eq!(js(2), [""; 0]);
        assert_eq!(js(3), ["src/pages/one.ts"]);
        assert_eq!(js(4), ["~src/pages/one.ts"]);
        let mut with_style = all.to_vec();
        with_style.insert(2, "~src/pages/style.css");
        assert_eq!(js(5), with_style);
        assert_eq!(js(6), [""; 0]);
        assert_eq!(js(7), ["~src/pages/two.tsx"]);
        assert_eq!(js(8), ["src/pages/one.ts one", "src/pages/one.ts"]);

        let files = [
            (
                "shop/a.py",
                "import_module('shop.parts.' + b)\nimport_module(f'.{b}', __package__)\nc = import_module('shop.parts.one')\nc.total()\n\
                 import_module('shop.parts.%s' % b)\n",
            ),
            ("shop/__init__.py", ""),
            ("shop/parts/__init__.py", ""),
            ("shop/parts/one.py", "def total(): pass"),
            ("shop/parts/two/__init__.py", ""),
            ("shop/other.py", ""),
        ];
        let python = |line| ask(&files, "shop/a.py", &[line]);
        let all = ["~shop/parts/one.py", "~shop/parts/two/__init__.py"];
        assert_eq!(python(0), all);
        assert_eq!(python(1), [""; 0]);
        assert_eq!(python(2), ["shop/parts/one.py"]);
        assert_eq!(python(3), ["shop/parts/one.py total"]);
        assert_eq!(python(4), all);

        let files = [
            ("go.mod", "module x.org/y\n"),
            (
                "web/a.go",
                "package web\n\n//go:embed page.html parts\nvar files embed.FS\n\n//go:embed *.css\nvar css embed.FS\n\n//go:embed parts/*.html\nvar b embed.FS\n",
            ),
            ("web/page.html", ""),
            ("web/parts/one.html", ""),
        ];
        let go = |line| ask(&files, "web/a.go", &[line]);
        assert_eq!(go(2), ["web/page.html", "~web/parts/one.html"]);
        assert_eq!(go(5), [""; 0]);
        assert_eq!(go(8), ["~web/parts/one.html"]);

        let files = [
            ("a/Cargo.toml", "[package]\nname = \"a\"\n"),
            (
                "a/src/lib.rs",
                "const B: &str = include_str!(concat!(env!(\"CARGO_MANIFEST_DIR\"), \"/sql/b.sql\"));\n\
                 const C: &str = include_str!(concat!(\"c\", \".sql\"));\ninclude!(concat!(env!(\"OUT_DIR\"), \"/d.rs\"));\n",
            ),
            ("a/sql/b.sql", ""),
            ("a/src/c.sql", ""),
        ];
        let rust = |line| ask(&files, "a/src/lib.rs", &[line]);
        assert_eq!(rust(0), ["a/sql/b.sql"]);
        assert_eq!(rust(1), ["a/src/c.sql"]);
        assert_eq!(rust(2), [""; 0]);
    }

    #[test]
    fn where_names_of_macros_lead() {
        let files = [
            ("src/lib.rs", "#[macro_use]\nmod make;\nmod parts;\nmod a;\n"),
            (
                "src/make.rs",
                "macro_rules! counter {\n    ($name:ident) => {\n        pub struct $name;\n        impl $name { pub fn get(&self) {} }\n        pub fn fixed() {}\n    };\n}\n",
            ),
            ("src/parts.rs", "counter! {\n    Clicks\n}\n"),
            (
                "src/a.rs",
                "use crate::parts::Clicks;\nfn b(c: Clicks) {\n    c.get();\n    crate::parts::fixed();\n    crate::parts::none();\n}\n",
            ),
        ];
        let ask = |line| ask(&files, "src/a.rs", &[line]);
        assert_eq!(ask(0), ["src/make.rs counter", "src/parts.rs Clicks"]);
        assert_eq!(ask(1), ["src/make.rs counter", "src/parts.rs Clicks"]);
        assert_eq!(ask(2), ["src/parts.rs Clicks.get"]);
        assert_eq!(ask(3), ["src/make.rs counter", "src/parts.rs fixed"]);
        assert_eq!(ask(4), ["src/parts.rs none"]);
    }
}
