//! Directories that are kept between runs, so that a compiler need not start from zero each time.
//!
//! Cargo, make and cmake go by absolute paths and by the times of files. So what is kept is not
//! the output alone but the whole directory, at a path that stays the same, and from one view to
//! the next only the files that differ are written. One user at a time: whoever else comes gets
//! another, or waits if it is for the same view.

use crate::dev::Files;
use crate::relay::cfork;
use crate::repo::{Repo, output};
use crate::system;
use crate::util;
use anyhow::{Context, Result, bail, ensure};
use rustix::fs::{FlockOperation, flock};
use std::collections::BTreeSet;
use std::ffi::OsString;
use std::fs::{self, File};
use std::io::{ErrorKind, Read, Seek, Write};
use std::os::unix::fs::MetadataExt;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::time::{Duration, SystemTime};

/// For checks and the tests of landings.
pub const RUN: &str = "run";
/// For the check of last-good.
pub const GATE: &str = "gate";
/// For servers and programs.
pub const DEV: &str = "dev";

const LIMIT: u64 = 20 << 30;
/// Whoever has not used one for so long can wait for a build.
const OLD: Duration = Duration::from_secs(30 * 24 * 3600);

/// Beside a folder with builds that also has data of its own, which is never cleared: which.
pub const DATA: &str = "own";

/// Set for what runs in a copy, which would wait for itself if it wanted the same one.
const INSIDE: &str = "CFORK_COPY";

fn home(repo: &Repo) -> PathBuf {
    repo.views().join(".builds")
}

/// Whether a directory is in one that is kept.
pub fn is_kept(repo: &Repo, dir: &Path) -> bool {
    dir.starts_with(home(repo)) && !dir.components().any(|c| c.as_os_str() == "..")
}

/// A kept directory, for as long as this is there.
pub struct Kept {
    /// What is in it belongs to a view and to what was built there.
    pub path: PathBuf,
    /// None inside of a command that has it already.
    pub lock: Option<File>,
    _permit: Option<crate::check_queue::Permit>,
    repo: Repo,
}

impl Kept {
    /// A directory for this view: the one it had last, or else the one used last, as that has
    /// most of what is needed. `who` is told to whoever waits for it. Without `wait` a second one
    /// is made for the same view.
    pub fn take(repo: &Repo, purpose: &str, view: &str, who: &str, wait: bool) -> Result<Self> {
        Self::take_while(repo, purpose, view, who, wait, &mut || Ok(()))
    }

    /// Keep a landing's deadline and reservation checks live while it waits.
    pub fn take_while(
        repo: &Repo,
        purpose: &str,
        view: &str,
        who: &str,
        wait: bool,
        watch: crate::output::Watch<'_>,
    ) -> Result<Self> {
        if let Some(dir) = std::env::var_os(INSIDE).map(PathBuf::from)
            && is_kept(repo, &dir)
            && name(&dir).starts_with(purpose)
            && view_of(dir.parent().context("no parent")?) == view
            && view != "shared"
        {
            return Ok(Self { path: dir, lock: None, repo: repo.clone(), _permit: None });
        }
        let permit = if purpose == RUN {
            crate::check_queue::Permit::take(repo, view, who, watch)?
        } else {
            None
        };
        Self::allocate(repo, purpose, view, who, wait, watch, permit)
    }

    /// The shared coordinator has already admitted this caller. Subscribers
    /// never acquire a second permit or take a build directory.
    pub fn shared(
        repo: &Repo,
        by: &str,
        _permit: &crate::check_queue::Permit,
        overlap: bool,
    ) -> Result<Self> {
        let who = format!("{by}, who runs shared validation");
        let view = if overlap { "shared-next" } else { "shared" };
        Self::allocate(repo, RUN, view, &who, true, &mut || Ok(()), None)
    }

