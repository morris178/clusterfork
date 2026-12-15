//! The packages of a served directory: which ones it needs, and installing them beside everything
//! else, as that can take minutes in which others go on saving.

use crate::dev::{Files, check_unless, destination};
use crate::repo::Repo;
use anyhow::{Result, bail};
use serde_json::{Map, Value};
use std::collections::BTreeSet;
use std::fs;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, mpsc};
use std::thread::JoinHandle;
use std::time::{Duration, Instant};
use tempfile::TempDir;

type Names = BTreeSet<String>;

/// Goes up when `key` gives the same files another key.
pub const KEYS: u32 = 1;

/// How long to believe that an install fails. The next one may find the network again.
const BELIEVE: Duration = Duration::from_secs(60);

pub fn manifest(path: &str) -> bool {
    matches!(
        path.rsplit('/').next().unwrap(),
        "package.json"
            | "package-lock.json"
            | "npm-shrinkwrap.json"
            | "pnpm-lock.yaml"
            | "yarn.lock"
            | "bun.lock"
            | "bun.lockb"
            | "pnpm-workspace.yaml"
            | ".npmrc"
            | ".yarnrc.yml"
    )
}

fn is_package(path: &str) -> bool {
    path.rsplit('/').next() == Some("package.json")
}

fn parse(file: &[u8]) -> Option<Map<String, Value>> {
    serde_json::from_slice(file).ok()
}

/// Names what an install of these files gives. Of `package.json` only what package managers read
/// for that: a new script needs no packages.
pub fn key(files: &Files) -> String {
    const READ: [&str; 18] = [
        "bundleDependencies",
        "bundledDependencies",
        "catalog",
        "catalogs",
        "cpu",
        "dependencies",
        "dependenciesMeta",
        "devDependencies",
        "engines",
        "optionalDependencies",
        "os",
        "overrides",
        "packageManager",
        "patchedDependencies",
        "peerDependencies",
        "peerDependenciesMeta",
        "pnpm",
        "resolutions",
    ];
    let mut hasher = blake3::Hasher::new();
    for (path, file) in files.iter().filter(|(p, _)| manifest(p)) {
        let read = parse(&file.0).filter(|_| is_package(path)).map(|all| {
            let part = READ.iter().chain(&["workspaces"]).map(|name| all.get(*name));
            serde_json::to_vec(&part.collect::<Vec<_>>()).expect("it was JSON")
        });
        let bytes = read.as_deref().unwrap_or(&file.0);
        hasher.update(path.as_bytes()).update(&[0]).update(blake3::hash(bytes).as_bytes());
    }
    hasher.finalize().to_hex().to_string()
}

type File<'a> = Option<&'a Arc<crate::tree::State>>;

/// Whether two versions of a `package.json` differ in nothing a running server has read.
pub fn only_scripts(old: File, new: File) -> bool {
    let rest = |file: File| {
        let mut all = parse(&file?.0)?;
        all.remove("scripts");
        Some(all)
    };
    rest(old).is_some_and(|old| Some(old) == rest(new))
}

/// What cannot be shown before the new packages are there: the manifests themselves, files that
/// name a new package, and files that name one of those, as they may use what is new in it.
pub fn needing(shown: &Files, next: &Files, paths: &Names) -> Names {
    let packages = |files: &Files| -> BTreeSet<(String, String)> {
        let all = files.iter().filter(|(p, _)| is_package(p)).filter_map(|(_, f)| parse(&f.0));
        let lists = all.flat_map(|p| {
            ["dependencies", "devDependencies", "optionalDependencies", "peerDependencies"]
                .map(|name| p.get(name).and_then(Value::as_object).cloned())
        });
        lists.flatten().flatten().map(|(name, version)| (name, version.to_string())).collect()
    };
    let new: Names = packages(next).difference(&packages(shown)).map(|(n, _)| n.clone()).collect();
    let mut late: Names = paths.iter().filter(|p| manifest(p)).cloned().collect();
    // "chart", 'chart/auto'
    let mut signs: Vec<String> =
        new.iter().flat_map(|n| ['"', '\''].map(|q| format!("{q}{n}"))).collect();
    let mut ends = vec!['"', '\'', '/'];
    loop {
        let names = |files: &Files, path: &str| {
            let Some(file) = files.get(path).filter(|f| !f.0.contains(&0)) else { return false };
            let text = String::from_utf8_lossy(&file.0);
            signs.iter().any(|sign| {
                text.match_indices(&sign[..])
                    .any(|(i, _)| text[i + sign.len()..].starts_with(&ends[..]))
            })
        };
        let found: Vec<String> =
            paths.iter().filter(|p| !late.contains(*p) && names(next, p)).cloned().collect();
        if found.is_empty() {
            break;
        }
        // "./sales", '@/charts/sales.ts', and "./sales" for sales/index.ts
        signs = found.iter().map(|p| format!("/{}", module(p))).collect();
        ends = vec!['"', '\'', '.'];
        late.extend(found);
    }
    // The old version of a file that waits still needs what it names.
    let gone = paths.iter().filter(|p| !next.contains_key(*p) && !late.contains(*p));
    let gone = gone.filter(|p| {
        let sign = format!("/{}", module(p));
        let old = late.iter().filter_map(|l| shown.get(l));
        old.into_iter().any(|f| String::from_utf8_lossy(&f.0).contains(&sign))
    });
    let gone: Vec<String> = gone.cloned().collect();
    late.extend(gone);
    late
}

