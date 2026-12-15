//! Ignored files in a served directory, such as `.env` and a database: always copies, so that a
//! server never writes to the project's. With `--own` a copy is kept for the next run.

use crate::ignores::Ignores;
use crate::repo::Repo;
use anyhow::{Context, Result, bail, ensure};
use rusqlite::{Connection, OpenFlags, backup::Backup, config::DbConfig};
use std::collections::BTreeSet;
use std::fs;
use std::io::{ErrorKind, Read};
use std::path::{Component, Path, PathBuf};
use std::time::Duration;

/// Dependencies and build caches, which every server makes for itself.
fn skipped(name: &str) -> bool {
    matches!(
        name,
        ".git"
            | ".claude"
            | "node_modules"
            | ".next"
            | ".nuxt"
            | ".turbo"
            | ".venv"
            | ".pnpm-store"
            | ".svelte-kit"
            | "__pycache__"
            | ".cache"
    )
}

/// What SQLite keeps beside a database.
const BESIDE: [&str; 3] = ["-wal", "-shm", "-journal"];

/// The paths of `--own`, checked and relative to the project.
pub fn paths(repo: &Repo, here: &Path, given: &[PathBuf]) -> Result<Vec<String>> {
    let tracked = repo.tracked()?;
    let mut rules = Ignores::new(&repo.root, &repo.git);
    let mut all = Vec::new();
    for path in given {
        let shown = path.display();
        let mut full = PathBuf::new();
        for part in here.canonicalize()?.join(path).components() {
            match part {
                Component::ParentDir => drop(full.pop()),
                Component::CurDir => {}
                part => full.push(part),
            }
        }
        // An absolute path may lead to the project through a link.
        let root = &repo.root;
        let inside = full.strip_prefix(root).ok().and_then(Path::to_str).map(String::from);
        let Some(rel) = inside.filter(|p| !p.is_empty()) else {
            bail!("--own {shown}: not a file or directory inside the project");
        };
        let there = full.ancestors().find_map(|p| p.canonicalize().ok());
        ensure!(
            there.is_some_and(|p| p.starts_with(root)),
            "--own {shown}: a link there leads out of the project, so it cannot be a copy"
        );
        ensure!(
            !rel.split('/').any(|n| n == ".git" || n == "node_modules"),
            "--own {shown}: not for this; every server has its own node_modules"
        );
        ensure!(
            !tracked.contains(&rel),
            "--own {shown}: Git tracks it, so servers show the version of their view, read-only"
        );
        let below = format!("{rel}/");
        let holds = |rules: &mut Ignores| {
            let mut found = false;
            let _ = walk(&full, &mut |p, kind| {
                let p = format!("{below}{}", p.display());
                found |= kind.is_file() && !tracked.contains(&p) && rules.ignored(&p, false);
                Ok(())
            });
            found
        };
        ensure!(
            rules.ignored(&rel, full.is_dir() || !full.exists()) || holds(&mut rules),
            "--own {shown}: not ignored by Git, so it is part of everybody's work; add it to \
             .gitignore first"
        );
        if !full.exists() {
            eprintln!("cfork dev: there is no {rel} yet; what the server makes there is kept");
        }
        all.push(rel);
    }
    all.sort();
    all.dedup();
    let nested = all.iter().find(|p| all.iter().any(|q| p.starts_with(&format!("{q}/"))));
    ensure!(nested.is_none(), "--own {}: inside another --own", nested.unwrap());
    Ok(all)
}

fn belongs(own: &[String], path: &str) -> bool {
    own.iter().any(|o| {
        path.strip_prefix(o.as_str())
            .is_some_and(|rest| rest.is_empty() || rest.starts_with('/') || BESIDE.contains(&rest))
    })
}

/// Every entry below a directory, by its path from there. Links are not followed.
fn walk(dir: &Path, each: &mut impl FnMut(&Path, fs::FileType) -> Result<()>) -> Result<()> {
    let mut todo = vec![PathBuf::new()];
    while let Some(parent) = todo.pop() {
        for entry in fs::read_dir(dir.join(&parent))? {
            let entry = entry?;
            let (path, kind) = (parent.join(entry.file_name()), entry.file_type()?);
            each(&path, kind)?;
            if kind.is_dir() && entry.file_name() != ".git" {
                todo.push(path);
            }
        }
    }
    Ok(())
}