    fn allocate(
        repo: &Repo,
        purpose: &str,
        view: &str,
        who: &str,
        wait: bool,
        watch: crate::output::Watch<'_>,
        permit: Option<crate::check_queue::Permit>,
    ) -> Result<Self> {
        let mut told = String::new();
        let (slot, mut lock) = loop {
            let all = Locked::new(repo)?;
            let mut slots = slots(repo, purpose)?;
            slots.sort_by_key(|s| (view_of(s) != view, std::cmp::Reverse(used(s))));
            let mut busy = None;
            let mut free = None;
            for slot in &slots {
                let lock = open(&slot.join("lock"))?;
                if try_lock(&lock)? {
                    free = Some((slot.clone(), lock));
                    break;
                }
                if wait && view_of(slot) == view {
                    busy = Some(lock);
                    break;
                }
            }
            if let Some(mut lock) = busy {
                drop(all);
                watch()?;
                let mut who = String::new();
                lock.read_to_string(&mut who)?;
                if !who.is_empty() && who != told {
                    eprintln!("cfork: waiting for {who}, in the same copy");
                    told = who;
                }
                std::thread::sleep(Duration::from_millis(100));
                continue;
            }
            let (slot, lock) = match free {
                Some(free) => free,
                None => {
                    let n = (1..).find(|n| !home(repo).join(format!("{purpose}-{n}")).exists());
                    let slot = home(repo).join(format!("{purpose}-{}", n.expect("there is one")));
                    fs::create_dir_all(&slot)?;
                    let lock = open(&slot.join("lock"))?;
                    ensure!(try_lock(&lock)?, "{} is in use", slot.display());
                    (slot, lock)
                }
            };
            next_second(used(&slot));
            // Others must see whose it is before they choose.
            fs::write(slot.join("view"), view)?;
            break (slot, lock);
        };
        let limit = limit(repo)?;
        if size(&slot) > limit {
            eprintln!(
                "cfork: the builds in {} have grown over the limit of {}, so this one starts from \
                 zero. `git config cfork.cache 40g` allows more",
                slot.display(),
                util::bytes(limit)
            );
            empty(&slot)?;
            fs::write(slot.join("view"), view)?;
        }
        // Not true any more; after a crash it is measured again.
        remove(&slot.join("size"))?;
        lock.set_len(0)?;
        lock.rewind()?;
        write!(lock, "{who}")?;
        // Only what is served is called so.
        let path = slot.join(if purpose == GATE { "candidate" } else { "app" });
        // Left by a Git that was killed. Nobody else is in here.
        let _ = fs::remove_file(beside(&path, ".index.lock"));
        fs::create_dir_all(&path)?;
        Ok(Self { path, lock: Some(lock), repo: repo.clone(), _permit: permit })
    }
}

impl Drop for Kept {
    fn drop(&mut self) {
        if self.lock.is_some() {
            done(&self.repo, &self.path);
        }
    }
}

/// After the use of a kept directory, while it is still locked: notes its size, and makes room.
pub fn done(repo: &Repo, path: &Path) {
    let Some(slot) = path.parent() else { return };
    let tidy = || -> Result<()> {
        fs::write(slot.join("size"), measure(slot).to_string())?;
        // Its time says when it was used last.
        fs::write(slot.join("view"), view_of(slot))?;
        trim(repo, slot)
    };
    if let Err(e) = tidy() {
        eprintln!("cfork: tidying up the builds that are kept: {e:#}");
    }
}

/// Removes what was used longest ago until the rest is within the limit.
fn trim(repo: &Repo, current: &Path) -> Result<()> {
    let limit = limit(repo)?;
    let _all = Locked::new(repo)?;
    let mut slots = all(repo)?;
    slots.sort_by_key(|s| std::cmp::Reverse(used(s)));
    let mut total = size(current);
    for slot in slots.iter().filter(|s| *s != current) {
        let size = size(slot);
        let old = used(slot).elapsed().is_ok_and(|t| t > OLD);
        if size > 0 && (old || total + size > limit) {
            let lock = lock_of(slot)?;
            if try_lock(&lock)? {
                clear(repo, slot)?;
                continue;
            }
        }
        total += size;
    }
    for dir in former(repo)? {
        remove_former(&dir)?;
    }
    Ok(())
}

/// The `make` that comes with macOS is so old that it goes by whole seconds: what is written in the
/// second in which something was built counts as built already. So this waits for the next one.
pub fn next_second(built: SystemTime) {
    if system::like_macos() {
        std::thread::sleep(until_next(built, SystemTime::now()));
    }
}

/// How long it takes until a file that is written gets the time of a later second.
fn until_next(built: SystemTime, now: SystemTime) -> Duration {
    // The clock by which files get their time can be some milliseconds behind.
    const BEHIND: Duration = Duration::from_millis(20);
    let since = |t: SystemTime| t.duration_since(SystemTime::UNIX_EPOCH).unwrap_or_default();
    let next = Duration::from_secs(since(built).as_secs() + 1) + BEHIND;
    let wait = next.saturating_sub(since(now));
    // With more than that the clock was set back, and waiting for it can take for ever.
    if wait > Duration::from_secs(1) + BEHIND { Duration::ZERO } else { wait }
}