/// What an import calls a file.
fn module(path: &str) -> &str {
    let (dir, name) = path.rsplit_once('/').unwrap_or(("", path));
    match name.split('.').next().unwrap_or(name) {
        "index" if !dir.is_empty() => dir.rsplit('/').next().unwrap_or(dir),
        stem => stem,
    }
}

// ---- installing ----

struct Job {
    key: String,
    off: Arc<AtomicBool>,
    result: mpsc::Receiver<Result<TempDir>>,
    thread: JoinHandle<()>,
}

/// The installs for one directory. One at a time: another that is asked for takes its place.
#[derive(Default)]
pub struct Install {
    job: Option<Job>,
    /// Beside the directory, so that it only has to be moved.
    ready: Option<(String, TempDir)>,
    failed: Option<(String, String, Instant)>,
    /// Who hears that one is done. Without anybody they are waited for.
    tell: Option<Arc<dyn Fn() + Send + Sync>>,
}

impl Install {
    pub fn aside(&mut self, tell: impl Fn() + Send + Sync + 'static) {
        self.tell = Some(Arc::new(tell));
    }

    pub fn running(&self) -> bool {
        self.job.is_some()
    }

    /// A directory with the `node_modules` for these files in it, if they need one. `None` while
    /// it is not there yet.
    pub fn get(
        &mut self,
        repo: &Repo,
        root: &Path,
        files: &Files,
        key: &str,
    ) -> Result<Option<TempDir>> {
        if let Some((_, new)) = self.ready.take_if(|r| r.0 == key) {
            self.cancel();
            return Ok(Some(new));
        }
        if let Some((_, why, _)) =
            self.failed.as_ref().filter(|f| f.0 == key && f.2.elapsed() < BELIEVE)
        {
            bail!("{why}");
        }
        let beside = root.parent().expect("it is in a directory of ours").to_path_buf();
        let files: Files = files
            .iter()
            .filter(|(p, _)| manifest(p))
            .map(|(p, f)| (p.clone(), f.clone()))
            .collect();
        let Some(tell) = self.tell.clone() else {
            return prepare(repo, &beside, &files, key, &AtomicBool::new(false)).map(Some);
        };
        if self.job.as_ref().is_none_or(|j| j.key != key) {
            self.cancel();
            let off = Arc::new(AtomicBool::new(false));
            let (tx, result) = mpsc::channel();
            let (repo, name, stop) = (repo.clone(), key.to_string(), off.clone());
            let thread = std::thread::spawn(move || {
                let _ = tx.send(prepare(&repo, &beside, &files, &name, &stop));
                tell();
            });
            self.job = Some(Job { key: key.into(), off, result, thread });
        }
        Ok(None)
    }

    /// Takes the result. It may be from one that was called off; then the next is still at it.
    pub fn finished(&mut self) {
        let Some(result) = self.job.as_ref().and_then(|j| j.result.try_recv().ok()) else { return };
        let Some(job) = self.job.take() else { return };
        match result {
            Ok(new) => self.ready = Some((job.key, new)),
            Err(e) => self.failed = Some((job.key, format!("{e:#}"), Instant::now())),
        }
    }

    pub fn cancel(&mut self) {
        if let Some(job) = self.job.take() {
            job.off.store(true, Ordering::Relaxed);
            // It ends its package manager first.
            let _ = job.thread.join();
        }
    }
}

impl Drop for Install {
    fn drop(&mut self) {
        self.cancel();
    }
}

