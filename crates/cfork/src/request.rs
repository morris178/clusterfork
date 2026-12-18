//! How an agent asks for a change: the commands, and what the daemon does with them.
//!
//! The daemon makes the change in the log, under the name of whoever asked, and writes the folder
//! from there, as it does when it merges. So the watcher finds nothing that it has to explain.

mod patch;

use crate::builds::{self, Kept};
use crate::client;
use crate::commands::{NO_SESSION, Reply, say};
use crate::core::{Core, apply_tool, moves};
use crate::git_out::{export, land_files, write_tree};
use crate::lacking::some;
use crate::landing;
use crate::model::{self, Change};
use crate::relay::{self, CFORK, cfork};
use crate::repo::{Repo, output};
use crate::store::Meta;
use crate::tree::Tree;
use crate::util::{self, plural};
use anyhow::{Context, Result, anyhow, bail, ensure};
use cfork_core::{Actor, At, FileId, Id, Role};
use clap::Subcommand;
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use std::collections::{BTreeMap, BTreeSet};
use std::fs;
use std::io::{IsTerminal, Read};
use std::os::unix::fs::PermissionsExt;
use std::os::unix::process::ExitStatusExt;
use std::path::{Component, Path, PathBuf};
use std::process::{Command, ExitCode};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};

const START: &str = "<<<<<<< SEARCH";
const MIDDLE: &str = "=======";
const END: &str = ">>>>>>> REPLACE";

const BLOCKS: &str = "\
Without --old and --new, one or more blocks on standard input say what to replace:

<<<<<<< SEARCH
old lines
=======
new lines
>>>>>>> REPLACE

Both parts are whole lines. The old ones have to be in the file exactly once, or use --all. Without
new lines the old ones are deleted. Each block works on what the one before it has left, and either
all of them are done or none. For lines that are markers themselves use --old and --new.";

/// The copies that commands run in have this name among the builds that are kept, see `builds.rs`.
/// Checks have others, so neither waits for the other.
const COPY: &str = "request";

/// How long a run can be under way. What is older belongs to one that was killed.
const LONGEST: i64 = 7 * 24 * 3600 * 1000;

#[derive(Subcommand)]
pub enum Cmd {
    /// Replace text in a file: `--old` and `--new`, or blocks on standard input
    #[command(after_help = BLOCKS)]
    Edit {
        file: PathBuf,
        /// Text to replace, as it is in the file
        #[arg(long, requires = "new", allow_hyphen_values = true)]
        old: Option<String>,
        /// Text to put there
        #[arg(long, requires = "old", allow_hyphen_values = true)]
        new: Option<String>,
        /// Every place where it is, not just one
        #[arg(long)]
        all: bool,
    },
    /// Write a whole file from standard input
    Write {
        file: PathBuf,
        /// Make it executable
        #[arg(long)]
        exec: bool,
    },
    /// Delete files
    Rm {
        #[arg(required = true)]
        files: Vec<PathBuf>,
        /// Folders with everything in them
        #[arg(short)]
        recursive: bool,
    },
    /// Move or rename a file or folder
    Mv {
        from: PathBuf,
        /// The new name, or a folder that is there to put it in
        to: PathBuf,
    },
    /// Run a command on a copy of everybody's work, and take over what it changes there as yours
    ///
    /// Also if the command fails, but not if it is killed. What Git ignores is not taken over.
    Run {
        /// Only say what it changed
        #[arg(long)]
        dry_run: bool,
        #[arg(last = true, required = true)]
        command: Vec<String>,
    },
    /// Called in front of every command of an agent
    #[command(hide = true)]
    Confine {
        root: PathBuf,
        #[arg(last = true, required = true)]
        command: Vec<String>,
    },
}

// ---- in the command's own process ----

pub fn run(repo: &Repo, here: &Path, command: Cmd) -> Result<ExitCode> {
    let here = here.canonicalize().with_context(|| here.display().to_string())?;
    let full = |file: &Path| -> Result<String> {
        Ok(here.join(file).to_str().context("a path that is not text")?.into())
    };
    let (name, args) = match command {
        Cmd::Edit { file, old, new, all } => {
            let edits = match old.zip(new) {
                Some((old, new)) => {
                    vec![json!({ "old_string": old, "new_string": new, "replace_all": all })]
                }
                None => {
                    let text = String::from_utf8(input(BLOCKS)?);
                    blocks(&text.context("the blocks have to be text in UTF-8")?, all)?
                }
            };
            ("edit", json!({ "path": full(&file)?, "edits": edits }))
        }
        Cmd::Write { file, exec } => {
            let usage = concat!(
                "give the content on standard input: `",
                cfork!(),
                " write FILE < content`"
            );
            let bytes = input(usage)?;
            let mut args = json!({ "path": full(&file)?, "executable": exec });
            match String::from_utf8(bytes) {
                Ok(text) => args["content"] = text.into(),
                // JSON has no bytes, so each one goes as the character with its number.
                Err(e) => {
                    let bytes = e.into_bytes();
                    args["bytes"] = bytes.into_iter().map(char::from).collect::<String>().into();
                }
            }
            ("write", args)
        }
        Cmd::Rm { files, recursive } => {
            let paths = files.iter().map(|f| full(f)).collect::<Result<Vec<_>>>()?;
            ("delete", json!({ "paths": paths, "recursive": recursive }))
        }
        Cmd::Mv { from, to } => ("move", json!({ "from": full(&from)?, "to": full(&to)? })),
        Cmd::Run { dry_run, command } => return run_on_copy(repo, &here, dry_run, &command),
        Cmd::Confine { .. } => unreachable!("handled in main"),
    };
    crate::print(&ask(repo, name, args)?.text);
    Ok(ExitCode::SUCCESS)
}

/// The daemon is told whether an agent's command asks, so that it never takes one for the person.
fn ask(repo: &Repo, name: &str, mut args: Value) -> Result<crate::daemon::Response> {
    args["confined"] = relay::is_confined(&repo.root).into();
    client::ask(repo, name, args)
}

fn input(usage: &str) -> Result<Vec<u8>> {
    let mut stdin = std::io::stdin();
    ensure!(!stdin.is_terminal(), "{usage}");
    let mut bytes = Vec::new();
    stdin.read_to_end(&mut bytes)?;
    Ok(bytes)
}

