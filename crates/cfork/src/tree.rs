//! A real directory that Clusterfork keeps equal to a view. It never overwrites bytes it has not
//! seen: a file that differs from what was last written comes back to the caller to be recorded.

use crate::ignores::Ignores;
use crate::util;
use anyhow::{Context, Result};
use rustix::fs::{CWD, RenameFlags, renameat_with};
use rustix::io::Errno;
use std::collections::{BTreeMap, BTreeSet, HashMap};
use std::fs::{self, Metadata};
use std::io;
use std::os::unix::fs::{MetadataExt, PermissionsExt};
use std::path::{Path, PathBuf};
use std::time::Duration;
use unicode_normalization::UnicodeNormalization;

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
struct Stamp {
    size: u64,
    modified: i128,
    changed: i128,
    inode: u64,
}

#[derive(Clone, Debug)]
struct Known {
    hash: String,
    exec: bool,
    /// Lets a scan skip the file. `None` if it may have changed within the clock's resolution.
    stamp: Option<Stamp>,
}

/// Bytes, and whether the file is executable.
pub type State = (Vec<u8>, bool);

/// A file that is not as it was last written; `now` is `None` if it is gone.
#[derive(Clone, Debug)]
pub struct Found {
    pub path: String,
    pub now: Option<State>,
}

/// Published before a rename. If the staging name still has our inode, the
/// exchange never happened. No file there means nothing was displaced.
#[derive(serde::Serialize, serde::Deserialize)]
struct Intent {
    path: String,
    expected: Option<String>,
    staged: Option<u64>,
    through: u64,
}

pub struct Replaced {
    pub found: Found,
    pub through: u64,
    dir: PathBuf,
}

impl Replaced {
    /// Only after the log transaction commits. A crash during cleanup must
    /// leave either a complete intent or no displaced data.
    pub fn recorded(self) {
        if let Err(e) = discard(&self.dir) {
            eprintln!("cleaning {}: {e}", self.dir.display());
        }
    }
}

fn discard(dir: &Path) -> io::Result<()> {
    for name in ["file", "intent", "half"] {
        if let Err(e) = fs::remove_file(dir.join(name))
            && e.kind() != io::ErrorKind::NotFound
        {
            return Err(e);
        }
    }
    fs::remove_dir(dir)
}

pub struct Tree {
    pub root: PathBuf,
    /// For temporary files; on the same file system where possible.
    tmp: PathBuf,
    ignores: Ignores,
    known: BTreeMap<String, Known>,
    /// Changes to `known` that are not saved yet.
    pub unsaved: BTreeSet<String>,
    /// Directories worth watching, as of the last full scan.
    pub dirs: BTreeSet<PathBuf>,
    /// An editor still had a displaced file open for writing.
    pub retry: bool,
    /// Changed, but somebody has them open for writing, so nobody knows yet what they will be.
    pub busy: BTreeSet<String>,
    /// Closed empty files awaiting an Edit response. Their swap directories
    /// are still intact, so a restart will find them again.
    pub pending_empty: Vec<Replaced>,
    /// `a.ts` and `A.ts` are the same file here, as on most Macs.
    folds: bool,
}

/// The names in directories, to find out how a file is really called where capitals don't count.
#[derive(Default)]
struct Listing(HashMap<PathBuf, BTreeSet<String>>);

impl Listing {
    /// As much of the path as is there with the names it has there.
    fn real(&mut self, root: &Path, path: &str) -> String {
        let (mut at, mut out) = (root.to_path_buf(), Vec::new());
        for name in path.split('/') {
            let names = self.0.entry(at.clone()).or_insert_with(|| {
                let all = fs::read_dir(&at).into_iter().flatten().flatten();
                let all = all.filter_map(|e| e.file_name().into_string().ok());
                all.map(|n| composed(&n)).collect()
            });
            let lower = name.to_lowercase();
            let same = |n: &&String| n.to_lowercase() == lower;
            let real = if names.contains(name) { None } else { names.iter().find(same) };
            let real = real.map_or(name, String::as_str).to_string();
            at.push(&real);
            out.push(real);
        }
        out.join("/")
    }
}