// ---- for `cfork doctor` and `cfork clean` ----

/// Copies as they were before there was one place for them: one per view, for ever.
fn former(repo: &Repo) -> Result<Vec<PathBuf>> {
    let mut all = vec![];
    for entry in entries(&repo.views())? {
        let name = name_of(&entry);
        let ours = name.starts_with("check-") || name.starts_with("land-");
        // A hidden branch may have such a name, but no index beside its directory.
        if ours && entry.is_dir() && beside(&entry, ".index").exists() {
            all.push(entry);
        }
    }
    Ok(all)
}

/// Returns whether it was free.
fn remove_former(dir: &Path) -> Result<bool> {
    let lock = open(&beside(dir, ".lock"))?;
    if !try_lock(&lock)? {
        return Ok(false);
    }
    remove(dir)?;
    for end in [".index", ".modules", ".modules-lock", ".log", ".lock"] {
        remove(&beside(dir, end))?;
    }
    remove(&dir.with_extension("log"))?;
    Ok(true)
}

/// What servers left that ended without cleaning up, and whether one runs.
fn servers(repo: &Repo) -> Result<(Vec<PathBuf>, bool)> {
    let (mut left, mut runs) = (vec![], false);
    for dir in entries(&repo.views().join(".dev"))? {
        let Ok(lock) = File::open(dir.join("server")) else { continue };
        if !try_lock(&lock)? {
            runs = true;
        } else if name_of(&dir).starts_with(".tmp") {
            // The others have data of their own, and perhaps builds, which `all` has.
            left.push(dir);
        }
    }
    for slot in slots(repo, DEV)? {
        runs |= !try_lock(&open(&slot.join("lock"))?)?;
    }
    Ok((left, runs))
}

/// Takes away what servers left that were killed, so that it does not pile up. Nobody waits for that.
pub fn sweep(repo: &Repo) {
    // One that starts at this moment may not hold its lock yet.
    let old = |dir: &PathBuf| {
        let time = dir.join("server").metadata().and_then(|m| m.modified());
        time.is_ok_and(|t| t.elapsed().is_ok_and(|t| t > Duration::from_secs(60)))
    };
    let left = servers(repo).map(|s| s.0).unwrap_or_default();
    let left: Vec<_> = left.into_iter().filter(old).collect();
    std::thread::spawn(move || {
        for dir in left {
            if let Err(e) = remove(&dir) {
                eprintln!("cfork dev: removing {}, left by an earlier run: {e:#}", dir.display());
            }
        }
    });
}

/// A line for `cfork doctor`.
pub fn describe(repo: &Repo) -> Result<String> {
    let slots: Vec<u64> = all(repo)?.iter().map(|s| size(s)).filter(|s| *s > 64 << 10).collect();
    let packages = measure(&repo.views().join(".dev-deps"));
    let left = former(repo)?.iter().chain(&servers(repo)?.0).map(|d| measure(d)).sum::<u64>();
    let mut parts = vec![format!(
        "{}, {} of at most {} (git config cfork.cache)",
        util::plural(slots.len(), "kept build"),
        util::bytes(slots.iter().sum()),
        util::bytes(limit(repo)?)
    )];
    if packages > 0 {
        parts.push(format!("{} of installed packages", util::bytes(packages)));
    }
    if left > 0 {
        parts.push(format!("{} left over from earlier runs", util::bytes(left)));
    }
    let none = slots.is_empty() && packages + left == 0;
    let clear = if none { "" } else { concat!(". `", cfork!(), " clean` clears it") };
    Ok(format!("{}, in {}{clear}", parts.join("; "), repo.views().display()))
}

