//! Programs that have to be built before they run, as with `cargo run`: how to build and start one,
//! and what went wrong, from what compilers and crashing programs print.

use crate::dev::Files;
use crate::relay::cfork;
use crate::{health, util};
use anyhow::Result;
use serde_json::Value;
use std::collections::{BTreeMap, BTreeSet};
use std::fs;
use std::os::unix::fs::MetadataExt;
use std::os::unix::process::ExitStatusExt;
use std::path::{Path, PathBuf};
use std::process::ExitStatus;
use std::time::Duration;

type Names = BTreeSet<String>;

/// How to build a program and how to start it afterwards.
#[derive(Clone, Debug, PartialEq)]
pub struct Program {
    pub build: Vec<String>,
    pub run: Vec<String>,
    pub makes: Makes,
}

/// Where the result of a build is, to see whether there is a new one.
#[derive(Clone, Debug, PartialEq)]
pub enum Makes {
    /// Cargo lists it.
    Listed,
    /// A file beside the served directory.
    Beside,
    /// Somewhere in the served directory.
    Inside,
    /// The user's own command. If what it makes is not the program, as with `node server.js`, the
    /// program may be made of anything in the view.
    Unknown,
}

/// Stands for a file beside the served directory.
const BESIDE: &str = "{out}";

impl Program {
    /// The program behind a command, if it is one to build. `build` is what the user said.
    pub fn find(command: &[String], build: Option<&str>, files: &Names) -> Result<Option<Program>> {
        if let Some(build) = build {
            let build = shell(build);
            return Ok(Some(Program { build, run: command.to_vec(), makes: Makes::Unknown }));
        }
        let start = prefix(command);
        let (before, own) = command.split_at(start);
        let Some((name, rest)) = own.split_first() else { return Ok(None) };
        let found = match name.rsplit('/').next().unwrap_or(name) {
            "cargo" => cargo(name, rest),
            "go" => go(name, rest),
            "swift" => swift(name, rest),
            "zig" => zig(name, rest),
            "make" | "gmake" if compiles(files) => make(name, rest)?,
            _ => product(name, own, files),
        };
        Ok(found.map(|mut p| {
            for part in [&mut p.build, &mut p.run] {
                part.splice(0..0, before.iter().cloned());
            }
            p
        }))
    }

    /// The same with the directory for what is built beside the served one.
    pub fn with_out(mut self, out: &Path) -> Program {
        for word in self.build.iter_mut().chain(&mut self.run) {
            if let Some(rest) = word.strip_prefix(BESIDE) {
                *word = format!("{}{rest}", out.display());
            }
        }
        self
    }

    pub fn shown(&self) -> String {
        match &self.build[..] {
            [sh, c, script] if sh == "sh" && c == "-c" => script.clone(),
            words => {
                let words = words.iter().filter(|w| !w.starts_with("--message-format"));
                words.cloned().collect::<Vec<_>>().join(" ")
            }
        }
    }
}

fn shell(script: &str) -> Vec<String> {
    ["sh", "-c", script].map(String::from).to_vec()
}

/// How many words come before the tool: `mise exec --`, `env A=b`.
fn prefix(command: &[String]) -> usize {
    let name = command.first().map(|w| w.rsplit('/').next().unwrap_or(w));
    let found = match name {
        Some("mise") => command.iter().position(|w| w == "--").map(|i| i + 1),
        Some("env") => command.iter().skip(1).position(|w| !w.contains('=')).map(|i| i + 1),
        _ => None,
    };
    found.unwrap_or(0)
}

/// Splits arguments into options and the rest, for tools where what follows the first plain word
/// belongs to the program. `valued` are options whose value is the next word.
fn options<'a>(args: &'a [String], valued: &[&str]) -> (&'a [String], &'a [String]) {
    let mut i = 0;
    while let Some(arg) = args.get(i) {
        if arg == "--" || !arg.starts_with('-') {
            break;
        }
        i += if valued.contains(&&arg[..]) { 2 } else { 1 };
    }
    args.split_at(i.min(args.len()))
}

fn words(parts: &[&[String]]) -> Vec<String> {
    parts.concat()
}