/// "ü" as one letter, as Git has it on macOS. Programs there also write it as "u" with dots, and
/// both name the same file.
fn composed(name: &str) -> String {
    if name.is_ascii() { name.into() } else { name.nfc().collect() }
}

fn folds(dir: &Path) -> io::Result<bool> {
    let probe = dir.join("probe-case");
    fs::write(&probe, "")?;
    let folds = dir.join("PROBE-CASE").exists();
    fs::remove_file(probe)?;
    Ok(folds)
}

fn stamp(m: &Metadata) -> Option<Stamp> {
    let nanos = |s: i64, n: i64| s as i128 * 1_000_000_000 + n as i128;
    let modified = nanos(m.mtime(), m.mtime_nsec());
    let now = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).ok()?;
    // Some file systems have whole seconds, or only every other one.
    let coarse = m.mtime_nsec() == 0 && m.ctime_nsec() == 0;
    let sure_after = if coarse { 2_000_000_000 } else { 20_000_000 };
    (now.as_nanos() as i128 - modified > sure_after).then_some(Stamp {
        size: m.len(),
        modified,
        changed: nanos(m.ctime(), m.ctime_nsec()),
        inode: m.ino(),
    })
}

fn is_exec(m: &Metadata) -> bool {
    m.permissions().mode() & 0o100 != 0
}

impl Tree {
    pub fn new(root: &Path, git: &Path, tmp: PathBuf) -> Result<Tree> {
        fs::create_dir_all(&tmp).with_context(|| tmp.display().to_string())?;
        let folds = folds(&tmp).with_context(|| tmp.display().to_string())?;
        Ok(Tree {
            root: root.into(),
            tmp,
            folds,
            ignores: Ignores::new(root, git),
            known: BTreeMap::new(),
            unsaved: BTreeSet::new(),
            dirs: BTreeSet::new(),
            retry: true,
            busy: BTreeSet::new(),
            pending_empty: Vec::new(),
        })
    }

    /// States what the file on disk holds, without looking. The next scan will look: the file may
    /// have been written again since its bytes were read, and its time alone would not tell.
    pub fn adopt(&mut self, path: &str, now: Option<(String, bool)>) {
        match now {
            Some((hash, exec)) => self.expect(path, hash, exec),
            None => {
                self.known.remove(path);
            }
        }
        self.unsaved.insert(path.into());
    }

    /// As [`adopt`](Self::adopt), for what is saved already.
    pub fn expect(&mut self, path: &str, hash: String, exec: bool) {
        self.known.insert(path.into(), Known { hash, exec, stamp: None });
    }

    pub fn known(&self, path: &str) -> Option<(&str, bool)> {
        self.known.get(path).map(|k| (k.hash.as_str(), k.exec))
    }

    /// Files that had this content when last seen.
    pub fn paths_with(&self, hash: &str) -> Vec<String> {
        self.known.iter().filter(|(_, k)| k.hash == hash).map(|(p, _)| p.clone()).collect()
    }

    pub fn paths(&self) -> impl Iterator<Item = &String> {
        self.known.keys()
    }

    pub fn ignored(&mut self, path: &str) -> bool {
        !self.known.contains_key(path) && self.ignores.ignored(path, false)
    }

    /// Path relative to the root, if it is inside and can be a managed file.
    pub fn relative(&self, path: &Path) -> Option<String> {
        let mut clean = PathBuf::new();
        for part in path.components() {
            match part {
                std::path::Component::ParentDir => {
                    clean.pop();
                }
                std::path::Component::CurDir => {}
                part => clean.push(part),
            }
        }
        let inside = clean.strip_prefix(&self.root).map(Path::to_path_buf).ok().or_else(|| {
            let dir = clean.parent()?.canonicalize().ok()?;
            dir.join(clean.file_name()?).strip_prefix(&self.root).map(Path::to_path_buf).ok()
        })?;
        let text = inside.to_str()?;
        if text.is_empty() {
            return None;
        }
        let path = self.as_known(text.into());
        if self.folds && !self.known.contains_key(&path) {
            return Some(Listing::default().real(&self.root, &path));
        }
        Some(path)
    }