/// The blocks in a text, as edits. A marker only counts where it can come next, so a file may have
/// the others in it.
fn blocks(text: &str, all: bool) -> Result<Vec<Value>> {
    let wrong = |line: usize, what: &str| anyhow!("line {line} of the input: {what}\n\n{BLOCKS}");
    let is = |line: &str, marker: &str| line.strip_suffix('\n').unwrap_or(line) == marker;
    let mut out = Vec::new();
    let mut lines = text.split_inclusive('\n').zip(1..);
    while let Some((line, at)) = lines.next() {
        if line.trim().is_empty() {
            continue;
        }
        if !is(line, START) {
            return Err(wrong(at, &format!("a block starts with `{START}`")));
        }
        let mut until = |marker: &str| {
            let mut part = String::new();
            for (line, _) in lines.by_ref() {
                if is(line, marker) {
                    return Ok(part);
                }
                part.push_str(line);
            }
            Err(wrong(at, &format!("the block that starts here has no `{marker}`")))
        };
        let (old, new) = (until(MIDDLE)?, until(END)?);
        if old.is_empty() {
            return Err(wrong(at, "there are no old lines in the block that starts here"));
        }
        out.push(json!({
            "old_string": old, "new_string": new, "replace_all": all, "lines": true,
        }));
    }
    ensure!(!out.is_empty(), "nothing to replace was given.\n\n{BLOCKS}");
    Ok(out)
}

fn run_on_copy(repo: &Repo, here: &Path, dry: bool, command: &[String]) -> Result<ExitCode> {
    const NESTED: &str = "this runs in a copy already, so run the command itself";
    ensure!(!builds::is_kept(repo, here), NESTED);
    let words: Vec<String> = command.iter().map(|w| util::quoted(w)).collect();
    let (shown, argv) = match command {
        [one] => (one.clone(), vec!["sh", "-c", one.as_str()]),
        _ => (words.join(" "), command.iter().map(String::as_str).collect()),
    };
    // Who asks is settled now. The shell around this may look different when the command is done.
    let id = format!("{:013}-{}", util::now_ms(), std::process::id());
    let asked = ask(repo, "run_start", json!({ "id": id, "command": shown }))?.data;
    let short: String = shown.lines().next().unwrap_or_default().chars().take(80).collect();
    let who = format!("{}, who runs `{short}`", asked["by"].as_str().unwrap_or_default());
    let view = asked["view"].as_str().context("no view")?;
    let held = Kept::take(repo, COPY, view, &who, true)?;
    ensure!(held.lock.is_some(), NESTED);
    let dir = &held.path;
    let place = dir.to_str().context("a path that is not text")?;
    let publisher = (!dry).then(std::process::id);
    let ready = landing::prepare(
        repo,
        "run_prepare",
        &json!({ "id": id, "dir": place, "publisher": publisher }),
    )?;
    eprintln!("cfork: running on a copy of everybody's work, in {place}{}", ready.text);
    crate::give_modules(repo, dir);
    let root = Path::new(asked["root"].as_str().unwrap_or_default());
    let inside = here.strip_prefix(root).or_else(|_| here.strip_prefix(&repo.root));
    let at = dir.join(inside.unwrap_or(Path::new("")));
    // Git has no empty folders, and one that it ignores is not in the copy either.
    fs::create_dir_all(&at)?;

    // Ctrl-C is for the command. This stays to say what became of its changes.
    let stopped = Arc::new(AtomicBool::new(false));
    for signal in [signal_hook::consts::SIGINT, signal_hook::consts::SIGQUIT] {
        signal_hook::flag::register(signal, stopped.clone())?;
    }
    let mut child = Command::new(argv[0]);
    builds::environment(child.args(&argv[1..]), dir);
    let status = child.current_dir(&at).status().with_context(|| argv[0].to_string())?;
    // A shell says it with its exit code if what it ran was killed.
    let by_code = status.code().map(|c| c - 128).filter(|s| {
        let (int, quit, abort) = (libc::SIGINT, libc::SIGQUIT, libc::SIGABRT);
        [int, quit, abort, libc::SIGKILL, libc::SIGSEGV, libc::SIGTERM].contains(s)
    });
    let killed = status.signal().or(by_code);
    let killed = killed.or((stopped.load(Ordering::Relaxed) && !status.success()).then_some(2));
    if let Some(signal) = killed {
        eprintln!(
            "cfork: signal {signal} ended the command, so nothing that it changed was taken over"
        );
        return Ok(ExitCode::from(u8::try_from(128 + signal).unwrap_or(1)));
    }
    let done = ask(repo, "run_finish", json!({ "id": id, "dry": dry }));
    let done = done.with_context(|| format!("what the command changed is only in {place}"))?;
    let failed = match status.code() {
        Some(code) if code != 0 => format!("the command failed with exit code {code}; "),
        _ => String::new(),
    };
    eprintln!("cfork: {failed}{}", done.text);
    Ok(crate::code(status))
}

// ---- whole lines ----

/// The lines of a text without the empty one that a final line end leaves.
fn lines_of(text: &[u8]) -> Vec<&[u8]> {
    if text.is_empty() { vec![] } else { util::lines(text.strip_suffix(b"\n").unwrap_or(text)) }
}

/// A line as it is with the line ends of Windows or without.
fn plain(line: &[u8]) -> &[u8] {
    line.strip_suffix(b"\r").unwrap_or(line)
}

/// Where these lines are.
fn places(lines: &[&[u8]], old: &[&[u8]]) -> Vec<usize> {
    let (mut out, mut at) = (Vec::new(), 0);
    while !old.is_empty() && at + old.len() <= lines.len() {
        if lines[at..].iter().zip(old).all(|(a, b)| plain(a) == plain(b)) {
            out.push(at);
            at += old.len();
        } else {
            at += 1;
        }
    }
    out
}

/// As `util::apply_edit`, for whole lines. In a file with the line ends of Windows the new lines
/// get those.
pub fn replace_lines(text: &[u8], old: &[u8], new: &[u8], all: bool) -> Option<Vec<u8>> {
    let (lines, old, new) = (lines_of(text), lines_of(old), lines_of(new));
    let found = places(&lines, &old);
    if found.is_empty() || found.len() > 1 && !all {
        return None;
    }
    let put = |out: &mut Vec<u8>, lines: &[&[u8]], end: &[u8]| {
        for line in lines {
            out.extend_from_slice(line);
            out.extend_from_slice(end);
        }
    };
    let mut out = Vec::with_capacity(text.len());
    let mut done = 0;
    for at in found {
        put(&mut out, &lines[done..at], b"\n");
        if lines[at].ends_with(b"\r") {
            let new: Vec<&[u8]> = new.iter().map(|l| plain(l)).collect();
            put(&mut out, &new, b"\r\n");
        } else {
            put(&mut out, &new, b"\n");
        }
        done = at + old.len();
    }
    put(&mut out, &lines[done..], b"\n");
    if !text.ends_with(b"\n") {
        out.pop();
    }
    Some(out)
}