fn cargo(name: &str, args: &[String]) -> Option<Program> {
    const GLOBAL: &[&str] = &["--color", "--config", "-Z", "-C"];
    const VALUED: &[&str] = &[
        "-p",
        "--package",
        "--bin",
        "--example",
        "-F",
        "--features",
        "--profile",
        "--target",
        "--target-dir",
        "--manifest-path",
        "--lockfile-path",
        "-j",
        "--jobs",
        "--color",
        "--config",
        "--message-format",
        "-Z",
    ];
    let toolchain = args.iter().take_while(|a| a.starts_with('+')).count();
    let (toolchain, args) = args.split_at(toolchain);
    let (global, args) = options(args, GLOBAL);
    let (sub, args) = args.split_first()?;
    if sub != "run" && sub != "r" {
        return None;
    }
    let (given, rest) = options(args, VALUED);
    let name = &[name.to_string()][..];
    let has = |o: &str| global.iter().chain(given).any(|a| a == o);
    let mut build = words(&[name, toolchain, global, &["build".into()], given]);
    let listed = !given.iter().any(|a| a.starts_with("--message-format"));
    if listed {
        build.push("--message-format=json-render-diagnostics".into());
    }
    // The build has said it all.
    let quiet = if has("-q") || has("--quiet") { vec![] } else { vec!["--quiet".to_string()] };
    let run = words(&[name, toolchain, global, &["run".into()], &quiet, given, rest]);
    Some(Program { build, run, makes: if listed { Makes::Listed } else { Makes::Inside } })
}

fn go(name: &str, args: &[String]) -> Option<Program> {
    const VALUED: &[&str] = &[
        "C",
        "p",
        "asmflags",
        "buildmode",
        "compiler",
        "covermode",
        "coverpkg",
        "gccgoflags",
        "gcflags",
        "installsuffix",
        "ldflags",
        "mod",
        "modfile",
        "overlay",
        "pgo",
        "pkgdir",
        "tags",
        "toolexec",
    ];
    let args = args.strip_prefix(&["run".to_string()][..])?;
    let valued: Vec<String> =
        VALUED.iter().flat_map(|v| [format!("-{v}"), format!("--{v}")]).collect();
    let valued: Vec<&str> = valued.iter().map(String::as_str).collect();
    let (given, rest) = options(args, &valued);
    let files = rest.iter().take_while(|a| a.ends_with(".go")).count();
    let (what, rest) = rest.split_at(files.max(1).min(rest.len()));
    // Another module at a version is nobody's work here, and -exec is for `go run` alone.
    if what.iter().any(|w| w.contains('@') || w == "--")
        || given.iter().any(|g| g.trim_start_matches('-').starts_with("exec"))
    {
        return None;
    }
    let out = format!("{BESIDE}/program");
    let start = [name, "build"].map(String::from);
    let build = words(&[&start, given, &["-o".into(), out.clone()], what]);
    Some(Program { build, run: words(&[&[out], rest]), makes: Makes::Beside })
}

fn swift(name: &str, args: &[String]) -> Option<Program> {
    const VALUED: &[&str] = &[
        "-c",
        "--configuration",
        "--package-path",
        "--scratch-path",
        "--triple",
        "--sdk",
        "-j",
        "--jobs",
        "-Xswiftc",
        "-Xcc",
        "-Xlinker",
    ];
    let args = args.strip_prefix(&["run".to_string()][..])?;
    let (given, rest) = options(args, VALUED);
    let build = words(&[&[name, "build"].map(String::from), given]);
    let run = words(&[&[name, "run", "--skip-build"].map(String::from), given, rest]);
    Some(Program { build, run, makes: Makes::Inside })
}

fn zig(name: &str, args: &[String]) -> Option<Program> {
    let [build, run, ..] = args else { return None };
    if build != "build" || run != "run" {
        return None;
    }
    let run = words(&[&[name.to_string()], args]);
    Some(Program { build: vec![name.into(), "build".into()], run, makes: Makes::Inside })
}

/// Whether the project is one for a C compiler. With `make dev` many others start a web server.
fn compiles(files: &Names) -> bool {
    !files.contains("package.json")
        && files.iter().any(|p| {
            let end = p.rsplit('.').next().unwrap_or_default();
            matches!(end, "c" | "cc" | "cpp" | "cxx" | "m" | "mm")
        })
}

/// `make run` builds and starts in one. What `make` alone does comes before it.
fn make(name: &str, args: &[String]) -> Result<Option<Program>> {
    const VALUED: &[&str] = &["-C", "-f", "-I", "-o", "-W"];
    let mut goals = Vec::new();
    let mut given = Vec::new();
    let mut args = args.iter();
    while let Some(arg) = args.next() {
        if arg.starts_with('-') || arg.contains('=') {
            given.push(arg.clone());
            if VALUED.contains(&&arg[..]) {
                given.extend(args.next().cloned());
            }
        } else {
            goals.push(arg.clone());
        }
    }
    let [goal] = &goals[..] else { return Ok(None) };
    let name = [name.to_string()];
    // `make` may stand for the same or for a help text. Then it has to be said.
    let script = concat!(
        r#"first=$("$@" -pn 2>/dev/null | sed -n 's/^.DEFAULT_GOAL := //p')
case "$first" in
"$GOAL" | help | run | "") echo "cfork dev: which target builds it? For example: "#,
        cfork!(),
        r#" dev merged --build 'make app' -- ./app" >&2; exit 2 ;;
esac
exec "$@""#
    );
    let goal = goal.replace('\'', "");
    let script = format!("GOAL='{goal}'\n{script}");
    let start = ["sh", "-c", &script, "make"].map(String::from);
    let run = words(&[&name, &given, &goals]);
    Ok(Some(Program { build: words(&[&start, &name, &given]), run, makes: Makes::Inside }))
}