    /// The path with composed letters, unless Git has it otherwise.
    fn as_known(&self, path: String) -> String {
        if path.is_ascii() || !(self.folds || cfg!(target_os = "macos")) {
            return path;
        }
        let inside = format!("{path}/");
        let below = self.known.range(inside.clone()..).next();
        if self.known.contains_key(&path) || below.is_some_and(|(p, _)| p.starts_with(&inside)) {
            return path;
        }
        composed(&path)
    }

    // ---- reading ----

    /// Everything that changed without us.
    pub fn scan(&mut self) -> Vec<Found> {
        self.ignores.refresh();
        self.dirs.clear();
        let mut seen = BTreeSet::new();
        let mut out = Vec::new();
        self.walk("", &mut seen, &mut out);
        // Known files in ignored places, and those that are gone.
        let rest: Vec<String> = self.known.keys().filter(|p| !seen.contains(*p)).cloned().collect();
        let mut names = Listing::default();
        out.extend(rest.iter().filter_map(|p| self.look_for(p, &mut names)));
        out
    }

    fn walk(&mut self, dir: &str, seen: &mut BTreeSet<String>, out: &mut Vec<Found>) {
        let at = self.root.join(dir);
        let Ok(entries) = fs::read_dir(&at) else { return };
        self.dirs.insert(at);
        for entry in entries.flatten() {
            let name = entry.file_name();
            let (Some(name), Ok(kind)) = (name.to_str(), entry.file_type()) else { continue };
            let path = if dir.is_empty() { name.to_string() } else { format!("{dir}/{name}") };
            let path = self.as_known(path);
            if kind.is_dir() {
                // A repository of its own is not ours.
                if !self.ignores.here(&path, true) && !entry.path().join(".git").exists() {
                    self.walk(&path, seen, out);
                }
            } else if kind.is_file()
                && (self.known.contains_key(&path) || !self.ignores.here(&path, false))
            {
                out.extend(self.look(&path));
                seen.insert(path);
            }
        }
    }

    /// Looks at some paths; for a directory at everything in it.
    pub fn check(&mut self, paths: &BTreeSet<String>) -> Vec<Found> {
        if paths.iter().any(|p| p.ends_with(".gitignore")) {
            self.ignores.refresh();
        }
        let mut out: BTreeMap<String, Found> = BTreeMap::new();
        let mut names = Listing::default();
        for path in paths {
            let is_dir = fs::symlink_metadata(self.root.join(path)).is_ok_and(|m| m.is_dir());
            if is_dir {
                if !self.ignores.ignored(path, true) {
                    let (mut seen, mut found) = (BTreeSet::new(), Vec::new());
                    self.walk(path, &mut seen, &mut found);
                    out.extend(found.into_iter().map(|f| (f.path.clone(), f)));
                }
            } else if self.known.contains_key(path) || !self.ignores.ignored(path, false) {
                out.extend(self.look_for(path, &mut names).map(|f| (path.clone(), f)));
            }
            // A directory that went takes its files along.
            let inside = format!("{path}/");
            let below =
                self.known.range(inside.clone()..).take_while(|(p, _)| p.starts_with(&inside));
            let below: Vec<String> = below.map(|(p, _)| p.clone()).collect();
            if !is_dir {
                let found = |p: &String| Some((p.clone(), self.look_for(p, &mut names)?));
                out.extend(below.iter().filter_map(found));
            }
        }
        out.into_values().collect()
    }

    /// Looks at a path that nobody has read in its directory. A file whose name has other capitals
    /// now is gone under the old one, although it could still be opened.
    fn look_for(&mut self, path: &str, names: &mut Listing) -> Option<Found> {
        if self.folds && self.known.contains_key(path) && names.real(&self.root, path) != path {
            return Some(Found { path: path.into(), now: None });
        }
        self.look(path)
    }