/// What is in the file of an old text that is not there as a whole.
fn nearly(text: &[u8], edit: &Value) -> String {
    let old = edit["old_string"].as_str().unwrap_or_default().as_bytes();
    let part = old.strip_suffix(b"\n").unwrap_or(old);
    if edit["lines"] == true && memchr::memmem::find(text, part).is_some() {
        return ". It is there as a part of longer lines, but a block has to give whole lines. Use \
                `--old` and `--new` for a part"
            .into();
    }
    let (lines, old) = (lines_of(text), lines_of(old));
    let same =
        |at: usize| lines[at..].iter().zip(&old).take_while(|(a, b)| plain(a) == plain(b)).count();
    let best =
        (0..lines.len()).map(|at| (same(at), at)).max_by_key(|&(n, at)| (n, lines.len() - at));
    let Some((n, at)) = best.filter(|&(n, _)| n > 0 && n < old.len()) else {
        return String::new();
    };
    let is = match lines.get(at + n) {
        Some(line) => format!("\"{}\"", util::show(line)),
        None => "the end of the file".into(),
    };
    format!(
        ". {} there from line {}, but then comes {is} and not \"{}\"",
        if n == 1 { "Its first line is".into() } else { format!("Its first {n} lines are") },
        at + 1,
        util::show(old[n])
    )
}

/// In how many places the old text of an edit is.
fn count(text: &[u8], edit: &Value) -> usize {
    let old = edit["old_string"].as_str().unwrap_or_default().as_bytes();
    if edit["lines"] == true {
        places(&lines_of(text), &lines_of(old)).len()
    } else {
        memchr::memmem::find_iter(text, old).count()
    }
}

// ---- in the daemon ----

/// Who asks, and for which branch. Without a key it is the person.
#[derive(Clone, Debug, Serialize, Deserialize)]
struct Who {
    key: Option<String>,
    name: String,
    branch: String,
}

impl Who {
    fn key(&self) -> Option<&str> {
        self.key.as_deref()
    }

    fn actor(&self) -> Actor {
        match self.key {
            Some(_) => model::agent(&self.name, &self.branch),
            None => {
                Actor { author: self.name.clone(), role: Role::Human, branch: self.branch.clone() }
            }
        }
    }
}

/// A command of `cfork run` that is under way. Kept on disk, as another daemon may be there when it
/// is done.
#[derive(Serialize, Deserialize)]
struct Run {
    id: String,
    who: Who,
    command: String,
    /// The harness's id of the tool call, if it is plain which one it is.
    call: Option<String>,
    /// What tells this log from one that has started anew since: positions mean nothing there.
    log: String,
    made: Option<Made>,
}

/// The copy that was made for it.
#[derive(Serialize, Deserialize)]
struct Made {
    /// The CLI that will send run_finish. Dry runs never publish.
    #[serde(default)]
    publisher: Option<crate::running::Process>,
    dir: PathBuf,
    /// What its author has in front of them.
    at: At,
    /// Files that were executable then.
    exec: BTreeSet<String>,
    /// Links and whatever else is in it that the log can't hold.
    odd: BTreeMap<String, String>,
}

impl Run {
    fn stored(&self) -> String {
        format!("run:{}", self.id)
    }

    fn began(&self) -> i64 {
        self.id.split('-').next().and_then(|t| t.parse().ok()).unwrap_or(0)
    }
}

fn meta(args: &Value, how: &str) -> Meta {
    let call = args["call"].as_str().map(String::from);
    Meta { how: how.into(), call, ..Meta::default() }
}

/// The path without `.`, `..` and links on the way, as the system would find it. The last name
/// stays as it is, also if it is a link.
fn real(path: &Path) -> PathBuf {
    let mut out = PathBuf::new();
    let mut parts = path.components().peekable();
    while let Some(part) = parts.next() {
        match part {
            Component::ParentDir => {
                out.pop();
            }
            Component::CurDir => {}
            part => {
                out.push(part);
                if parts.peek().is_some()
                    && out.is_symlink()
                    && let Ok(to) = out.canonicalize()
                {
                    out = to;
                }
            }
        }
    }
    out
}

/// The files in a folder.
fn below(files: &BTreeMap<String, FileId>, dir: &str) -> Vec<String> {
    files.keys().filter(|p| builds::within(dir, p).is_some()).cloned().collect()
}

/// What is in a copy that the log can't hold, by path: links, repositories and the like. Not what
/// Git ignores, and not the links to what is installed in the project.
fn odd(copy: &mut Tree, project: &Path) -> BTreeMap<String, String> {
    let mut out = BTreeMap::new();
    for dir in copy.dirs.clone() {
        for entry in fs::read_dir(&dir).into_iter().flatten().flatten() {
            let (Ok(kind), at) = (entry.file_type(), entry.path()) else { continue };
            let path = at.strip_prefix(&copy.root).unwrap_or(&at).to_string_lossy().into_owned();
            let what = if kind.is_symlink() {
                let to = fs::read_link(&at).unwrap_or_default();
                if to == project.join(&path) {
                    continue;
                }
                format!("a link to {}", to.display())
            } else if entry.file_name().to_str().is_none() {
                "its name is not UTF-8".into()
            } else if kind.is_dir() {
                if path == ".git" || !at.join(".git").exists() {
                    continue;
                }
                "a repository of its own".into()
            } else if kind.is_file() {
                continue;
            } else {
                "not a regular file".into()
            };
            // Rules for folders only count for what is in one.
            let asked = if kind.is_dir() { format!("{path}/x") } else { path.clone() };
            if !copy.ignored(&asked) {
                out.insert(path, what);
            }
        }
    }
    out
}

impl Core {
    pub fn request(&mut self, name: &str, args: &Value, caller: Option<String>) -> Result<Reply> {
        match name {
            // Of these it is known who has asked for them.
            "run_prepare" => return self.run_prepare(args),
            "run_finish" => return self.run_finish(args),
            _ => {}
        }
        let mcp = args.get("call").is_some();
        if caller.is_none() {
            ensure!(!mcp, NO_SESSION);
            ensure!(
                args["confined"] != true,
                "it is not clear which agent runs this, so nothing was done. Run `{CFORK}` itself \
                 as your command"
            );
        }
        let who = match caller {
            Some(key) => {
                let agent = &self.agents[&key];
                Who { name: agent.name.clone(), branch: agent.branch.clone(), key: Some(key) }
            }
            None => Who { key: None, name: self.human.clone(), branch: self.human.clone() },
        };
        // A daemon that was killed before it could answer hears of the call again.
        if args["call"].as_str().is_some_and(|c| self.model.has_call(c)) {
            return say("recorded already");
        }
        let how = if mcp { "mcp" } else { "request" };
        let text = match name {
            "edit" => self.ask_edit(&who, args, how)?,
            "write" => self.ask_write(&who, args, how)?,
            "delete" => self.ask_delete(&who, args, how)?,
            "move" => self.ask_move(&who, args, how)?,
            "run_start" => return self.run_start(who, args),
            other => bail!("this daemon does not know `{other}`"),
        };
        match &who.key {
            Some(key) if mcp => self.with_news(key, text),
            _ => say(text),
        }
    }