/// A command such as `./build/app` that is not in the project: what makes it, going by the
/// project's build files.
fn product(name: &str, command: &[String], files: &Names) -> Option<Program> {
    let path = name.strip_prefix("./").unwrap_or(name);
    let (dir, below) = path.split_once('/').unwrap_or(("", path));
    if !name.contains('/')
        || name.starts_with('/')
        || name.starts_with("../")
        || files.contains(path)
        || matches!(dir, "node_modules" | ".venv" | "venv" | "vendor")
        || !path.chars().all(|c| c.is_alphanumeric() || "/._-+".contains(c))
    {
        return None;
    }
    let has = |p: &str| files.contains(p);
    let release = path.contains("/release/");
    let mut makes = Makes::Inside;
    let build = if has("Cargo.toml") && dir == "target" {
        makes = Makes::Listed;
        let mode = if release { " --release" } else { "" };
        let all = format!("cargo build{mode} --message-format=json-render-diagnostics");
        all.split(' ').map(String::from).collect()
    } else if has("Package.swift") && dir == ".build" {
        shell(if release { "swift build -c release" } else { "swift build" })
    } else if has("build.zig") && dir == "zig-out" {
        shell("zig build")
    } else if has("CMakeLists.txt") && !dir.is_empty() {
        let jobs = std::thread::available_parallelism().map_or(2, |n| n.get());
        shell(&format!("cmake -S . -B {dir} && cmake --build {dir} --parallel {jobs}"))
    } else if ["Makefile", "makefile", "GNUmakefile"].into_iter().any(has) {
        // Not every file has a rule of its own name.
        shell(&format!("if make -n {path} >/dev/null 2>&1; then make {path}; else make; fi"))
    } else if has("go.mod") {
        let name = below.rsplit('/').next().unwrap_or(below);
        let main = format!("cmd/{name}/");
        let cmd = files.iter().any(|p| p.starts_with(&main));
        let what = if cmd { format!("./cmd/{name}") } else { ".".into() };
        shell(&format!("go build -o {path} {what}"))
    } else {
        return None;
    };
    Some(Program { build, run: command.to_vec(), makes })
}

/// What to say to somebody whose command is not known to build anything.
pub fn hint(command: &[String], files: &Names) -> Option<&'static str> {
    let name = command.first()?.rsplit('/').next()?;
    let native = ["Cargo.toml", "go.mod", "CMakeLists.txt", "Package.swift", "build.zig"];
    let native = native.iter().any(|p| files.contains(*p)) || compiles(files);
    (native
        && !files.contains("package.json")
        && matches!(name, "make" | "gmake" | "just" | "task" | "ninja" | "cmake"))
    .then_some(concat!(
        "this command starts once. To build and start it again after changes: ",
        cfork!(),
        " dev merged --build '<command>' -- <program>",
    ))
}

// ---- the result ----

/// What a build has made, by content. Files that have not been written again are not read again.
#[derive(Default)]
pub struct Made {
    seen: BTreeMap<PathBuf, ((u64, i64, i64), String)>,
}

impl Made {
    /// Changes whenever the program is another one. `None` if it is missing.
    pub fn look(
        &mut self,
        program: &Program,
        listed: &[PathBuf],
        root: &Path,
        files: &Files,
    ) -> Option<String> {
        let start = &program.run[0];
        let path = start.strip_prefix("./").unwrap_or(start);
        let inside = start.contains('/') && !start.starts_with('/') && !files.contains_key(path);
        let all = match program.makes {
            Makes::Listed if !listed.is_empty() => listed.to_vec(),
            Makes::Beside => vec![start.into()],
            _ => {
                let library = |p: &Path| {
                    let name = p.file_name().unwrap_or_default().to_string_lossy();
                    name.contains(".so") || name.ends_with(".dylib")
                };
                let mut all = products(root, files);
                if inside {
                    // With the libraries it may load.
                    all.retain(|p| library(p));
                    all.push(root.join(path));
                }
                all
            }
        };
        let mut text = String::new();
        if program.makes == Makes::Unknown && !inside {
            for (path, file) in files.iter().filter(|(p, _)| !p.ends_with(".md")) {
                text.push_str(&format!("{path} {}\n", util::hash(&file.0)));
            }
        }
        let mut seen = BTreeMap::new();
        for path in all {
            let Ok(meta) = path.metadata() else {
                if inside && path == root.join(start.strip_prefix("./").unwrap_or(start)) {
                    return None;
                }
                continue;
            };
            let state = (meta.len(), meta.mtime(), meta.mtime_nsec());
            let hash = match self.seen.remove(&path) {
                Some((old, hash)) if old == state => hash,
                _ => util::hash(&fs::read(&path).ok()?),
            };
            text.push_str(&format!("{} {hash}\n", path.display()));
            seen.insert(path, (state, hash));
        }
        self.seen = seen;
        Some(util::hash(text.as_bytes()))
    }
}