/// Installs once per set of dependencies. Never share a writable node_modules (Vite writes its
/// optimizer cache there), even with the gate.
fn prepare(
    repo: &Repo,
    beside: &Path,
    files: &Files,
    key: &str,
    off: &AtomicBool,
) -> Result<TempDir> {
    let limit = Duration::from_secs(120);
    let has = |name: &str| files.contains_key(name);
    let manager = if has("pnpm-lock.yaml") {
        Some(("pnpm", vec!["install", "--frozen-lockfile", "--ignore-scripts"]))
    } else if has("package-lock.json") || has("npm-shrinkwrap.json") {
        Some(("npm", vec!["ci", "--ignore-scripts", "--no-audit", "--no-fund", "--prefer-offline"]))
    } else if has("yarn.lock") {
        Some(("yarn", vec!["install", "--frozen-lockfile", "--ignore-scripts"]))
    } else if has("bun.lock") || has("bun.lockb") {
        Some(("bun", vec!["install", "--frozen-lockfile", "--ignore-scripts"]))
    } else {
        None
    };
    let new = tempfile::tempdir_in(beside)?;
    let from: Option<PathBuf> = if let Some((tool, args)) = manager {
        let cache = repo.views().join(".dev-deps");
        fs::create_dir_all(&cache)?;
        let cached = cache.join(key);
        if !cached.is_dir() {
            let work = tempfile::tempdir_in(&cache)?;
            for (path, file) in files {
                let to = destination(work.path(), path)?;
                fs::create_dir_all(to.parent().unwrap())?;
                fs::write(to, &file.0)?;
            }
            eprintln!("cfork dev: preparing {tool} dependencies");
            check_unless(Command::new(tool).args(args).current_dir(work.path()), limit, off)?;
            let modules = work.path().join("node_modules");
            fs::create_dir_all(&modules)?;
            if let Err(e) = fs::rename(modules, &cached)
                && !cached.is_dir()
            {
                return Err(e.into());
            }
        }
        Some(cached)
    } else {
        let modules = repo.root.join("node_modules");
        let same = match files.get("package.json") {
            Some(package) => fs::read(repo.root.join("package.json")).is_ok_and(|b| b == package.0),
            None => !repo.root.join("package.json").exists(),
        };
        (same && modules.symlink_metadata().is_ok_and(|m| m.is_dir())).then_some(modules)
    };
    if let Some(from) = from {
        let mut cp = Command::new("cp");
        cp.arg("-a");
        #[cfg(target_os = "linux")]
        cp.arg("--reflink=auto");
        #[cfg(target_os = "macos")]
        cp.arg("-c");
        let to = new.path().join("node_modules");
        check_unless(cp.arg(from).arg(&to), limit, off)?;
        crate::core::drop_link_back(&to)?;
    }
    Ok(new)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::dev::changed;

    fn files(all: &[(&str, &str)]) -> Files {
        let file = |text: &str| Arc::new((text.as_bytes().to_vec(), false));
        all.iter().map(|(p, text)| (p.to_string(), file(text))).collect()
    }

    #[test]
    fn what_counts_as_dependencies() {
        let with = |package: &str, lock: &str| {
            key(&files(&[("web/package.json", package), ("pnpm-lock.yaml", lock), ("a.ts", lock)]))
        };
        let base = with(r#"{"scripts": {}, "dependencies": {"a": "1"}}"#, "1");
        let same = |package: &str| with(package, "1") == base;
        assert!(same(r#"{"name": "x", "dependencies": {"a": "1"}, "scripts": {"dev": "vite"}}"#));
        assert!(!same(r#"{"dependencies": {"a": "2"}}"#));
        assert!(!same(r#"{"dependencies": {"a": "1"}, "pnpm": {"overrides": {"b": "1"}}}"#));
        assert!(!same(r#"{"dependencies": {"a": "1"}, "#), "half written");
        assert!(with(r#"{"dependencies": {"a": "1"}}"#, "2") != base);
    }

    #[test]
    fn what_waits_for_new_packages() {
        let shown = files(&[
            ("package.json", r#"{"dependencies": {"a": "1"}}"#),
            ("old.ts", "import './gone';"),
            ("gone.ts", ""),
            ("unused.ts", ""),
            ("app.ts", ""),
        ]);
        let next = files(&[
            ("package.json", r#"{"dependencies": {"a": "1", "@x/chart": "1"}}"#),
            ("old.ts", "import '@x/chart/auto';"),
            ("sales/index.ts", "import c from \"@x/chart\";"),
            ("page.ts", "import s from '@/sales';"),
            ("layout.ts", "import p from './page.ts';"),
            ("app.ts", "import a from 'a'; // not @x/chart"),
            ("new.ts", "import './app';"),
        ]);
        let late = needing(&shown, &next, &changed(&shown, &next));
        let late: Vec<&str> = late.iter().map(String::as_str).collect();
        let want = ["gone.ts", "layout.ts", "old.ts", "package.json", "page.ts", "sales/index.ts"];
        assert_eq!(late, want);
    }
}