    fn look(&mut self, path: &str) -> Option<Found> {
        self.busy.remove(path);
        let at = self.root.join(path);
        let gone = |known: bool| known.then(|| Found { path: path.into(), now: None });
        let known = self.known.get_mut(path);
        let m = match fs::symlink_metadata(&at) {
            Ok(m) if m.is_file() => m,
            // Symlinks and the like are left to Git.
            Ok(_) => return gone(known.is_some()),
            Err(e)
                if matches!(e.kind(), io::ErrorKind::NotFound | io::ErrorKind::NotADirectory) =>
            {
                return gone(known.is_some());
            }
            Err(e) => {
                eprintln!("cannot stat {}: {e}", at.display());
                return None;
            }
        };
        let (now, exec) = (stamp(&m), is_exec(&m));
        if let Some(k) = &known
            && k.stamp.is_some()
            && k.stamp == now
            && k.exec == exec
        {
            return None;
        }
        let bytes = match settled_read(&at) {
            Ok(Some(bytes)) => bytes,
            Ok(None) => {
                self.busy.insert(path.into());
                return None;
            }
            Err(e) if e.kind() == io::ErrorKind::NotFound => return gone(known.is_some()),
            Err(e) => {
                eprintln!("cannot read {}: {e}", at.display());
                return None;
            }
        };
        if let Some(k) = known
            && k.hash == util::hash(&bytes)
            && k.exec == exec
        {
            k.stamp = now;
            return None;
        }
        Some(Found { path: path.into(), now: Some((bytes, exec)) })
    }

    // ---- writing ----

    /// A patch has to check *all* its destinations before recording any of them.
    /// Like put, check the directory for rename, even when the file is read-only.
    #[cfg(feature = "relay")]
    pub fn check_put(&self, path: &str) -> Result<()> {
        use anyhow::ensure;
        use rustix::fs::{Access, access};

        ensure!(!self.busy.contains(path), "{path} is being written. Try again.");
        let at = self.root.join(path);
        if at.try_exists()? {
            ensure!(fs::symlink_metadata(&at)?.is_file(), "{path} is not a regular file.");
        }
        let parent = at.ancestors().skip(1).find(|p| p.exists()).context("no parent directory")?;
        ensure!(parent.is_dir(), "{} is not a directory.", parent.display());
        access(parent, Access::WRITE_OK | Access::EXEC_OK)
            .with_context(|| format!("Cannot write {path}"))?;
        ensure!(
            parent.metadata()?.dev() == self.tmp.metadata()?.dev(),
            "{path} is on a different file system and cannot be swapped safely."
        );
        Ok(())
    }

    /// The file and its intent live together, outside the watched tree. Only
    /// rename may remove bytes from the project. Copy then unlink would race a
    /// second save (including across file systems), so leave such paths stuck.
    pub fn put(
        &mut self,
        path: &str,
        want: Option<(&[u8], bool)>,
        through: u64,
    ) -> Result<Option<Replaced>> {
        let at = self.root.join(path);
        if self.folds && !self.known.contains_key(path) {
            let other = Listing::default().real(&self.root, path);
            if other != path && want.is_none() {
                return Ok(None);
            }
            // Only its capitals change. What is put there now would keep the old name.
            if self.known.contains_key(&other) && self.put(&other, None, through)?.is_some() {
                // Somebody's bytes, which `sweep` finds.
                self.retry = true;
            }
        }
        let here = match fs::symlink_metadata(&at) {
            Ok(m) if m.is_file() => Some(m),
            Ok(_) => anyhow::bail!("{} is not a regular file; left alone", at.display()),
            Err(e) if e.kind() == io::ErrorKind::NotFound => None,
            Err(e) => return Err(e.into()),
        };
        if want.is_none() && here.is_none() {
            self.adopt(path, None);
            return Ok(None);
        }
        let dir = tempfile::Builder::new().prefix("swap-").tempdir_in(&self.tmp)?;
        let tmp = dir.path().join("file");
        let staged = if let Some((bytes, exec)) = want {
            if let Some(parent) = at.parent() {
                fs::create_dir_all(parent)?;
            }
            fs::write(&tmp, bytes)?;
            let mode = here.as_ref().map_or(0o644, |m| m.permissions().mode() & 0o777);
            let mode = if exec { mode | (mode & 0o444) >> 2 | 0o100 } else { mode & !0o111 };
            fs::set_permissions(&tmp, fs::Permissions::from_mode(mode))?;
            Some(fs::metadata(&tmp)?.ino())
        } else {
            None
        };
        let intent = Intent {
            path: path.into(),
            expected: self.known.get(path).map(|k| k.hash.clone()),
            staged,
            through,
        };
        let half = dir.path().join("half");
        fs::write(&half, serde_json::to_vec(&intent)?)?;
        fs::rename(half, dir.path().join("intent"))?;
        let dir = dir.keep();
        #[cfg(test)]
        crate::recovery_tests::kill_at("staged");
        let result = if want.is_some() {
            self.swap(&tmp, &at)
        } else {
            fs::rename(&at, &tmp).with_context(|| at.display().to_string())
        };
        if let Err(e) = result {
            discard(&dir)?;
            return Err(e);
        }
        #[cfg(test)]
        crate::recovery_tests::kill_at("swapped");
        self.adopt(path, want.map(|(bytes, exec)| (util::hash(bytes), exec)));
        if want.is_none() {
            let mut parent = at.parent();
            while let Some(d) = parent.filter(|d| *d != self.root && fs::remove_dir(d).is_ok()) {
                parent = d.parent();
            }
        }
        self.retire(dir, intent)
    }