/// Files in the served directory that are not from the view.
fn products(root: &Path, files: &Files) -> Vec<PathBuf> {
    let mut found = Vec::new();
    let mut todo = vec![PathBuf::new()];
    while let Some(dir) = todo.pop() {
        for entry in fs::read_dir(root.join(&dir)).into_iter().flatten().flatten() {
            let path = dir.join(entry.file_name());
            let Ok(kind) = entry.file_type() else { continue };
            if kind.is_dir() {
                if !matches!(entry.file_name().to_str(), Some("node_modules" | ".git")) {
                    todo.push(path);
                }
            } else if kind.is_file() && path.to_str().is_some_and(|p| !files.contains_key(p)) {
                found.push(root.join(path));
            }
        }
    }
    found.sort();
    found
}

// ---- what went wrong ----

/// Something to repair, with its place if that is in the view. Line 0 if it has none.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Fault {
    pub path: String,
    pub line: usize,
    pub text: String,
    /// The code in question and what the compiler says to it.
    pub more: Vec<String>,
}

/// Files a build can fail in before the rest is left out. One mistake often breaks many.
const MOST: usize = 5;

/// Finds the file of the view that a compiler means. It may run in a directory below, or name it
/// by its full path.
fn resolve(root: &Path, files: &Files, path: &str) -> Option<String> {
    let path = path.strip_prefix(root.to_str()?).unwrap_or(path).trim_start_matches('/');
    let mut path = path;
    while let Some(rest) = path.strip_prefix("./").or(path.strip_prefix("../")) {
        path = rest;
    }
    if files.contains_key(path) {
        return Some(path.into());
    }
    let end = format!("/{path}");
    let mut fits = files.keys().filter(|p| p.ends_with(&end));
    let one = fits.next()?;
    fits.next().is_none().then(|| one.clone())
}

/// "path:line:column: rest", with or without the column. A path can have colons in it, too.
fn placed(line: &str) -> Option<(&str, usize, &str)> {
    for (i, _) in line.match_indices(':') {
        let rest = &line[i + 1..];
        let end = rest.find(|c: char| !c.is_ascii_digit()).unwrap_or(rest.len());
        let Ok(n) = rest[..end].parse::<usize>() else { continue };
        let rest = &rest[end..];
        let Some(rest) = rest.strip_prefix(':') else {
            return rest.is_empty().then_some((&line[..i], n, rest));
        };
        let column = rest.find(|c: char| !c.is_ascii_digit()).unwrap_or(rest.len());
        let rest = match rest[column..].strip_prefix(':') {
            Some(after) if column > 0 => after,
            None if column == rest.len() => "",
            _ => rest,
        };
        return Some((&line[..i], n, rest.trim_start()));
    }
    None
}