    // ---- paths ----

    /// The folder that a branch's work is written to.
    fn tree_for(&mut self, branch: &str) -> &mut Tree {
        match self.private.get_mut(branch) {
            Some(tree) => tree,
            None => &mut self.tree,
        }
    }

    /// The path in the project that is meant, empty for the project itself. Links on the way are
    /// followed, so that nothing is written through one to somewhere else.
    fn path_meant(&mut self, who: &Who, path: &str) -> Result<String> {
        let project = self.repo.root.clone();
        let tree = self.tree_for(&who.branch);
        let found = real(&project.join(path));
        let root = tree.root.canonicalize().unwrap_or_else(|_| tree.root.clone());
        // Who works in a private copy may name either folder.
        let inside = found.strip_prefix(&root).or_else(|_| found.strip_prefix(&project));
        let inside = inside.map_err(|_| anyhow!("{path} is outside the project"))?;
        if inside.as_os_str().is_empty() {
            return Ok(String::new());
        }
        let inside = tree.relative(&tree.root.join(inside)).context("a path that is not text")?;
        ensure!(cfork_core::valid_path(&inside), "{inside} belongs to Git");
        for dir in Path::new(&inside).ancestors().skip(1).filter(|d| !d.as_os_str().is_empty()) {
            let at = tree.root.join(dir);
            ensure!(!at.is_symlink(), "{inside} is behind a link that leads nowhere");
            ensure!(!at.is_file(), "{} is a file", dir.display());
            ensure!(!at.join(".git").exists(), "{inside} is in a repository of its own");
        }
        Ok(inside)
    }

    /// Why Clusterfork leaves a path alone, if it does.
    fn left_alone(&mut self, who: &Who, path: &str) -> Option<String> {
        let tree = self.tree_for(&who.branch);
        if tree.root.join(path).is_symlink() {
            return Some(format!(
                "{path} is a link. Clusterfork leaves those to Git, so only the person can change \
                 it"
            ));
        }
        tree.ignored(path).then(|| {
            format!(
                "{path} is ignored by Git, so Clusterfork does not manage it. If it is there \
                 already, your own commands can change it. `{CFORK} write` makes a new one, except \
                 in .claude and .codex"
            )
        })
    }

    /// The path of one file that is to be written.
    fn file_meant(&mut self, who: &Who, args: &Value, name: &str) -> Result<String> {
        let path = args[name].as_str().with_context(|| format!("{name} is missing"))?;
        let path = self.path_meant(who, path)?;
        ensure!(!path.is_empty(), "that is the whole project");
        if let Some(why) = self.left_alone(who, &path) {
            bail!(why);
        }
        ensure!(!self.tree_for(&who.branch).root.join(&path).is_dir(), "{path} is a folder");
        Ok(path)
    }

    /// Records first what somebody else has just saved there.
    fn look_first(&mut self, who: &Who, path: &str) {
        self.sync_paths(&BTreeSet::from([path.to_string()]));
        if self.private.contains_key(&who.branch) {
            self.sync_private(&who.branch, who.key());
        }
    }

    // ---- what became of it ----

    /// What somebody has to know of their changes since `from`: clashes, and files that could not
    /// be written.
    fn became(&self, who: &Who, from: Id, paths: &BTreeSet<String>) -> String {
        let mine = |id: &Id| {
            *id > from && self.model.edit(*id).is_some_and(|(e, _)| e.by.author == who.name)
        };
        let names = |all: &[Id]| {
            let edits = all.iter().filter_map(|&e| self.model.edit(e));
            let names: BTreeSet<String> = edits.map(|(e, _)| self.who(&e.by.author)).collect();
            let names: Vec<String> = names.into_iter().collect();
            if names.is_empty() { "what is in the file".into() } else { names.join(" and ") }
        };
        let mut out = String::new();
        for c in self.model.clashes() {
            let (id, place) = (self.clash_id(c.loser), self.place(&c));
            if c.dependents.iter().chain([&c.loser]).any(mine) {
                out.push_str(&format!(
                    "; at {place} it clashes with {}: that stays in the file, and this is left out \
                     there (clash {id}, see `{CFORK} status`)",
                    names(&c.winners)
                ));
            } else if c.winners.iter().any(mine) {
                out.push_str(&format!(
                    "; at {place} it clashes with {}, whose change is left out there (clash {id})",
                    names(&[c.loser])
                ));
            }
        }
        for (path, why) in self.stuck.iter().filter(|(p, _)| paths.contains(*p)) {
            out.push_str(&format!("; {path} is recorded but not written yet: {why}"));
        }
        out
    }

    /// Why an edit does not fit.
    fn unfit(&self, path: &str, now: Option<Vec<u8>>, edits: &[Value]) -> String {
        let Some(mut text) = now else {
            return format!("{path} does not exist. `{CFORK} write` makes a new file");
        };
        for (i, edit) in edits.iter().enumerate() {
            if let Some(new) = apply_tool("Edit", edit, &text) {
                text = new;
                continue;
            }
            let old = edit["old_string"].as_str().unwrap_or_default();
            let first = old.lines().find(|l| !l.trim().is_empty()).unwrap_or_default();
            let first = util::show(first.as_bytes());
            let which = match edits.len() {
                1 => format!("the old text (\"{first}\")"),
                n => format!("the old text {} of {n} (\"{first}\")", i + 1),
            };
            return match count(&text, edit) {
                0 => format!(
                    "nothing was changed: {which} was not found in {path}, neither as it is now \
                     nor as you read it{}",
                    nearly(&text, edit)
                ),
                n => format!(
                    "nothing was changed: {which} is in {path} {n} times. Give more of the text \
                     around it, or say that all are meant (`--all`, `replace_all`)"
                ),
            };
        }
        self.unrecorded(path)
    }

    fn unrecorded(&self, path: &str) -> String {
        let log = self.repo.state().join("daemon.log");
        format!("the change to {path} could not be recorded; see {}", log.display())
    }

    // ---- files ----