/// Clears everything that is made again when it is needed, but for what is in use.
pub fn clean(repo: &Repo) -> Result<String> {
    let _all = Locked::new(repo)?;
    let (mut freed, mut busy) = (0, 0);
    crate::check_queue::clear_receipt(repo)?;
    for slot in all(repo)? {
        let lock = lock_of(&slot)?;
        if try_lock(&lock)? {
            let before = measure(&slot);
            clear(repo, &slot)?;
            freed += before.saturating_sub(measure(&slot));
        } else {
            busy += 1;
        }
    }
    for dir in former(repo)? {
        let size = measure(&dir);
        if remove_former(&dir)? {
            freed += size;
        } else {
            busy += 1;
        }
    }
    let (left, runs) = servers(repo)?;
    let packages = repo.views().join(".dev-deps");
    // A server may be copying from there.
    for dir in left.iter().chain((!runs).then_some(&packages)) {
        freed += measure(dir);
        remove(dir)?;
    }
    let mut text = format!("cleared {}", util::bytes(freed));
    if busy > 0 || runs {
        text.push_str("; what is in use was left alone");
    }
    Ok(text)
}

// ---- one place ----

/// Nobody else chooses or clears meanwhile.
struct Locked(#[allow(dead_code, reason = "held for its lock")] File);

impl Locked {
    fn new(repo: &Repo) -> Result<Self> {
        fs::create_dir_all(home(repo))?;
        let file = open(&home(repo).join("lock"))?;
        loop {
            match flock(&file, FlockOperation::LockExclusive) {
                Ok(()) => return Ok(Self(file)),
                Err(rustix::io::Errno::INTR) => {}
                Err(e) => return Err(e).context("waiting for the builds that are kept"),
            }
        }
    }
}

fn open(path: &Path) -> Result<File> {
    let file = File::options().read(true).write(true).create(true).truncate(false).open(path);
    file.with_context(|| path.display().to_string())
}

fn try_lock(file: &File) -> Result<bool> {
    match flock(file, FlockOperation::NonBlockingLockExclusive) {
        Ok(()) => Ok(true),
        Err(rustix::io::Errno::WOULDBLOCK | rustix::io::Errno::INTR) => Ok(false),
        Err(e) => Err(e.into()),
    }
}

fn entries(dir: &Path) -> Result<Vec<PathBuf>> {
    match fs::read_dir(dir) {
        Ok(all) => Ok(all.map(|e| e.map(|e| e.path())).collect::<std::io::Result<_>>()?),
        Err(e) if e.kind() == ErrorKind::NotFound => Ok(vec![]),
        Err(e) => Err(e).with_context(|| dir.display().to_string()),
    }
}

fn name_of(path: &Path) -> String {
    path.file_name().unwrap_or_default().to_string_lossy().into_owned()
}

/// Of the place a directory is in, such as `run-1`.
fn name(dir: &Path) -> String {
    dir.parent().map(name_of).unwrap_or_default()
}

fn beside(dir: &Path, end: &str) -> PathBuf {
    let mut path = dir.as_os_str().to_owned();
    path.push(end);
    path.into()
}

pub fn slots(repo: &Repo, purpose: &str) -> Result<Vec<PathBuf>> {
    let all = entries(&home(repo))?.into_iter();
    Ok(all.filter(|p| name_of(p).starts_with(purpose) && p.is_dir()).collect())
}

/// Also the servers that have both builds and data of their own.
fn all(repo: &Repo) -> Result<Vec<PathBuf>> {
    let mut all = slots(repo, "")?;
    let servers = entries(&repo.views().join(".dev"))?;
    all.extend(servers.into_iter().filter(|s| s.join(DATA).exists()));
    Ok(all)
}

fn lock_of(slot: &Path) -> Result<File> {
    open(&slot.join(if slot.join(DATA).exists() { "server" } else { "lock" }))
}

fn view_of(slot: &Path) -> String {
    fs::read_to_string(slot.join("view")).unwrap_or_default()
}

fn used(slot: &Path) -> SystemTime {
    let time = fs::metadata(slot.join("view")).and_then(|m| m.modified());
    time.unwrap_or(SystemTime::UNIX_EPOCH)
}

/// As it was after its last use. After a crash it is measured.
fn size(slot: &Path) -> u64 {
    let noted = fs::read_to_string(slot.join("size")).ok().and_then(|s| s.parse().ok());
    noted.unwrap_or_else(|| measure(slot))
}

/// What a directory takes on the disk. Files that a compiler has linked twice count once.
pub fn measure(dir: &Path) -> u64 {
    let mut seen = BTreeSet::new();
    let mut todo = vec![dir.to_path_buf()];
    let mut sum = 0;
    while let Some(dir) = todo.pop() {
        for entry in fs::read_dir(dir).into_iter().flatten().flatten() {
            let Ok(m) = entry.metadata() else { continue };
            if m.is_dir() {
                todo.push(entry.path());
            } else if m.nlink() < 2 || seen.insert((m.dev(), m.ino())) {
                sum += m.blocks() * 512;
            }
        }
    }
    sum
}

fn clear(repo: &Repo, slot: &Path) -> Result<()> {
    let Ok(data) = fs::read(slot.join(DATA)) else { return empty(slot) };
    crate::own::clear(repo, &slot.join("app"), &serde_json::from_slice::<Vec<String>>(&data)?)?;
    for entry in entries(slot)? {
        if !matches!(&name_of(&entry)[..], "app" | "server") {
            remove(&entry)?;
        }
    }
    Ok(())
}

/// Everything but the lock, so that it stays the same one for those who wait.
fn empty(slot: &Path) -> Result<()> {
    for entry in entries(slot)? {
        if name_of(&entry) != "lock" {
            remove(&entry)?;
        }
    }
    Ok(())
}

fn remove(path: &Path) -> Result<()> {
    let gone = match path.symlink_metadata() {
        Ok(m) if m.is_dir() => fs::remove_dir_all(path),
        Ok(_) => fs::remove_file(path),
        Err(e) => Err(e),
    };
    match gone {
        Err(e) if e.kind() != ErrorKind::NotFound => {
            Err(e).with_context(|| format!("removing {}", path.display()))
        }
        _ => Ok(()),
    }
}

fn limit(repo: &Repo) -> Result<u64> {
    if repo.text(&["config", "cfork.cache"]).is_err() {
        return Ok(LIMIT);
    }
    let said = output(repo.command().args(["config", "--type=int", "cfork.cache"]), None);
    let said = said.ok().and_then(|s| String::from_utf8_lossy(&s).trim().parse().ok());
    match said {
        Some(bytes) => Ok(bytes),
        None => bail!("git config cfork.cache has to be a size such as 20g"),
    }
}

// ---- running something in a copy ----

/// For every command that runs in a copy.
pub fn environment(command: &mut Command, dir: &Path) {
    command.env(INSIDE, dir);
    // One target directory for several copies would make Cargo take the code of one for that of
    // another: it goes by file times.
    let cargo = std::env::var_os("CARGO_HOME").map(PathBuf::from);
    let cargo = cargo.or_else(|| Some(PathBuf::from(std::env::var_os("HOME")?).join(".cargo")));
    let shared = || {
        let texts = cargo.iter().flat_map(|c| ["config.toml", "config"].map(|n| c.join(n)));
        texts.filter_map(|p| fs::read_to_string(p).ok()).any(|text| text.contains("target-dir"))
    };
    let names = ["CARGO_TARGET_DIR", "CARGO_BUILD_TARGET_DIR"];
    if names.iter().any(|n| std::env::var_os(n).is_some()) || shared() {
        command.env_remove(names[1]).env(names[0], dir.join("target"));
    }
    // The same mise.toml as in the project, at a path mise has not seen.
    let trusted = "MISE_TRUSTED_CONFIG_PATHS";
    let mut paths = OsString::from(dir);
    if let Some(more) = std::env::var_os(trusted).filter(|p| !p.is_empty()) {
        paths.push(":");
        paths.push(more);
    }
    command.env(trusted, paths);
}

// ---- what is built how ----

#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub enum Kind {
    Rust,
    Go,
    Cmake,
    Make,
    Swift,
}