/// What a failed build complains about: one fault per file, the first in each. Never empty.
pub fn faults(output: &[String], root: &Path, files: &Files) -> Vec<Fault> {
    let find = |path: &str| resolve(root, files, path);
    let mut found: Vec<Fault> = Vec::new();
    // Errors without a place in the view, such as the linker's.
    let mut loose: Option<Fault> = None;
    let mut add = |fault: Fault| {
        if found.len() < MOST && !found.iter().any(|f| f.path == fault.path) {
            found.push(fault);
        }
    };
    let code = |from: usize| {
        let lines = output.iter().skip(from);
        // "12 | let x" and "   |    ^^^", or the bare line of older Swift and Clang.
        let lines = lines.take_while(|l| {
            let t = l.trim_start();
            t.starts_with(|c: char| c.is_ascii_digit() || c == '|') && t.contains('|')
        });
        let bare = |l: &&String| l.trim() != "|";
        lines.filter(bare).take(4).map(|l| l.chars().take(160).collect()).collect::<Vec<String>>()
    };
    for (i, line) in output.iter().enumerate() {
        let next = |n: usize| output.get(i + n).map(|l| l.trim()).unwrap_or_default();
        // Rust puts the place below.
        if let Some(title) = line.strip_prefix("error").filter(|r| r.starts_with([':', '['])) {
            if title.starts_with(": could not compile") || title.starts_with(": aborting due to") {
                continue;
            }
            let block = output.iter().enumerate().skip(i + 1);
            let block = block.take_while(|(_, l)| {
                !l.starts_with("error") && !l.starts_with("warning") && !l.trim().is_empty()
            });
            let place = block.clone().find_map(|(n, l)| {
                let at =
                    l.trim_start().strip_prefix("--> ").or(l.trim_start().strip_prefix("::: "));
                let (path, line, _) = placed(at?.trim())?;
                Some((find(path)?, line, n))
            });
            if let Some((path, number, n)) = place {
                add(Fault { path, line: number, text: line.clone(), more: code(n + 1) });
            } else if loose.is_none() {
                // "Caused by:" and the like follow after empty lines.
                let after = output[i + 1..].iter().map(|l| l.trim());
                let after = after.filter(|l| {
                    !l.is_empty() && !l.starts_with("note: ") && !l.starts_with("= note:  \"")
                });
                let undefined = output[i + 1..].iter().find(|l| l.contains("undefined "));
                let more = match undefined {
                    Some(l) => vec![l.trim().chars().take(300).collect()],
                    None => after.take(3).map(|l| l.chars().take(200).collect()).collect(),
                };
                loose = Some(Fault { text: line.clone(), more, ..Fault::default() });
            }
            continue;
        }
        if let Some(rest) = line.strip_prefix("CMake Error at ")
            && let Some((path, number, _)) = placed(rest.split(" (").next().unwrap_or(rest))
            && let Some(path) = find(path)
        {
            let said = output[i + 1..].iter().map(|l| l.trim()).filter(|l| !l.is_empty());
            let text = said.take(2).collect::<Vec<_>>().join(" ");
            add(Fault { path, line: number, text, more: vec![] });
            continue;
        }
        let bare = line.strip_prefix("vet: ").unwrap_or(line);
        // TypeScript: src/a.ts(3,5): error TS2322: …
        let typescript = bare.split_once("): error ").and_then(|(at, text)| {
            let (path, place) = at.rsplit_once('(')?;
            Some((path, place.split(',').next()?.parse().ok()?, text))
        });
        let undefined =
            line.contains("undefined reference to") || line.contains("undefined symbol");
        if let Some((path, number, rest)) = typescript.or_else(|| placed(bare)) {
            let error = |r: &str| r.starts_with("error") || r.starts_with("fatal error");
            // Go says no more than the place. Make says "*** missing separator".
            let go = path.ends_with(".go") || path.ends_with("go.mod") || path.ends_with("go.work");
            let go = go && !rest.starts_with("warning") && !rest.starts_with("note");
            let make = rest.starts_with("*** ");
            let sure = typescript.is_some() || error(rest) || error(rest.trim_start_matches("- "));
            if (sure || go || make || undefined)
                && !rest.is_empty()
                && let Some(path) = find(path.trim_start())
            {
                // Make ends with one about itself after every error.
                if !(make && rest.contains("] Error ")) {
                    let rest = rest
                        .rsplit_once("): undefined ")
                        .map_or(rest, |_| &rest[rest.find("undefined ").unwrap_or(0)..]);
                    let more = code(i + 1);
                    add(Fault { path, line: number, text: rest.into(), more });
                }
                continue;
            }
        }
        if undefined {
            // "In function `main':" is on the line before, with no line number.
            let text = line.rsplit_once("): ").map_or(&line[..], |x| x.1).trim().to_string();
            let place = line.split(":(").next().and_then(find);
            let fault = Fault { path: place.unwrap_or_default(), line: 0, text, more: vec![] };
            loose = loose.or(Some(fault));
        } else if loose.is_none()
            && (line.starts_with("fatal error: ") || line.contains(": error: "))
            && !line.contains("linker command failed")
            && !line.contains("ld returned")
        {
            let more = Some(next(1)).filter(|l| !l.is_empty()).map(String::from);
            loose = Some(Fault {
                text: line.clone(),
                more: more.into_iter().collect(),
                ..Fault::default()
            });
        }
    }
    if found.is_empty() {
        // Any other tool that names a place next to the word.
        let has = |p: &str| files.contains_key(p);
        let shown = format!("{}/", root.display());
        for line in output {
            let lower = line.to_lowercase();
            let line = line.replace(&shown, "");
            if lower.contains("error")
                && !lower.contains("warning")
                && let Some((path, number)) = health::location(&line, &has)
            {
                let text = line.trim().to_string();
                found.push(Fault { path: path.into(), line: number, text, more: vec![] });
                break;
            }
        }
    }
    if found.is_empty() {
        found.push(loose.unwrap_or_else(|| {
            let last = output.iter().rev().map(|l| l.trim()).filter(|l| !l.is_empty());
            let noise = |l: &&str| !l.starts_with("make: ***") && !l.starts_with("ninja: ");
            let text = last.clone().find(noise).or(last.clone().next()).unwrap_or_default();
            Fault { text: text.into(), ..Fault::default() }
        }));
    }
    for fault in &mut found {
        fault.text = fault.text.chars().take(300).collect();
    }
    found
}