/// Empties a directory from an earlier run but for its own data.
pub fn clear(repo: &Repo, app: &Path, own: &[String]) -> Result<()> {
    let tracked = repo.tracked()?;
    let mut rules = Ignores::new(&repo.root, &repo.git);
    let mut todo = vec![String::new()];
    while let Some(parent) = todo.pop() {
        for entry in fs::read_dir(app.join(&parent))? {
            let entry = entry?;
            let Some(name) = entry.file_name().to_str().map(String::from) else { continue };
            let path = if parent.is_empty() { name } else { format!("{parent}/{name}") };
            let is_dir = entry.file_type()?.is_dir();
            let mine = belongs(own, &path);
            if is_dir && (mine || own.iter().any(|o| o.starts_with(&format!("{path}/")))) {
                todo.push(path);
            } else if !mine || tracked.contains(&path) || !rules.ignored(&path, false) {
                // In a directory of its own there are also files of the view.
                remove(&entry.path())?;
            }
        }
    }
    Ok(())
}

/// Copies the project's ignored files to a new served directory, but for the server's own.
/// Returns the `.env` files among them. Where programs are built, what the person has built stays out,
/// and a file that is there already keeps its time, or `make` would go by the wrong ones.
pub fn ignored(repo: &Repo, app: &Path, own: &[String], builds: bool) -> Result<Vec<String>> {
    let mut settings = vec![];
    let mut rules = Ignores::new(&repo.root, &repo.git);
    let tracked = repo.tracked()?;
    let mut todo = vec![PathBuf::new()];
    while let Some(parent) = todo.pop() {
        for entry in fs::read_dir(repo.root.join(&parent))? {
            let entry = entry?;
            let name = entry.file_name();
            if name.to_str().is_some_and(skipped) {
                continue;
            }
            let path = parent.join(&name);
            let Some(s) = path.to_str() else { continue };
            if belongs(own, s) {
                continue;
            }
            let kind = entry.file_type()?;
            if kind.is_dir() {
                let has = |name: &str| entry.path().join(name).exists();
                let built = has("CMakeCache.txt") || has("build.ninja") || name == ".build";
                if !has("CACHEDIR.TAG") && !has(".git") && !(builds && built) {
                    todo.push(path);
                }
            } else if kind.is_file() && rules.ignored(s, false) && !tracked.contains(s) {
                if builds && is_built(&entry.path()) {
                    continue;
                }
                let (from, to) = (entry.path(), app.join(&path));
                fs::create_dir_all(app.join(&parent))?;
                if !builds || !same(&from, &to) {
                    copy(&from, &to)?;
                }
                if name.to_string_lossy().starts_with(".env") {
                    settings.push(s.into());
                }
            }
        }
    }
    Ok(settings)
}

/// What a compiler or a linker has made. The one here makes its own.
fn is_built(path: &Path) -> bool {
    let end = path.extension().and_then(|e| e.to_str()).unwrap_or_default();
    let mut start = [0; 4];
    let read = fs::File::open(path).and_then(|mut f| f.read_exact(&mut start));
    matches!(end, "o" | "obj" | "a" | "so" | "dylib" | "d")
        || read.is_ok() && matches!(&start, b"\x7fELF" | [0xce | 0xcf, 0xfa, 0xed, 0xfe])
}

fn same(a: &Path, b: &Path) -> bool {
    let size = |p: &Path| p.metadata().map(|m| m.len()).ok();
    size(a) == size(b) && matches!((fs::read(a), fs::read(b)), (Ok(a), Ok(b)) if a == b)
}