    fn ask_edit(&mut self, who: &Who, args: &Value, how: &str) -> Result<String> {
        let path = self.file_meant(who, args, "path")?;
        let (tool, edits) = match args["edits"].as_array() {
            Some(all) => ("MultiEdit", all.clone()),
            None => ("Edit", vec![args.clone()]),
        };
        ensure!(!edits.is_empty(), "no edits were given");
        for edit in &edits {
            let old = edit["old_string"].as_str().context("old_string is missing")?;
            let new = edit["new_string"].as_str().context("new_string is missing")?;
            ensure!(!old.is_empty(), "the old text is empty. `{CFORK} write` writes a whole file");
            ensure!(old != new, "the old text and the new one are the same");
        }
        self.look_first(who, &path);
        let (from, home) = (self.model.pos(), self.model.home(&who.branch));
        let now = self.model.content(&home, &path);
        if let Some(new) = now.as_ref().and_then(|t| apply_tool(tool, args, t)) {
            ensure!(Some(&new) != now.as_ref(), "nothing was changed: the edits undo each other");
            let change = Change::Write { path: &path, bytes: &new, exec: None };
            let meta = meta(args, how);
            let done = self.apply(who.key(), &who.actor(), change, Some(&home), meta)?;
            self.after_write(who.key(), &path, &done, Some((tool, args)));
            self.settle(from, BTreeSet::from([path.clone()]), &who.name);
        } else {
            // It may fit what the agent has read, from before somebody else's change.
            let call = args["call"].as_str().unwrap_or_default();
            let done = who.key().and_then(|k| self.apply_to_copy(k, &path, tool, args, call, how));
            if done.is_none() {
                bail!(self.unfit(&path, now, &edits));
            }
        }
        if let Some(key) = who.key() {
            self.presence(key, &path);
        }
        let became = self.became(who, from, &BTreeSet::from([path.clone()]));
        Ok(format!("{path} edited{became}"))
    }

    /// Writes a file that Git ignores, such as `.env`, which no command can make in a folder that
    /// is read-only for it. It is nobody's work, so the log has nothing of it. `None` for others.
    fn write_ignored(&mut self, who: &Who, args: &Value) -> Result<Option<String>> {
        let path = self.path_meant(who, args["path"].as_str().context("path is missing")?)?;
        let tree = self.tree_for(&who.branch);
        let at = tree.root.join(&path);
        // Settings of the harness can start programs. To make some is up to the person.
        let settings = [".claude", ".codex"].iter().any(|dir| Path::new(&path).starts_with(dir));
        if path.is_empty() || settings || at.is_symlink() || at.is_dir() || !tree.ignored(&path) {
            return Ok(None);
        }
        let bytes: Vec<u8> = match args["bytes"].as_str() {
            Some(text) => text.chars().map(|c| c as u8).collect(),
            None => args["content"].as_str().context("content is missing")?.into(),
        };
        let old = fs::metadata(&at).ok();
        let dir = at.parent().context("no folder")?;
        fs::create_dir_all(dir)?;
        // All of it or nothing, also for whoever is reading it.
        let mut new = tempfile::Builder::new();
        let mode = old.as_ref().map_or(0o666, |m| m.permissions().mode() & 0o777);
        let mode = if args["executable"] == true { mode | 0o111 } else { mode };
        let new =
            new.prefix(".cfork-").permissions(fs::Permissions::from_mode(mode)).tempfile_in(dir)?;
        fs::write(new.path(), bytes)?;
        if old.is_some() {
            // What it had, whatever the umask says.
            fs::set_permissions(new.path(), fs::Permissions::from_mode(mode))?;
        }
        new.persist(&at)?;
        let what = if old.is_some() { "written" } else { "created" };
        Ok(Some(format!("{path} {what}. Git ignores it, so it is not part of anybody's work")))
    }

    fn ask_write(&mut self, who: &Who, args: &Value, how: &str) -> Result<String> {
        if let Some(done) = self.write_ignored(who, args)? {
            return Ok(done);
        }
        let path = self.file_meant(who, args, "path")?;
        self.look_first(who, &path);
        let (from, home) = (self.model.pos(), self.model.home(&who.branch));
        let there = self.model.files(&home).contains_key(&path);
        let exec = args["executable"] == true;
        match (who.key(), args["bytes"].as_str()) {
            (Some(key), None) => {
                args["content"].as_str().context("content is missing")?;
                let call = args["call"].as_str().unwrap_or_default();
                if self.apply_to_copy(key, &path, "Write", args, call, how).is_none() {
                    bail!(self.unrecorded(&path));
                }
                self.presence(key, &path);
                let text = args["content"].as_str().unwrap_or_default().as_bytes();
                let mine =
                    |id: Id| self.model.edit(id).is_some_and(|(e, _)| e.by.author == who.name);
                let now = self.model.content(&self.model.home(&who.branch), &path);
                ensure!(
                    (from + 1..=self.model.pos()).any(mine) || now.as_deref() == Some(text),
                    "{path} was not written: this is what you had read, and it has been changed \
                     since. Read it again. To put yours back, write it after that"
                );
            }
            // The person has said which file it is to be, and of bytes nobody has read a version.
            (key, bytes) => {
                let bytes: Vec<u8> = match bytes {
                    // Each character is one byte, see `run`.
                    Some(text) => text.chars().map(|c| c as u8).collect(),
                    None => args["content"].as_str().context("content is missing")?.into(),
                };
                let created = key.and_then(|_| self.before_creation(&path, &who.branch));
                let seen = created.unwrap_or(home);
                let change =
                    Change::Write { path: &path, bytes: &bytes, exec: exec.then_some(true) };
                let done = self.apply(key, &who.actor(), change, Some(&seen), meta(args, how))?;
                self.after_write(key, &path, &done, Some(("Write", args)));
                self.settle(from, BTreeSet::from([path.clone()]), &who.name);
            }
        }
        if exec {
            self.change_mode(who, &path, true)?;
        }
        let became = self.became(who, from, &BTreeSet::from([path.clone()]));
        Ok(format!("{path} {}{became}", if there { "written" } else { "created" }))
    }

    /// For when the content is the same, which makes no edit that could say it.
    fn change_mode(&mut self, who: &Who, path: &str, exec: bool) -> Result<()> {
        let home = self.model.home(&who.branch);
        let file = self.model.files(&home).get(path).copied();
        if file.is_some_and(|f| self.model.exec(f) != exec) {
            self.model.set_exec(&who.name, &home, path, exec)?;
            self.settle(self.model.pos(), BTreeSet::from([path.to_string()]), &who.name);
        }
        Ok(())
    }

    /// Why there is nothing at a path that could be deleted or moved.
    fn nothing_at(&mut self, who: &Who, path: &str) -> String {
        if let Some(why) = self.left_alone(who, path) {
            return why;
        }
        if self.tree_for(&who.branch).root.join(path).is_dir() {
            return format!("there is nothing in {path} that Clusterfork manages");
        }
        format!("{path} does not exist")
    }

    /// What is said of folders that are still there.
    fn still_there(&mut self, who: &Who, dirs: &[String]) -> String {
        let root = &self.tree_for(&who.branch).root;
        let left = dirs.iter().filter(|d| root.join(d).is_dir());
        left.map(|d| format!("; what Git ignores or Clusterfork leaves alone is still in {d}"))
            .collect()
    }