/// Whether somebody ended it, by closing its window or with a signal, or it did its work.
pub fn ended_well(status: ExitStatus) -> bool {
    status.success() || matches!(status.signal(), Some(libc::SIGTERM | libc::SIGINT | libc::SIGHUP))
}

/// How a program ended, for people.
pub fn how(status: ExitStatus) -> String {
    let name = |s: i32| match s {
        libc::SIGSEGV => " (segmentation fault)",
        libc::SIGABRT => " (aborted)",
        libc::SIGFPE => " (arithmetic error)",
        libc::SIGILL => " (illegal instruction)",
        libc::SIGBUS => " (bus error)",
        libc::SIGKILL => " (killed)",
        _ => "",
    };
    match (status.code(), status.signal()) {
        (Some(code), _) => format!("exit code {code}"),
        (_, Some(s)) => format!("signal {s}{}", name(s)),
        _ => status.to_string(),
    }
}

/// What a program died of, from the last lines it printed.
pub fn crash(
    status: ExitStatus,
    after: Duration,
    lines: &[&str],
    root: &Path,
    files: &Files,
) -> Fault {
    let find = |path: &str| resolve(root, files, path);
    let below = |i: usize| lines.get(i + 1).copied().unwrap_or_default();
    // Go and the sanitizers list the calls below, innermost first.
    let called = |i: usize| {
        lines[i + 1..].iter().find_map(|l| {
            let l = l.split(" +0x").next()?;
            let at = l.rsplit_once(' ').map_or(l, |x| x.1);
            let (path, n, _) = placed(at).or_else(|| placed(l))?;
            Some((find(path)?, n))
        })
    };
    let mut fault = Fault::default();
    for (i, line) in lines.iter().enumerate().rev() {
        let (place, text) = if let Some((_, at)) = line.split_once("panicked at ") {
            let place = placed(at.trim_end_matches(':')).and_then(|(p, n, _)| Some((find(p)?, n)));
            (place, below(i).to_string())
        } else if line.starts_with("panic: ") || line.starts_with("fatal error: ") {
            (called(i), line.to_string())
        } else if line.contains("ERROR: AddressSanitizer: ") || line.contains(": runtime error: ") {
            let here = placed(line).and_then(|(p, n, _)| Some((find(p)?, n)));
            let text = line.split_once("ERROR: ").or(line.split_once("runtime error: "));
            (here.or_else(|| called(i)), text.map_or(*line, |x| x.1).to_string())
        } else if line.contains(": Assertion ") || line.contains(": Fatal error: ") {
            // "app: main.c:12: main: Assertion `x' failed."
            let at = line.split_once(": ").map_or(*line, |x| x.1);
            let place = placed(line).and_then(|(p, n, _)| Some((find(p)?, n)));
            let place = place.or_else(|| placed(at).and_then(|(p, n, _)| Some((find(p)?, n))));
            let text = line.find("Assertion ").or(line.find("Fatal error: "));
            (place, line[text.unwrap_or(0)..].to_string())
        } else if let Some(what) = line.strip_prefix("what():") {
            (None, what.trim().to_string())
        } else {
            continue;
        };
        (fault.path, fault.line) = place.unwrap_or_default();
        fault.text = text.chars().take(300).collect();
        break;
    }
    let seconds = after.as_secs_f64();
    let when =
        if seconds < 60.0 { format!(", {seconds:.1} s after its start") } else { String::new() };
    let how = format!("{}{when}", how(status));
    if fault.text.is_empty() {
        fault.text = how;
        if let Some(last) = lines.iter().rev().find(|l| !l.is_empty()) {
            fault.text.push_str(&format!(": {}", last.chars().take(200).collect::<String>()));
        }
    } else {
        fault.text.push_str(&format!(", {how}"));
    }
    fault
}