impl Kind {
    const ALL: [Kind; 5] = [Kind::Rust, Kind::Go, Kind::Cmake, Kind::Make, Kind::Swift];

    fn manifest(self) -> &'static [&'static str] {
        match self {
            Kind::Rust => &["Cargo.toml"],
            Kind::Go => &["go.mod"],
            Kind::Cmake => &["CMakeLists.txt"],
            Kind::Make => &["Makefile", "makefile", "GNUmakefile"],
            Kind::Swift => &["Package.swift"],
        }
    }

    /// Whether a change of this file can break the build.
    pub fn reads(self, path: &str) -> bool {
        let name = path.rsplit('/').next().unwrap_or(path);
        let end = name.rsplit_once('.').map_or("", |n| n.1);
        let c = is_c(end);
        match self {
            Kind::Rust => {
                end == "rs"
                    || matches!(name, "Cargo.toml" | "Cargo.lock" | "rust-toolchain.toml")
                    || path.ends_with(".cargo/config.toml")
            }
            Kind::Go => matches!(end, "go" | "s") || c || matches!(name, "go.mod" | "go.sum"),
            Kind::Cmake => c || name == "CMakeLists.txt" || matches!(end, "cmake" | "in"),
            Kind::Make => c || self.manifest().contains(&name) || end == "mk",
            Kind::Swift => c || end == "swift" || name == "Package.resolved",
        }
    }
}