    /// Puts `tmp` at `at` in one step.
    fn swap(&self, tmp: &Path, at: &Path) -> Result<()> {
        for _ in 0..4 {
            match renameat_with(CWD, tmp, CWD, at, RenameFlags::NOREPLACE) {
                Ok(()) => return Ok(()),
                Err(Errno::EXIST) => {}
                Err(e) => return Err(e).with_context(|| at.display().to_string()),
            }
            match renameat_with(CWD, tmp, CWD, at, RenameFlags::EXCHANGE) {
                Ok(()) => return Ok(()),
                Err(Errno::NOENT) => {}
                Err(e) => return Err(e).with_context(|| at.display().to_string()),
            }
        }
        anyhow::bail!("{} keeps changing", at.display())
    }

    fn retire(&mut self, dir: PathBuf, intent: Intent) -> Result<Option<Replaced>> {
        let file = dir.join("file");
        match fs::symlink_metadata(&file) {
            Ok(m) if intent.staged == Some(m.ino()) => {}
            Ok(m) if m.is_file() => {
                let Some(bytes) = settled_read(&file)? else {
                    self.retry = true;
                    return Ok(None);
                };
                if intent.expected != Some(util::hash(&bytes)) {
                    let found = Found { path: intent.path, now: Some((bytes, is_exec(&m))) };
                    return Ok(Some(Replaced { found, dir, through: intent.through }));
                }
            }
            Ok(_) => anyhow::bail!("non-file displaced to {}", file.display()),
            Err(e) if e.kind() == io::ErrorKind::NotFound => {}
            Err(e) => return Err(e.into()),
        }
        discard(&dir)?;
        Ok(None)
    }

    /// On startup and after an editor closes an inode we moved out of the way.
    pub fn sweep(&mut self) -> Result<Vec<Replaced>> {
        let mut out = Vec::new();
        if !std::mem::take(&mut self.retry) {
            return Ok(out);
        }
        for entry in fs::read_dir(&self.tmp)? {
            let entry = entry?;
            if !entry.file_type()?.is_dir()
                || !entry.file_name().as_encoded_bytes().starts_with(b"swap-")
            {
                continue;
            }
            let dir = entry.path();
            if self.pending_empty.iter().any(|r| r.dir == dir) {
                continue;
            }
            let intent = match fs::read(dir.join("intent")) {
                Ok(bytes) => serde_json::from_slice::<Intent>(&bytes)?,
                Err(e) if e.kind() == io::ErrorKind::NotFound => {
                    // Interrupted before publishing the intent, or during cleanup.
                    discard(&dir)?;
                    continue;
                }
                Err(e) => return Err(e.into()),
            };
            anyhow::ensure!(cfork_core::valid_path(&intent.path), "invalid swap path");
            if let Some(old) = self.retire(dir, intent)? {
                out.push(old);
            }
        }
        Ok(out)
    }
}