    fn ask_delete(&mut self, who: &Who, args: &Value, how: &str) -> Result<String> {
        let given = match args["paths"].as_array() {
            Some(all) => all.clone(),
            None => vec![args["path"].clone()],
        };
        let home = self.model.home(&who.branch);
        let files = self.model.files(&home);
        let (mut all, mut dirs) = (BTreeSet::new(), Vec::new());
        for path in &given {
            let path = self.path_meant(who, path.as_str().context("path is missing")?)?;
            ensure!(!path.is_empty(), "that is the whole project");
            if files.contains_key(&path) {
                all.insert(path);
                continue;
            }
            let inside = below(&files, &path);
            if inside.is_empty() {
                bail!(self.nothing_at(who, &path));
            }
            ensure!(
                args["recursive"] == true,
                "{path} is a folder. `{CFORK} rm -r` deletes it with everything in it"
            );
            all.extend(inside);
            dirs.push(path);
        }
        let changes = all.iter().map(|path| Change::Delete { path }).collect();
        let became = self.make(who, args, how, changes, &all)?;
        let left = self.still_there(who, &dirs);
        let all: Vec<String> = all.into_iter().collect();
        Ok(format!("{} deleted{became}{left}", some(&all, 6, ", ", " ")))
    }

    fn ask_move(&mut self, who: &Who, args: &Value, how: &str) -> Result<String> {
        let given = |name: &str| args[name].as_str().with_context(|| format!("{name} is missing"));
        let from = self.path_meant(who, given("from")?)?;
        ensure!(!from.is_empty(), "that is the whole project");
        let mut to = self.path_meant(who, given("to")?)?;
        let root = self.tree_for(&who.branch).root.clone();
        let files = self.model.files(&self.model.home(&who.branch));
        if root.join(&to).is_dir() {
            // Once more with the name, as the folder may be a link.
            let name = from.rsplit('/').next().unwrap_or(&from);
            let inside = root.join(&to).join(name);
            to = self.path_meant(who, inside.to_str().context("a path that is not text")?)?;
        } else {
            let is_file = files.contains_key(&from);
            ensure!(!is_file || !given("to")?.ends_with('/'), "there is no folder {to}");
        }
        ensure!(from != to, "{from} is there already");
        ensure!(builds::within(&from, &to).is_none(), "{from} can't be moved into itself");
        let there = root.join(&to).symlink_metadata().is_ok() || files.contains_key(&to);
        ensure!(!there, "{to} exists already. Delete it first if it is to be replaced");
        let (pairs, dirs) = if files.contains_key(&from) {
            (vec![(from.clone(), to.clone())], vec![])
        } else {
            let inside = below(&files, &from).into_iter();
            let pairs = inside.map(|p| (p.clone(), format!("{to}{}", &p[from.len()..])));
            (pairs.collect::<Vec<_>>(), vec![from.clone()])
        };
        if pairs.is_empty() {
            bail!(self.nothing_at(who, &from));
        }
        for (_, to) in &pairs {
            if let Some(why) = self.left_alone(who, to) {
                bail!(why);
            }
        }
        let changes = pairs.iter().map(|(from, to)| Change::Rename { from, to }).collect();
        let paths = pairs.iter().flat_map(|(a, b)| [a.clone(), b.clone()]).collect();
        let became = self.make(who, args, how, changes, &paths)?;
        let left = self.still_there(who, &dirs);
        let many = plural(pairs.len(), "file") + " of ";
        let many = if dirs.is_empty() { "" } else { &many };
        Ok(format!("{many}{from} moved to {to}{became}{left}"))
    }

    /// Deletes and moves files, and says what became of it.
    fn make(
        &mut self,
        who: &Who,
        args: &Value,
        how: &str,
        changes: Vec<Change>,
        paths: &BTreeSet<String>,
    ) -> Result<String> {
        let (from, seen) = (self.model.pos(), self.model.home(&who.branch));
        let (all, mut made) = (plural(changes.len(), "file"), Ok(()));
        for change in changes {
            made = self.make_one(who, change, &seen, &meta(args, how));
            if made.is_err() {
                break;
            }
        }
        // Also if the last one failed: the folder has to be as the log says.
        self.settle(from, paths.clone(), &who.name);
        made.with_context(|| {
            let done = (from + 1..=self.model.pos()).filter(|&p| self.model.edit(p).is_some());
            format!("{} of {all} done", done.count())
        })?;
        Ok(self.became(who, from, paths))
    }

    fn make_one(&mut self, who: &Who, change: Change, seen: &At, meta: &Meta) -> Result<()> {
        let path = match &change {
            Change::Write { path, .. } | Change::Delete { path } => path.to_string(),
            Change::Rename { to, .. } => to.to_string(),
        };
        let done = self.apply(who.key(), &who.actor(), change, Some(seen), meta.clone())?;
        if let Some(key) = who.key() {
            self.note_dependence(key, &path, &done.edits);
        }
        Ok(())
    }

    // ---- commands that change files ----

    fn run_start(&mut self, who: Who, args: &Value) -> Result<Reply> {
        let text = |name: &str| args[name].as_str().with_context(|| format!("{name} is missing"));
        for old in self.model.store.load::<Run>("run:")? {
            if util::now_ms() - old.began() > LONGEST {
                self.model.store.forget(&old.stored())?;
            }
        }
        let mut open = self.shells.iter().filter(|s| Some(&s.agent) == who.key.as_ref() && !s.done);
        let call = match (open.next(), open.next()) {
            (Some(one), None) => Some(one.call.clone()),
            _ => None,
        };
        let data = json!({
            "by": who.name,
            "view": format!("request-{}", who.branch.replace('/', "-")),
            "root": self.tree_for(&who.branch).root.clone(),
        });
        let (id, command) = (text("id")?.into(), text("command")?.into());
        let run = Run { id, who, command, call, log: self.model.label(1), made: None };
        self.model.store.save(&run.stored(), &run)?;
        Ok(Reply { text: String::new(), data })
    }

    fn run_named(&self, args: &Value) -> Result<Run> {
        let id = args["id"].as_str().context("id is missing")?;
        let mut all = self.model.store.load::<Run>(&format!("run:{id}"))?.into_iter();
        let run = all.find(|r| r.id == id).context("nobody has asked for this run")?;
        ensure!(
            run.log == self.model.label(1),
            "everything was committed and the log has started anew since this was asked for"
        );
        Ok(run)
    }