/// Gives the directory its own data: what an earlier run left, or a copy of the project's.
pub fn give(repo: &Repo, app: &Path, own: &[String], fresh: bool) -> Result<()> {
    let tracked = repo.tracked()?;
    let mut rules = Ignores::new(&repo.root, &repo.git);
    for path in own {
        let (from, to) = (repo.root.join(path), app.join(path));
        if fresh {
            remove(&to)?;
            for end in BESIDE {
                remove(&app.join(format!("{path}{end}")))?;
            }
        }
        if to.symlink_metadata().is_ok() || !from.exists() {
            continue;
        }
        // In place only when complete, or an interrupted copy would count as the real one.
        let tmp = tempfile::tempdir_in(app.parent().context("no parent")?)?;
        let new = tmp.path().join("new");
        if from.is_dir() {
            fs::create_dir(&new)?;
            walk(&from, &mut |p, kind| {
                let (a, b) = (from.join(p), new.join(p));
                let name = format!("{path}/{}", p.display());
                if kind.is_dir() {
                    fs::create_dir(b)?;
                } else if kind.is_symlink() {
                    // A copied link could lead the server to files that are not its own.
                    let to = fs::read_link(&a)?;
                    let end = a.canonicalize().ok();
                    if to.is_relative() && end.is_some_and(|e| e.starts_with(&from)) {
                        std::os::unix::fs::symlink(to, b)?;
                    } else {
                        eprintln!("cfork dev: left out {name}, a link to somewhere else");
                    }
                } else if kind.is_file() && !tracked.contains(&name) && rules.ignored(&name, false)
                {
                    copy(&a, &b)?;
                }
                Ok(())
            })?;
        } else {
            copy(&from, &new)?;
        }
        fs::create_dir_all(to.parent().context("no parent")?)?;
        for end in BESIDE {
            let side = tmp.path().join(format!("new{end}"));
            if side.exists() {
                fs::rename(side, app.join(format!("{path}{end}")))?;
            }
        }
        fs::rename(new, to)?;
    }
    Ok(())
}

fn remove(path: &Path) -> Result<()> {
    let done = match path.symlink_metadata() {
        Ok(m) if m.is_dir() => fs::remove_dir_all(path),
        Ok(_) => fs::remove_file(path),
        Err(e) => Err(e),
    };
    match done {
        Err(e) if e.kind() != ErrorKind::NotFound => {
            Err(e).with_context(|| path.display().to_string())
        }
        _ => Ok(()),
    }
}

// ---- databases ----

/// Copies one file. A SQLite database comes out whole, also while somebody writes to it, and
/// what SQLite keeps beside it is left out or copied along as needed.
fn copy(from: &Path, to: &Path) -> Result<()> {
    let name = from.to_string_lossy();
    if BESIDE.iter().any(|end| name.strip_suffix(end).is_some_and(|db| is_sqlite(db.as_ref()))) {
        return Ok(());
    }
    if is_sqlite(from) {
        match copy_database(from, to) {
            Ok(()) => return Ok(()),
            Err(e) => {
                eprintln!("cfork dev: {name} is copied as it is, which may be halfway: {e:#}");
                remove(to)?;
            }
        }
        for end in ["-wal", "-journal"] {
            let with = |p: &Path| PathBuf::from(format!("{}{end}", p.display()));
            if with(from).exists() {
                fs::copy(with(from), with(to))?;
            }
        }
    }
    match fs::copy(from, to) {
        // Gone since it was listed.
        Err(e) if e.kind() == ErrorKind::NotFound && !from.exists() => Ok(()),
        done => done.map(|_| ()).with_context(|| format!("copying {name}")),
    }
}

fn is_sqlite(path: &Path) -> bool {
    let mut head = [0; 16];
    fs::File::open(path).and_then(|mut f| f.read_exact(&mut head)).is_ok()
        && head == *b"SQLite format 3\0"
}