fn is_c(end: &str) -> bool {
    matches!(
        end,
        "c" | "cc" | "cpp" | "cxx" | "h" | "hh" | "hpp" | "hxx" | "ipp" | "m" | "mm" | "ui" | "qml"
    )
}

/// A language that is compiled, for files that nothing here checks.
pub fn compiled(path: &str) -> Option<&'static str> {
    Some(match path.rsplit('/').next()?.rsplit_once('.')?.1 {
        "c" | "h" => "C",
        "cc" | "cpp" | "cxx" | "hh" | "hpp" | "hxx" => "C++",
        "rs" => "Rust",
        "go" => "Go",
        "swift" => "Swift",
        "zig" => "Zig",
        "java" => "Java",
        "kt" => "Kotlin",
        "cs" => "C#",
        _ => return None,
    })
}

/// What is built here, and in which directory: at the root, or else one level below it, as in
/// `src-tauri/` or `server/`. What lies deeper is mostly an example or somebody else's code. A
/// makefile counts only with C beside or below it, as many projects have one for other things.
pub fn projects(files: &Files) -> Vec<(Kind, String)> {
    let mut all = vec![];
    for kind in Kind::ALL {
        let dirs: BTreeSet<&str> = files
            .keys()
            .filter_map(|p| {
                let (dir, name) = p.rsplit_once('/').unwrap_or(("", p));
                (kind.manifest().contains(&name) && !dir.contains('/')).then_some(dir)
            })
            .collect();
        for dir in dirs.iter().filter(|d| d.is_empty() || !dirs.contains("")) {
            let inside = |p: &String| within(dir, p).is_some_and(|p| is_c(end_of(p)));
            // CMake, Cargo and the others often come with a makefile that calls them.
            let other = all.iter().any(|(_, d)| d == dir);
            if kind != Kind::Make || !other && files.keys().any(inside) {
                all.push((kind, dir.to_string()));
            }
        }
    }
    all
}

fn end_of(path: &str) -> &str {
    path.rsplit('/').next().unwrap_or(path).rsplit_once('.').map_or("", |n| n.1)
}

/// A path as seen from a directory, if it is in there.
pub fn within<'a>(dir: &str, path: &'a str) -> Option<&'a str> {
    if dir.is_empty() { Some(path) } else { path.strip_prefix(dir)?.strip_prefix('/') }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn what_comes_after_a_build_is_of_a_later_second() {
        let at = |ms| SystemTime::UNIX_EPOCH + Duration::from_millis(ms);
        let wait = |built, now| until_next(at(built), at(now)).as_millis();
        assert_eq!(wait(5300, 5400), 620);
        // A file written now could still get the time 5.998.
        assert_eq!(wait(5999, 6002), 18);
        assert_eq!(wait(5300, 6020), 0);
        assert_eq!(wait(0, 6000), 0);
        assert_eq!(wait(99_000, 6000), 0);
    }
    use std::sync::Arc;

    fn built(all: &[&str]) -> Vec<(Kind, String)> {
        projects(&all.iter().map(|p| (p.to_string(), Arc::new((vec![], false)))).collect())
    }

    #[test]
    fn what_is_built_here() {
        let root = |kind| vec![(kind, String::new())];
        assert_eq!(built(&["Cargo.toml", "crates/a/Cargo.toml", "Makefile"]), root(Kind::Rust));
        assert_eq!(built(&["CMakeLists.txt", "Makefile", "src/a.cpp"]), root(Kind::Cmake));
        assert_eq!(built(&["Makefile", "src/a.c"]), root(Kind::Make));
        assert_eq!(built(&["Makefile", "app.py", "package.json"]), vec![]);
        assert_eq!(built(&["package.json", "tests/fixtures/a/Cargo.toml"]), vec![]);
        let tauri = built(&["package.json", "src-tauri/Cargo.toml", "src-tauri/src/main.rs"]);
        assert_eq!(tauri, vec![(Kind::Rust, "src-tauri".to_string())]);
        assert_eq!(within("server", "server/main.go"), Some("main.go"));
        assert_eq!(within("server", "servers/main.go"), None);
    }
}