/// A writer can be suspended indefinitely after truncating, or halfway
/// through a save. On Linux a read lease excludes such a writer for the
/// duration of this single read. Closing the descriptor releases the lease.
pub fn settled_read(at: &Path) -> io::Result<Option<Vec<u8>>> {
    #[cfg(target_os = "linux")]
    if !crate::system::like_macos() {
        use std::io::Read;
        use std::os::fd::AsRawFd;
        use std::sync::{Arc, OnceLock, atomic::AtomicBool};
        // A competing open sends SIGIO. No signal handling work is needed:
        // the descriptor is closed before doing any merging or waiting.
        static READY: OnceLock<bool> = OnceLock::new();
        let ready = READY.get_or_init(|| {
            signal_hook::flag::register(libc::SIGIO, Arc::new(AtomicBool::new(false))).is_ok()
        });
        if *ready {
            let mut file = fs::File::open(at)?;
            // SAFETY: integer argument and a live, read-only descriptor.
            if unsafe { libc::fcntl(file.as_raw_fd(), libc::F_SETLEASE, libc::F_RDLCK) } == 0 {
                let mut bytes = Vec::new();
                file.read_to_end(&mut bytes)?;
                return Ok(Some(bytes));
            }
            if io::Error::last_os_error().raw_os_error() == Some(libc::EAGAIN) {
                return Ok(None);
            }
        }
    }
    // Other owners, kernels and file systems may not permit leases.
    guessed_read(at).map(Some)
}