    /// A shared snapshot taken while a short generator runs can include
    /// the new inputs and the old output. Only wait for a live publisher
    /// that already has its copy and can change the merged view.
    pub fn publishing_run(&self) -> Result<Option<String>> {
        let now = util::now_ms();
        let log = self.model.label(1);
        for run in self.model.store.load::<Run>("run:")? {
            if run.log == log
                && (0..landing::PREPARE_WAIT.as_millis() as i64).contains(&(now - run.began()))
                && !self.model.is_hidden(&run.who.branch)
                && let Some(process) = run.made.and_then(|m| m.publisher)
                && process.is_there()
            {
                return Ok(Some(run.who.name));
            }
        }
        Ok(None)
    }

    /// Makes the copy to run something in.
    fn run_prepare(&mut self, args: &Value) -> Result<Reply> {
        let mut run = self.run_named(args)?;
        let unread = self.unread();
        if args["patient"] == true && !self.unread_yet(&unread).is_empty() {
            return Ok(Reply { text: String::new(), data: json!({ "wait": true }) });
        }
        let dir = self.copy_given(args)?;
        let at = self.model.home(&run.who.branch);
        let files = self.model.files(&at).into_iter();
        let exec = files.filter(|(_, f)| self.model.exec(*f)).map(|(p, _)| p).collect();
        let odd = self.fill(&dir, &at, &exec)?;
        // Whoever had this copy before can't be at it any more.
        for old in self.model.store.load::<Run>("run:")? {
            if old.id != run.id && old.made.as_ref().is_some_and(|m| m.dir == dir) {
                self.model.store.forget(&old.stored())?;
            }
        }
        let publisher = args["publisher"]
            .as_i64()
            .and_then(|pid| crate::running::stat(pid as i32))
            .map(|(process, _)| process);
        run.made = Some(Made { publisher, dir, at, exec, odd });
        self.model.store.save(&run.stored(), &run)?;
        say(landing::being_written(&unread))
    }

    /// A copy as it was made, to find out what is different.
    fn copy_of(&self, dir: &Path, at: &At, exec: &BTreeSet<String>) -> Result<Tree> {
        let swap = dir.with_file_name("swap");
        let _ = fs::remove_dir_all(&swap);
        let mut copy = Tree::new(dir, &self.repo.git, swap)?;
        for (path, file) in self.model.files(at) {
            copy.expect(&path, self.model.hash(at, &path, file), exec.contains(&path));
        }
        Ok(copy)
    }

    /// Makes a directory hold exactly this view and what Git ignores, whatever an earlier command
    /// has left in it. Returns what is in it that the log can't hold.
    fn fill(
        &self,
        dir: &Path,
        at: &At,
        exec: &BTreeSet<String>,
    ) -> Result<BTreeMap<String, String>> {
        let files = land_files(&self.model, &self.repo, &self.model.landed_at(), at)?;
        let tree = write_tree(&self.repo, self.model.head.as_deref(), &files)?;
        let index = dir.with_extension("index");
        // Made by a command that thought it was in no repository.
        let _ = fs::remove_dir_all(dir.join(".git"));
        if let Err(e) = export(&self.repo, &tree, dir) {
            // Something is in the way that Git does not remove.
            eprintln!("making {} anew: {e:#}", dir.display());
            fs::remove_dir_all(dir)?;
            let _ = fs::remove_file(&index);
            export(&self.repo, &tree, dir)?;
        }
        let mut copy = self.copy_of(dir, at, exec)?;
        for f in copy.scan() {
            let want = self.model.content(at, &f.path).map(|b| (b, exec.contains(&f.path)));
            let old = copy.put(&f.path, want.as_ref().map(|(b, e)| (&b[..], *e)), at.pos)?;
            old.into_iter().for_each(|o| o.recorded());
        }
        // Links and submodules that are committed belong there.
        let mut git = self.repo.command();
        git.args(["ls-files", "-s", "-z"]).env("GIT_INDEX_FILE", &index);
        let entries = output(&mut git, None)?;
        let entries = String::from_utf8_lossy(&entries);
        let special = entries.split('\0').filter_map(|e| e.split_once('\t'));
        let special = special.filter(|(i, _)| i.starts_with("120000") || i.starts_with("160000"));
        let special: BTreeSet<&str> = special.map(|(_, path)| path).collect();
        let (there, left): (BTreeMap<_, _>, BTreeMap<_, _>) = odd(&mut copy, &self.repo.root)
            .into_iter()
            .partition(|(path, _)| special.contains(&path[..]));
        for path in left.keys() {
            let at = dir.join(path);
            let is_dir = at.symlink_metadata().is_ok_and(|m| m.is_dir());
            let _ = if is_dir { fs::remove_dir_all(&at) } else { fs::remove_file(&at) };
        }
        for empty in copy.dirs.iter().rev().filter(|d| **d != copy.root) {
            let path = empty.strip_prefix(dir).ok().and_then(Path::to_str).unwrap_or_default();
            if !special.contains(path) {
                let _ = fs::remove_dir(empty);
            }
        }
        Ok(there)
    }