fn copy_database(from: &Path, to: &Path) -> Result<()> {
    let beside = |end: &str| Path::new(&format!("{}{end}", from.display())).exists();
    let mut head = [0; 20];
    fs::File::open(from)?.read_exact(&mut head)?;
    let wal = head[18] == 2;
    if wal && !(beside("-wal") && beside("-shm")) {
        // To read it SQLite would have to make files beside the project's database. Nobody has
        // it open, so plain copies of the database and a log left by a crash are sound.
        for end in ["-wal", ""] {
            if end.is_empty() || beside(end) {
                let with = |p: &Path| PathBuf::from(format!("{}{end}", p.display()));
                fs::copy(with(from), with(to))?;
            }
        }
        return Ok(());
    }
    let flags = OpenFlags::SQLITE_OPEN_READ_ONLY | OpenFlags::SQLITE_OPEN_NO_MUTEX;
    let source = Connection::open_with_flags(from, flags)?;
    source.busy_timeout(Duration::from_secs(5))?;
    source.set_db_config(DbConfig::SQLITE_DBCONFIG_NO_CKPT_ON_CLOSE, true)?;
    let mut copy = Connection::open(to)?;
    Backup::new(&source, &mut copy)?.run_to_completion(1000, Duration::from_millis(1), None)?;
    copy.close().map_err(|(_, e)| e)?;
    Ok(fs::set_permissions(to, fs::metadata(from)?.permissions())?)
}

// ---- absolute paths ----

/// The text with the project's own data replaced by the server's, if it is in there. An absolute
/// path in `.env` would otherwise lead past the copy.
pub fn redirect(repo: &Repo, app: &Path, own: &[String], text: &str) -> Option<String> {
    let mut out = text.to_string();
    for path in own {
        let from = repo.root.join(path).display().to_string();
        let to = app.join(path).display().to_string();
        let mut new = String::new();
        let mut rest = &out[..];
        while let Some(at) = rest.find(&from) {
            let end = at + from.len();
            let goes_on = |c: char| c.is_alphanumeric() || "_-.".contains(c);
            let other = rest[end..].starts_with(goes_on)
                && !BESIDE.iter().any(|e| rest[end..].starts_with(e));
            new.push_str(&rest[..at]);
            new.push_str(if other { &from } else { &to });
            rest = &rest[end..];
        }
        new.push_str(rest);
        out = new;
    }
    (out != text).then_some(out)
}

/// Points the copied `.env` files to the copied data, and warns of those that lead a server to
/// the project's files.
pub fn settings(repo: &Repo, app: &Path, own: &[String], files: &[String]) -> Result<()> {
    let mut rules = Ignores::new(&repo.root, &repo.git);
    let mut shared = BTreeSet::new();
    for name in files {
        let Ok(mut text) = fs::read_to_string(app.join(name)) else { continue };
        if let Some(new) = redirect(repo, app, own, &text) {
            fs::write(app.join(name), &new).with_context(|| format!("copy of {name}"))?;
            text = new;
        }
        shared.extend(names(repo, &mut rules, &text).into_iter().map(|p| (name.clone(), p)));
    }
    for (_, value) in std::env::vars_os() {
        let value = value.to_string_lossy();
        let value = redirect(repo, app, own, &value).unwrap_or(value.into());
        shared.extend(
            names(repo, &mut rules, &value).into_iter().map(|p| ("the environment".into(), p)),
        );
    }
    for (place, path) in shared {
        eprintln!(
            "cfork dev: {place} names {path} by its full path, so this server uses the \
             project's. `--own {path}` gives it a copy."
        );
    }
    Ok(())
}

/// The project's ignored files that a text names by their full path.
fn names(repo: &Repo, rules: &mut Ignores, text: &str) -> BTreeSet<String> {
    let root = format!("{}/", repo.root.display());
    let parts = text.split(&root).skip(1);
    let ends = |c: char| c.is_whitespace() || "\"'`?#;:,".contains(c);
    let paths = parts.map(|p| p.split(ends).next().unwrap_or_default().to_string());
    let data = |p: &String| {
        let file = repo.root.join(p);
        file.is_file() && !p.split('/').any(skipped) && rules.ignored(p, false)
    };
    paths.filter(data).collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_the_own_path_is_redirected() {
        let repo = Repo { root: "/p".into(), git: "/p/.git".into() };
        let own = ["data/app.db".to_string()];
        let to = |text: &str| redirect(&repo, Path::new("/served"), &own, text);
        assert_eq!(
            to("A=file:/p/data/app.db?mode=rw\nB=/p/data/app.db").as_deref(),
            Some("A=file:/served/data/app.db?mode=rw\nB=/served/data/app.db")
        );
        assert_eq!(to("/p/data/app.db2 /p/data/app.db.bak /p/data/other"), None);
    }
}