/// Programs that Cargo says it has built, in a line of its JSON.
pub fn listed(line: &str) -> Option<PathBuf> {
    let line: Value = serde_json::from_str(line).ok()?;
    line["executable"].as_str().map(PathBuf::from)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::Arc;

    fn plan(command: &str, files: &[&str]) -> Option<(String, String)> {
        let command: Vec<String> = command.split(' ').map(String::from).collect();
        let files: Names = files.iter().map(|f| f.to_string()).collect();
        let found = Program::find(&command, None, &files).unwrap()?.with_out(Path::new("/o"));
        Some((found.build.join(" "), found.run.join(" ")))
    }

    #[test]
    fn commands_that_build() {
        let same = |command: &str, build: &str, run: &str| {
            let json = " --message-format=json-render-diagnostics";
            let (b, r) = plan(command, &[]).unwrap_or_else(|| panic!("{command}"));
            assert_eq!((b.replace(json, ""), r), (build.into(), run.into()), "{command}");
        };
        same("cargo run", "cargo build", "cargo run --quiet");
        same(
            "cargo run -p game --release level 2",
            "cargo build -p game --release",
            "cargo run --quiet -p game --release level 2",
        );
        same("cargo +nightly r -q -- -v", "cargo +nightly build -q", "cargo +nightly run -q -- -v");
        same(
            "mise exec -- cargo run",
            "mise exec -- cargo build",
            "mise exec -- cargo run --quiet",
        );
        same("env A=b cargo run", "env A=b cargo build", "env A=b cargo run --quiet");
        same("go run . serve", "go build -o /o/program .", "/o/program serve");
        same(
            "go run -tags x -race main.go b.go c",
            "go build -tags x -race -o /o/program main.go b.go",
            "/o/program c",
        );
        same(
            "swift run -c release App",
            "swift build -c release",
            "swift run --skip-build -c release App",
        );
        same("zig build run", "zig build", "zig build run");
        for other in ["cargo test", "cargo watch -x run", "go run a.b/c@latest", "npm run dev"] {
            assert_eq!(plan(other, &[]), None, "{other}");
        }
    }

    #[test]
    fn programs_that_something_in_the_project_makes() {
        let build = |command: &str, files: &[&str]| plan(command, files).map(|p| p.0);
        let has = |command: &str, files: &[&str], part: &str| {
            let build = build(command, files).unwrap_or_else(|| panic!("{command}"));
            assert!(build.contains(part), "{build}");
        };
        has("./target/release/app", &["Cargo.toml"], "cargo build --release");
        has("./build/app -v", &["CMakeLists.txt"], "cmake -S . -B build && cmake --build build");
        has("./app", &["Makefile", "main.c"], "then make app; else make; fi");
        has("./bin/api", &["go.mod", "cmd/api/main.go"], "go build -o bin/api ./cmd/api");
        has("make run", &["Makefile", "main.c"], "DEFAULT_GOAL");
        // These are servers as before, or files of the project.
        for (command, files) in [
            ("make dev", &["Makefile", "package.json", "a.c"][..]),
            ("make dev", &["Makefile", "app.py"]),
            ("./node_modules/.bin/next dev", &["Makefile"]),
            ("./run.sh", &["Makefile", "run.sh"]),
            ("node server.js", &["Makefile"]),
        ] {
            assert_eq!(build(command, files), None, "{command}");
        }
    }

    fn view(names: &[&str]) -> Files {
        names.iter().map(|n| (n.to_string(), Arc::new((vec![], false)))).collect()
    }

    fn found(text: &str) -> Vec<(String, usize, String)> {
        let files = view(&[
            "src/main.rs",
            "src/lib2.rs",
            "a.c",
            "b.h",
            "main.go",
            "Cargo.toml",
            "Makefile",
            "CMakeLists.txt",
            "web/a.ts",
            "Sources/App/main.swift",
            "go.mod",
        ]);
        let lines: Vec<String> = text.lines().map(String::from).collect();
        let all = faults(&lines, Path::new("/s/app"), &files);
        all.into_iter().map(|f| (f.path, f.line, f.text)).collect()
    }

    #[test]
    fn what_compilers_say() {
        let one = |text: &str, path: &str, line: usize, said: &str| {
            assert_eq!(found(text), [(path.into(), line, said.into())], "{text}");
        };
        // Rust, with a warning before it.
        let rust = "warning: unused variable: `a`\n --> src/main.rs:2:17\n  |\n\n\
                    error[E0425]: cannot find value `y` in this scope\n --> src/lib2.rs:1:27\n  |\n\
                    1 | pub fn f(x: i32) -> i32 { y }\n  |                           ^ not found\n\n\
                    error[E0308]: mismatched types\n --> src/main.rs:2:55\n  |\n2 | f(\"a\")\n\n\
                    error: could not compile `w` (bin \"w\") due to 2 previous errors\n";
        assert_eq!(
            found(rust),
            [
                (
                    "src/lib2.rs".into(),
                    1,
                    "error[E0425]: cannot find value `y` in this scope".into()
                ),
                ("src/main.rs".into(), 2, "error[E0308]: mismatched types".into()),
            ]
        );
        let lines: Vec<String> = rust.lines().map(String::from).collect();
        let first = &faults(&lines, Path::new("/s/app"), &view(&["src/lib2.rs"]))[0];
        assert_eq!(first.more.len(), 2);
        assert!(first.more[1].ends_with("^ not found"));
        one(
            "error: failed to parse manifest at `/s/app/Cargo.toml`\n\nCaused by:\n  no targets",
            "",
            0,
            "error: failed to parse manifest at `/s/app/Cargo.toml`",
        );
        // C, where the header is not to blame for being included.
        let c = "In file included from a.c:1:\nb.h:2:18: warning: no semicolon at end of struct\n\
                 a.c:2:26: error: too few arguments to function 'foo'\n    2 | foo(1);\n      | ^~~\n\
                 b.h:1:5: note: declared here\nmake: *** [Makefile:3: app] Error 1";
        one(c, "a.c", 2, "error: too few arguments to function 'foo'");
        one(
            "/s/app/a.c:3:10: fatal error: x.h: No such file",
            "a.c",
            3,
            "fatal error: x.h: No such file",
        );
        one("../../a.c:3:10: error: no", "a.c", 3, "error: no");
        one(
            "Makefile:3: *** missing separator.  Stop.",
            "Makefile",
            3,
            "*** missing separator.  Stop.",
        );
        one(
            "/usr/bin/ld: /tmp/c.o: in function `main':\n/s/app/a.c:1:(.text+0xa): undefined \
             reference to `foo'\ncollect2: error: ld returned 1 exit status",
            "a.c",
            1,
            "undefined reference to `foo'",
        );
        one(
            "/usr/bin/ld: /tmp/c.o: in function `main':\nc.c:(.text+0x15): undefined reference to \
             `foo'\nclang: error: linker command failed with exit code 1",
            "",
            0,
            "undefined reference to `foo'",
        );
        one(
            "CMake Error at CMakeLists.txt:5 (add_executable):\n  Cannot find source file:\n\n    a.c",
            "CMakeLists.txt",
            5,
            "Cannot find source file: a.c",
        );
        one(
            "# g\n./main.go:3:19: declared and not used: x",
            "main.go",
            3,
            "declared and not used: x",
        );
        one(
            "go: errors parsing go.mod:\ngo.mod:3: unknown directive: x",
            "go.mod",
            3,
            "unknown directive: x",
        );
        one(
            "/s/app/Sources/App/main.swift:3:5: error: cannot find 'x' in scope\nx()\n^",
            "Sources/App/main.swift",
            3,
            "error: cannot find 'x' in scope",
        );
        one("web/a.ts(3,5): error TS2322: Type 'x'", "web/a.ts", 3, "TS2322: Type 'x'");
        // Nothing to go by but the end.
        one("doing things\nno such tool\nmake: *** [x] Error 1", "", 0, "no such tool");
        // One file breaks many.
        assert_eq!(found("a.c:1:1: error: x\na.c:2:1: error: y\nb.h:1:1: error: z").len(), 2);
    }

    #[test]
    fn what_a_program_died_of() {
        let files = view(&["src/main.rs", "main.go", "a.c"]);
        let of = |raw: i32, text: &str| {
            let lines: Vec<&str> = text.lines().map(str::trim).collect();
            let status = ExitStatus::from_raw(raw);
            let f = crash(status, Duration::from_millis(200), &lines, Path::new("/s/app"), &files);
            (f.path, f.line, f.text)
        };
        let code = |c: i32| c << 8;
        assert_eq!(
            of(
                code(101),
                "hi\n\nthread 'main' (7) panicked at src/main.rs:1:55:\nindex out of \
                           bounds\nnote: run with `RUST_BACKTRACE=1`"
            ),
            (
                "src/main.rs".into(),
                1,
                "index out of bounds, exit code 101, 0.2 s after its start".into()
            )
        );
        let go = "panic: assignment to entry in nil map\n\ngoroutine 1 [running]:\nmain.main()\n\
                  \t/s/app/main.go:2 +0x28";
        let (path, line, text) = of(code(2), go);
        assert_eq!((&path[..], line), ("main.go", 2));
        assert!(text.starts_with("panic: assignment to entry in nil map, exit code 2"), "{text}");
        let (path, line, text) = of(6, "app: a.c:12: main: Assertion `x' failed.");
        assert_eq!((&path[..], line), ("a.c", 12));
        assert!(text.starts_with("Assertion `x' failed., signal 6 (aborted)"), "{text}");
        let asan = "==1==ERROR: AddressSanitizer: heap-use-after-free on address 0x1\n\
                    READ of size 4\n    #0 0x5 in main /s/app/a.c:4:3";
        assert_eq!(of(code(1), asan).1, 4);
        let what = "terminate called after throwing an instance of 'E'\n  what():  no file";
        assert!(of(6, what).2.starts_with("no file, signal 6"));
        assert_eq!(of(11, "").2, "signal 11 (segmentation fault), 0.2 s after its start");
        assert_eq!(of(code(1), "port in use").2, "exit code 1, 0.2 s after its start: port in use");
        assert!(ended_well(ExitStatus::from_raw(15)) && !ended_well(ExitStatus::from_raw(9)));
    }
}
