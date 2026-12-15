//! A real directory that Clusterfork keeps equal to a view. It never overwrites bytes it has not
//! seen: a file that differs from what was last written comes back to the caller to be recorded.

use crate::ignores::Ignores;
use crate::util;
use anyhow::{Context, Result};
use rustix::fs::{CWD, RenameFlags, renameat_with};
use rustix::io::Errno;
use std::collections::{BTreeMap, BTreeSet};
use std::fs::{self, Metadata};
use std::io::{self, Read};
use std::os::unix::fs::{MetadataExt, PermissionsExt};
use std::path::{Path, PathBuf};
use std::time::Duration;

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
    /// Closed empty files awaiting an Edit response. Their swap directories
    /// are still intact, so a restart will find them again.
    pub pending_empty: Vec<Replaced>,
}

fn stamp(m: &Metadata) -> Option<Stamp> {
    let nanos = |s: i64, n: i64| s as i128 * 1_000_000_000 + n as i128;
    let modified = nanos(m.mtime(), m.mtime_nsec());
    let now = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).ok()?;
    (now.as_nanos() as i128 - modified > 20_000_000).then_some(Stamp {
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
        Ok(Tree {
            root: root.into(),
            tmp,
            ignores: Ignores::new(root, git),
            known: BTreeMap::new(),
            unsaved: BTreeSet::new(),
            dirs: BTreeSet::new(),
            retry: true,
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
        (!text.is_empty()).then(|| text.into())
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
        out.extend(rest.iter().filter_map(|p| self.look(p)));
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
        for path in paths {
            let is_dir = fs::symlink_metadata(self.root.join(path)).is_ok_and(|m| m.is_dir());
            if is_dir {
                if !self.ignores.ignored(path, true) {
                    let (mut seen, mut found) = (BTreeSet::new(), Vec::new());
                    self.walk(path, &mut seen, &mut found);
                    out.extend(found.into_iter().map(|f| (f.path.clone(), f)));
                }
            } else if self.known.contains_key(path) || !self.ignores.ignored(path, false) {
                out.extend(self.look(path).map(|f| (path.clone(), f)));
            }
            // A directory that went takes its files along.
            let inside = format!("{path}/");
            let below =
                self.known.range(inside.clone()..).take_while(|(p, _)| p.starts_with(&inside));
            let below: Vec<String> = below.map(|(p, _)| p.clone()).collect();
            if !is_dir {
                out.extend(below.iter().filter_map(|p| Some((p.clone(), self.look(p)?))));
            }
        }
        out.into_values().collect()
    }

    fn look(&mut self, path: &str) -> Option<Found> {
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
            Ok(None) => return None,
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
    {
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
}