/// Reads a file, waiting a little if somebody is in the middle of writing it in place.
fn guessed_read(at: &Path) -> io::Result<Vec<u8>> {
    let mut bytes = fs::read(at)?;
    for _ in 0..5 {
        let m = fs::symlink_metadata(at)?;
        if stamp(&m).is_some() && m.len() == bytes.len() as u64 {
            break;
        }
        // Written in the last few milliseconds. Empty or changing means it is not finished.
        std::thread::sleep(Duration::from_millis(2));
        let again = fs::read(at)?;
        let same = again == bytes;
        bytes = again;
        if same && !bytes.is_empty() {
            break;
        }
    }
    Ok(bytes)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_write_right_after_the_reading_is_noticed() {
        let dir = tempfile::tempdir().unwrap();
        let (root, tmp) = (dir.path().join("project"), dir.path().join("tmp"));
        fs::create_dir_all(root.join(".git")).unwrap();
        let mut tree = Tree::new(&root, &root.join(".git"), tmp).unwrap();
        fs::write(root.join("a.txt"), "").unwrap();
        let first = tree.scan().pop().unwrap().now.unwrap().0;
        // The writer goes on while the first half is being recorded.
        fs::write(root.join("a.txt"), "done\n").unwrap();
        std::thread::sleep(Duration::from_millis(30));
        tree.adopt("a.txt", Some((util::hash(&first), false)));
        let found = tree.check(&BTreeSet::from(["a.txt".to_string()]));
        assert_eq!(found[0].now, Some((b"done\n".to_vec(), false)));
    }
    /// A folder where capitals don't count, or `None`: see `tests/like-macos.sh`.
    fn folding() -> Option<(tempfile::TempDir, PathBuf, Tree)> {
        let dir = tempfile::tempdir().unwrap();
        let (root, tmp) = (dir.path().join("project"), dir.path().join("tmp"));
        fs::create_dir_all(root.join(".git")).unwrap();
        let tree = Tree::new(&root, &root.join(".git"), tmp).unwrap();
        tree.folds.then_some((dir, root, tree))
    }

    /// Records what is found, as the caller does.
    fn settle(tree: &mut Tree) -> Vec<(String, bool)> {
        let found = tree.scan();
        for f in &found {
            let now = f.now.as_ref().map(|(bytes, exec)| (util::hash(bytes), *exec));
            tree.adopt(&f.path, now);
        }
        let mut found: Vec<_> = found.into_iter().map(|f| (f.path, f.now.is_some())).collect();
        found.sort();
        found
    }

    fn names(dir: &Path) -> Vec<String> {
        let all = fs::read_dir(dir).unwrap().flatten();
        let mut all: Vec<_> = all.map(|e| e.file_name().into_string().unwrap()).collect();
        all.sort();
        all
    }

    #[test]
    fn a_path_is_what_the_folder_calls_it() {
        let Some((_dir, root, mut tree)) = folding() else { return };
        fs::create_dir(root.join("Src")).unwrap();
        fs::write(root.join("Src/App.ts"), "one\n").unwrap();
        // Both before it is known and after.
        for _ in 0..2 {
            for asked in ["Src/App.ts", "src/app.ts", "SRC/../src/APP.ts"] {
                assert_eq!(tree.relative(&root.join(asked)).unwrap(), "Src/App.ts");
            }
            settle(&mut tree);
        }
        assert_eq!(tree.relative(&root.join("src/New.ts")).unwrap(), "Src/New.ts");
        assert_eq!(tree.relative(&root.join("none/A/b")).unwrap(), "none/A/b");
    }

    #[test]
    fn other_capitals_are_another_name() {
        let Some((_dir, root, mut tree)) = folding() else { return };
        fs::write(root.join("app.ts"), "one\n").unwrap();
        settle(&mut tree);
        // In two steps, as Linux does nothing in one.
        fs::rename(root.join("app.ts"), root.join("x")).unwrap();
        fs::rename(root.join("x"), root.join("App.ts")).unwrap();
        let both = BTreeSet::from(["App.ts".to_string(), "app.ts".to_string()]);
        let found = tree.check(&both);
        assert_eq!(found.len(), 2, "{found:?}");
        assert_eq!(settle(&mut tree), [("App.ts".into(), true), ("app.ts".into(), false)]);
        assert_eq!(settle(&mut tree), []);
        // And back, by us, in whatever order.
        tree.put("app.ts", Some((b"one\n", false)), 1).unwrap();
        tree.put("App.ts", None, 1).unwrap();
        assert_eq!(names(&root), [".git", "app.ts"]);
        assert_eq!(fs::read(root.join("app.ts")).unwrap(), b"one\n");
        std::thread::sleep(Duration::from_millis(30));
        assert_eq!(settle(&mut tree), []);
    }

    #[test]
    fn what_somebody_saved_meanwhile_is_kept_when_capitals_change() {
        let Some((_dir, root, mut tree)) = folding() else { return };
        fs::write(root.join("app.ts"), "one\n").unwrap();
        settle(&mut tree);
        fs::write(root.join("app.ts"), "by hand\n").unwrap();
        tree.sweep().unwrap();
        tree.put("App.ts", Some((b"two\n", false)), 1).unwrap();
        let found = tree.sweep().unwrap();
        assert_eq!(found.len(), 1);
        assert_eq!(found[0].found.path, "app.ts");
        assert_eq!(found[0].found.now.as_ref().unwrap().0, b"by hand\n");
        assert_eq!(names(&root), [".git", "App.ts"]);
    }

    #[test]
    fn an_umlaut_is_one_letter_however_it_is_written() {
        let Some((_dir, root, mut tree)) = folding() else { return };
        let (one, two) = ("\u{fc}bung", "u\u{308}bung");
        fs::create_dir(root.join(two)).unwrap();
        fs::write(root.join(two).join("a\u{308}.md"), "one\n").unwrap();
        let path = format!("{one}/\u{e4}.md");
        assert_eq!(settle(&mut tree), [(path.clone(), true)]);
        assert_eq!(settle(&mut tree), []);
        for dir in [one, two] {
            assert_eq!(tree.relative(&root.join(dir).join("\u{e4}.md")).unwrap(), path);
        }
        // Git has it the other way here.
        let odd = "o\u{308}.md";
        fs::write(root.join(odd), "two\n").unwrap();
        tree.adopt(odd, Some((util::hash(b"two\n"), false)));
        assert_eq!(settle(&mut tree), []);
    }
}