    /// Takes over what a command has changed in its copy, as the work of whoever asked for it.
    /// They had the version in front of them that the copy was made of, so what others have changed
    /// since is kept.
    fn run_finish(&mut self, args: &Value) -> Result<Reply> {
        let Run { id, mut who, command, call, made, .. } = self.run_named(args)?;
        self.model.store.forget(&format!("run:{id}"))?;
        let Made { dir, at, exec: modes, odd: before, .. } =
            made.context("there is no copy yet")?;
        // It may have got another name meanwhile, but it is the same agent.
        if let Some(agent) = who.key().and_then(|k| self.agents.get(k)) {
            (who.name, who.branch) = (agent.name.clone(), agent.branch.clone());
        }
        let mut copy = self.copy_of(&dir, &at, &modes)?;
        let mut found = copy.scan();
        let after = odd(&mut copy, &self.repo.root);
        let new = after.iter().filter(|(path, what)| before.get(*path) != Some(*what));
        let mut left: Vec<String> = new.map(|(path, what)| format!("{path} ({what})")).collect();
        let gone = before.iter().filter(|(path, _)| !after.contains_key(*path));
        left.extend(gone.map(|(path, what)| format!("{path} (it was {what})")));
        left.extend(copy.busy.iter().map(|p| format!("{p} (it is still being written)")));
        // A file that became a link is not a deleted one, and what is behind a link is not here.
        let is_odd = |path: &str| {
            before.contains_key(path)
                || after.keys().any(|odd| path == odd || builds::within(odd, path).is_some())
        };
        found.retain(|f| !is_odd(&f.path));

        let (dry, from) = (args["dry"] == true, self.model.pos());
        let stale = at != self.model.home(&who.branch);
        let meta = Meta { how: "run".into(), detail: Some(command), call, ..Meta::default() };
        let (mut names, mut paths) = (Vec::new(), BTreeSet::new());
        let (mut modes_changed, nothing) = (Vec::new(), Value::Null);
        for (a, b) in moves(&mut found, &copy) {
            let done = self.can_take(&who, &b.path).and_then(|()| {
                let change = Change::Rename { from: &a.path, to: &b.path };
                if dry { Ok(()) } else { self.make_one(&who, change, &at, &meta) }
            });
            if let Err(e) = done {
                left.push(format!("{} (moved to {}: {e:#})", a.path, b.path));
                continue;
            }
            names.push(format!("{} (moved to {})", a.path, b.path));
            let exec = b.now.is_some_and(|(_, exec)| exec);
            if exec != modes.contains(&a.path) {
                modes_changed.push((b.path.clone(), exec));
            }
            paths.extend([a.path, b.path]);
        }
        // Deletions first, so that a directory can take a file's place and the reverse.
        found.sort_by_key(|f| f.now.is_some());
        for f in found {
            let path = &f.path;
            let (was, known) = (modes.contains(path), copy.known(path).map(|k| k.0.to_string()));
            let mut take = || -> Result<&'static str> {
                self.can_take(&who, path)?;
                let Some((bytes, exec)) = &f.now else {
                    if !dry {
                        self.make_one(&who, Change::Delete { path }, &at, &meta)?;
                    }
                    return Ok(" (deleted)");
                };
                if known.as_ref() == Some(&util::hash(bytes)) {
                    modes_changed.push((path.clone(), *exec));
                    return Ok(if *exec { " (executable)" } else { " (not executable)" });
                }
                if !dry {
                    let exec = (*exec != was).then_some(*exec);
                    let change = Change::Write { path, bytes, exec };
                    let done =
                        self.apply(who.key(), &who.actor(), change, Some(&at), meta.clone())?;
                    // Its author knows what the command wrote, not what that was merged with.
                    let old = stale.then_some(("Write", &nothing));
                    self.after_write(who.key(), path, &done, old);
                }
                Ok(if known.is_some() { "" } else { " (new)" })
            };
            match take() {
                Ok(what) => names.push(format!("{path}{what}")),
                Err(e) => left.push(format!("{path} ({e:#})")),
            }
            paths.insert(f.path);
        }
        if !dry {
            self.settle(from, paths.clone(), &who.name);
            for (path, exec) in modes_changed {
                self.change_mode(&who, &path, exec)?;
            }
        }
        let mut text = match (names.len(), dry) {
            (0, _) if left.is_empty() => "it changed nothing".into(),
            (0, _) => "nothing was taken over".into(),
            (n, true) => format!("it changed {}: ", plural(n, "file")),
            (n, false) => format!("took over {}: ", plural(n, "changed file")),
        };
        text.push_str(&some(&names, 8, ", ", " "));
        text.push_str(&self.became(&who, from, &paths));
        if dry && !names.is_empty() {
            text.push_str(". Nothing was taken over");
        }
        if !left.is_empty() {
            text.push_str(&format!("\nnot taken over: {}", some(&left, 8, ", ", " ")));
        }
        say(text)
    }

    /// Whether a path of a copy can be written in the project: there it may be behind a link.
    fn can_take(&mut self, who: &Who, path: &str) -> Result<()> {
        let root = self.tree_for(&who.branch).root.clone();
        let full = root.join(path);
        let meant = self.path_meant(who, full.to_str().context("a path that is not text")?)?;
        ensure!(meant == path, "in the project it is behind a link");
        ensure!(!full.is_symlink(), "in the project it is a link");
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn blocks_are_read_by_their_grammar() {
        let parts = |text: &str| -> Vec<(String, String)> {
            let text_of = |e: &Value, name: &str| e[name].as_str().unwrap().to_string();
            let all = blocks(text, false).unwrap();
            all.iter().map(|e| (text_of(e, "old_string"), text_of(e, "new_string"))).collect()
        };
        let two = "<<<<<<< SEARCH\na\n\n=======\nb\n>>>>>>> REPLACE\n\n\
                   <<<<<<< SEARCH\nc\n=======\n>>>>>>> REPLACE";
        let pair = |a: &str, b: &str| (a.to_string(), b.to_string());
        assert_eq!(parts(two), [pair("a\n\n", "b\n"), pair("c\n", "")]);
        // Markers that can't come next are lines like others.
        let odd = "<<<<<<< SEARCH\n>>>>>>> REPLACE\n=======\n=======\n>>>>>>> REPLACE\n";
        assert_eq!(parts(odd), [pair(">>>>>>> REPLACE\n", "=======\n")]);
        for (text, said) in [
            ("", "nothing to replace"),
            ("a\n", "line 1 of the input: a block starts with"),
            ("<<<<<<< SEARCH\na\n>>>>>>> REPLACE\n", "has no `=======`"),
            ("\n<<<<<<< SEARCH\na\n=======\nb\n", "line 2 of the input: the block"),
            ("<<<<<<< SEARCH\n=======\nb\n>>>>>>> REPLACE\n", "no old lines"),
        ] {
            let e = blocks(text, false).unwrap_err().to_string();
            assert!(e.contains(said) && e.contains("new lines\n>>>>>>> REPLACE"), "{e}");
        }
    }

    #[test]
    fn whole_lines_are_replaced() {
        let replace = |text: &str, old: &str, new: &str, all| {
            let new = replace_lines(text.as_bytes(), old.as_bytes(), new.as_bytes(), all);
            new.map(|t| String::from_utf8(t).unwrap())
        };
        let one = |text, old, new| replace(text, old, new, false);
        assert_eq!(one("xa\na\nb\n", "a\n", "c\nd\n").unwrap(), "xa\nc\nd\nb\n");
        assert_eq!(one("a\nb\nc\n", "b\n", "").unwrap(), "a\nc\n");
        assert_eq!(one("a\nb", "b\n", "c\n").unwrap(), "a\nc");
        assert_eq!(one("a\n", "a\n", "").unwrap(), "");
        assert_eq!(one("a\r\nb\r\n", "a\n", "x\ny\n").unwrap(), "x\r\ny\r\nb\r\n");
        // What follows the last line end is no line.
        assert_eq!(one("a\n", "a\n\n", "b\n"), None);
        assert_eq!(one("a\na\n", "a\n", "b\n"), None);
        assert_eq!(replace("a\nc\na\n", "a\n", "b\n", true).unwrap(), "b\nc\nb\n");
    }

    #[test]
    fn links_on_the_way_are_followed() {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path().canonicalize().unwrap();
        fs::create_dir_all(root.join("a/b")).unwrap();
        std::os::unix::fs::symlink(root.join("a/b"), root.join("link")).unwrap();
        assert_eq!(real(&root.join("link/../new/x")), root.join("a/new/x"));
        assert_eq!(real(&root.join("./a/../link")), root.join("link"));
    }
}
