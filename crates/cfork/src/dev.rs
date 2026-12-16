//! Live directories. The daemon supplies immutable batches and takes notes.
//! Everything slow (installs, gates, retries and child I/O) runs in the CLI.
use crate::agents::Item;
use crate::builds::{self, Kept, Kind};
use crate::core::{Core, UNATTRIBUTED, ViewName};
use crate::health::{Health, Server, Trouble};
use crate::packages::{self, Install, manifest};
use crate::repo::Repo;
use crate::system::like_macos;
use crate::tree::State;
use crate::{client, daemon, kinds, model, own, util};
use anyhow::{Context, Result, anyhow, bail, ensure};
use cfork_core::{At, Engine, Event, Id, Status, Target};
use notify::{EventKind, RecursiveMode, Watcher};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use std::collections::{BTreeMap, BTreeSet, VecDeque};
use std::fs;
use std::io::{BufReader, BufWriter, Read, Write};
use std::net::TcpListener;
use std::os::fd::{AsFd, AsRawFd, FromRawFd, OwnedFd, RawFd};
use std::os::unix::fs::PermissionsExt;
use std::os::unix::net::UnixStream;
use std::os::unix::process::{CommandExt, ExitStatusExt};
use std::path::{Path, PathBuf};
use std::process::{Command, ExitCode, ExitStatus, Stdio};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, mpsc};
use std::time::{Duration, Instant, SystemTime};

mod native;
use native::{Native, Place};

#[derive(clap::Args)]
pub struct Args {
    /// merged, last-good, a branch, or snap-eN (merged frozen at eN)
    #[arg(required_unless_present = "list")]
    view: Option<String>,
    /// Show active servers in this project
    #[arg(long, conflicts_with_all = ["view", "command"])]
    list: bool,
    /// Shell command for last-good. Defaults to cfork.gate or a project parser
    #[arg(long)]
    gate: Option<String>,
    /// Maximum seconds per gate. Default: 5, and 600 where it compiles
    #[arg(long)]
    timeout: Option<u64>,
    /// Minimum milliseconds between publications
    #[arg(long, default_value_t = 250)]
    interval: u64,
    /// Run this before the command and again after changes, then start the command anew. Not needed
    /// for `cargo run` and the like. Default: `git config cfork.build`
    #[arg(long, value_name = "COMMAND")]
    build: Option<String>,
    /// Request a particular local port instead of allocating one
    #[arg(long)]
    port: Option<u16>,
    /// Keep this ignored file or directory, such as a database, as your own copy between runs
    #[arg(long, value_name = "PATH")]
    own: Vec<PathBuf>,
    /// Copy the --own paths from the project again
    #[arg(long, requires = "own")]
    fresh: bool,
    #[arg(last = true, required_unless_present = "list")]
    command: Vec<String>,
}

type Names = BTreeSet<String>;
pub type Files = BTreeMap<String, Arc<State>>;

#[derive(Serialize, Deserialize)]
struct Frame {
    number: u64,
    /// Positions count only within one log.
    log: i64,
    /// The view by its full name, and who asked for it.
    view: String,
    me: String,
    frozen: bool,
    at: At,
    time: i64,
    authors: Names,
    files: Vec<(String, Option<State>)>,
    // Only last-good needs the log. The first frame holds its base.
    events: Vec<Event>,
    blobs: BTreeMap<String, Vec<u8>>,
    exec: BTreeSet<u32>,
}

fn frame(core: &Core, number: u64, at: At, from: Id, by: &str, replay: bool) -> Result<Frame> {
    let model = &core.model;
    let mut f = Frame {
        number,
        log: model.store.number(),
        view: String::new(),
        me: String::new(),
        frozen: false,
        at,
        authors: Names::new(),
        time: util::now_ms(),
        files: Vec::new(),
        events: Vec::new(),
        blobs: BTreeMap::new(),
        exec: BTreeSet::new(),
    };
    if number == 0 && !replay {
        return Ok(f);
    }
    for pos in from + 1..=f.at.pos {
        let (event, meta) = model.event(pos).context("missing event")?;
        if number != 0 {
            f.time = f.time.min(meta.time);
            if let Event::Edit(e) = event {
                f.authors.insert(e.by.author.clone());
            }
        }
        if replay {
            f.events.push(event.clone());
            if let Event::Edit(e) = event {
                if model.exec(e.file) {
                    f.exec.insert(e.file.0);
                }
                for l in e.ops.iter().flat_map(|op| &op.insert) {
                    if let Some(hash) = l.strip_prefix(model::STAND_IN) {
                        let hash = std::str::from_utf8(hash)?;
                        f.blobs.insert(hash.into(), model.store.blob(hash)?);
                    }
                }
            }
        }
    }
    if !by.is_empty() {
        f.authors.insert(by.into());
    }
    Ok(f)
}

// Private subscription. Unlike "watch", this includes bytes, even when the
// next batch has already changed the file again. No socket I/O under the lock.
pub fn serve(
    shared: &Arc<Mutex<Core>>,
    args: &Value,
    env: &Value,
    stream: UnixStream,
) -> Result<()> {
    let server = args["server"].as_str().unwrap_or_default();
    let for_all = matches!(args["view"].as_str(), Some("merged" | "last-good"));
    let for_all = for_all && args["own"] != true;
    let connection = daemon::lock(shared).apps.connect(server, for_all);
    let done = stream_view(shared, args, env, stream);
    daemon::lock(shared).apps.disconnect(server, connection);
    done
}

fn stream_view(
    shared: &Arc<Mutex<Core>>,
    args: &Value,
    env: &Value,
    stream: UnixStream,
) -> Result<()> {
    let name = args["view"].as_str().context("missing view")?;
    let replay = name == "last-good";
    let start = || -> Result<_> {
        let mut core = daemon::lock(shared);
        let me = match core.caller(args, env) {
            Ok(Some(key)) => core.agents[&key].branch.clone(),
            // Who it is matters only for one's own view.
            Err(e) if matches!(name, "me" | "mine" | "") => return Err(e.into()),
            _ => core.human.clone(),
        };
        let frozen = name.strip_prefix("snap-").and_then(|n| core.model.parse_label(n));
        let view = match name {
            "merged" => ViewName::Merged,
            "last-good" => ViewName::LastGood,
            _ if frozen.is_some() => ViewName::Merged,
            // In a log that started meanwhile it may have no edits, so that it is what has landed.
            b if args["again"] == true => ViewName::Branch(b.into()),
            b => ViewName::Branch(core.branch_named(b, &me)?),
        };
        let at = frozen.map(At::merged).unwrap_or_else(|| core.at(&view));
        let mut first = frame(&core, 0, at, 0, "", replay)?;
        first.frozen = frozen.is_some();
        first.me = me;
        first.view = match &view {
            ViewName::Branch(b) => b.clone(),
            _ => name.into(),
        };
        if replay || frozen.is_some() {
            let at = if replay { &At::merged(0) } else { &first.at };
            for (p, file, bytes) in core.model.contents(&core.repo, at)? {
                first.files.push((p, Some((bytes, core.model.exec(file)))));
            }
        } else {
            first.files = core.snapshot(&view)?.into_iter().map(|f| (f.path, f.now)).collect();
        }
        Ok((first, frozen.is_none().then(|| core.subscribe(view))))
    };
    let mut writer = BufWriter::new(&stream);
    let mut send = |value: Result<Frame, String>| -> Result<()> {
        value.serialize(
            &mut rmp_serde::Serializer::new(&mut writer)
                .with_struct_map()
                .with_bytes(rmp_serde::config::BytesMode::ForceAll),
        )?;
        writer.flush()?;
        Ok(())
    };
    let (first, rx) = match start() {
        Ok(pair) => pair,
        Err(e) => return send(Err(format!("{e:#}"))),
    };
    let mut from = first.at.pos;
    send(Ok(first))?;
    let Some(rx) = rx else { return Ok(()) };
    stream.set_read_timeout(Some(Duration::from_millis(1)))?;
    loop {
        match rx.recv_timeout(Duration::from_secs(2)) {
            Ok(b) => {
                let begin = if replay { from } else { b.from };
                let mut f = frame(&daemon::lock(shared), b.number, b.at, begin, &b.by, replay)?;
                from = f.at.pos;
                f.files = b.files.into_iter().map(|f| (f.path, f.now)).collect();
                send(Ok(f))?;
            }
            Err(mpsc::RecvTimeoutError::Disconnected) => return Ok(()),
            Err(mpsc::RecvTimeoutError::Timeout) => {
                match (&stream).read(&mut [0]) {
                    Err(e)
                        if matches!(
                            e.kind(),
                            std::io::ErrorKind::WouldBlock | std::io::ErrorKind::TimedOut
                        ) => {}
                    _ => return Ok(()),
                }
                daemon::lock(shared).last_request = util::now_ms();
            }
        }
    }
}

fn receive(reader: &mut BufReader<UnixStream>) -> Result<Frame> {
    let f: Result<Frame, String> = rmp_serde::from_read(reader).context("dev stream ended")?;
    f.map_err(|e| anyhow!(e))
}

fn subscribe(repo: &Repo, args: &Value) -> Result<(Frame, BufReader<UnixStream>)> {
    client::ask(repo, "ping", json!({}))?;
    let mut stream = client::connect(repo, Instant::now() + Duration::from_secs(30))?;
    let request = daemon::Request {
        build: daemon::build(),
        name: "dev".into(),
        args: args.clone(),
        env: client::environment_of_command(),
    };
    writeln!(stream, "{}", serde_json::to_string(&request)?)?;
    let mut reader = BufReader::new(stream);
    Ok((receive(&mut reader)?, reader))
}

/// Passes batches on. When the daemon goes away, waits for the next one and starts with
/// everything there is by then.
fn follow(
    repo: &Repo,
    args: &Value,
    mut reader: BufReader<UnixStream>,
    tx: &mpsc::Sender<Message>,
) {
    loop {
        while let Ok(f) = receive(&mut reader) {
            if tx.send(Message::Batch(Box::new(f))).is_err() {
                return;
            }
        }
        let lost = Instant::now();
        let mut said = false;
        reader = loop {
            std::thread::sleep(Duration::from_millis(if said { 1000 } else { 50 }));
            if !repo.initialised() {
                let _ = tx.send(Message::End("Clusterfork was removed from this project".into()));
                return;
            }
            // Another build has to continue with another daemon; `run` sees to that. And
            // whoever stopped this one may need a moment without any.
            if daemon::replaced()
                || !client::running(repo) && lost.elapsed() < Duration::from_secs(1)
            {
                continue;
            }
            match subscribe(repo, args) {
                Ok((first, reader)) => {
                    if tx.send(Message::Batch(Box::new(first))).is_err() {
                        return;
                    }
                    break reader;
                }
                Err(e) if !said => {
                    said = true;
                    eprintln!("cfork dev: no updates until the daemon is back: {e:#}");
                }
                Err(_) => {}
            }
        };
    }
}

/// Queue what a server found. Never wake an idle T3 thread for a reload. With `raise` it is a
/// problem that stays until the same key comes with `settle`, or the server is gone.
pub fn note(core: &mut Core, args: &Value) -> Result<()> {
    if let Some(key) = args["settle"].as_str() {
        core.settle_issue(key, args["text"].as_str().context("missing note")?);
        return Ok(());
    }
    let mut authors: Names = serde_json::from_value(args["authors"].clone())?;
    if let Some(path) = args["path"].as_str() {
        let at: At = serde_json::from_value(args["at"].clone())?;
        let n = args["line"].as_u64().unwrap_or_default();
        if let Some(why) = core.model.blame(&at, path).get((n as usize).wrapping_sub(1)) {
            for id in why.also.iter().chain([&why.edit]) {
                if let Some((e, _)) = core.model.edit(*id) {
                    authors.insert(e.by.author.clone());
                }
            }
        }
    }
    let text = args["text"].as_str().context("missing note")?;
    if let Some(key) = args["raise"].as_str() {
        if authors.remove(UNATTRIBUTED) {
            // Nobody by that name can fix anything. Those whose commands it may have been can.
            let edits = (1..=core.model.pos()).filter(|e| !core.model.landed.contains(e));
            let metas = edits.filter_map(|e| core.model.edit(e));
            let metas = metas.filter(|(e, _)| e.by.author == UNATTRIBUTED);
            authors.extend(metas.flat_map(|(_, meta)| meta.may.iter().cloned()));
        }
        core.raise(key, &authors, text);
        if let Some(issue) = core.issues.get_mut(key) {
            issue.server = args["pid"].as_u64().map(|p| p as i32);
        }
        return Ok(());
    }
    if let Some(key) = args["issue"].as_str() {
        let now = util::now_ms();
        core.dev_notes.retain(|_, when| now - *when < 5000);
        authors.retain(|a| core.dev_notes.insert((a.clone(), key.into()), now).is_none());
    }
    let to: BTreeSet<String> = authors.iter().filter_map(|a| core.answers_for(a)).collect();
    for key in to {
        if let Some(agent) = core.agents.get_mut(&key) {
            agent.push(Item::Todo(text.into()));
            core.touch(&key);
        }
    }
    if authors.contains(&core.human) {
        core.model.store.note(
            core.model.pos(),
            &crate::store::Entry::Tell {
                from: "cfork dev".into(),
                to: core.human.clone(),
                text: text.into(),
            },
        )?;
    }
    Ok(())
}

// ---- directories and child lifetimes ----

pub static STOP: AtomicBool = AtomicBool::new(false);

/// A command and what it started. Known by number only, as it can come from an earlier program.
struct Group {
    pid: rustix::process::Pid,
    status: Option<ExitStatus>,
}

impl Group {
    fn start(cmd: &mut Command) -> Result<Self> {
        Ok(Self::with_output(cmd)?.0)
    }

    fn with_output(cmd: &mut Command) -> Result<(Self, [Option<OwnedFd>; 2])> {
        ensure!(!STOP.load(Ordering::Relaxed), "interrupted");
        let program = cmd.get_program().to_owned();
        let start = || format!("starting {}", program.display());
        let mut child = cmd.process_group(0).spawn().with_context(start)?;
        let output =
            [child.stdout.take().map(OwnedFd::from), child.stderr.take().map(OwnedFd::from)];
        Ok((Self::of(child.id() as i32)?, output))
    }

    fn of(pid: i32) -> Result<Self> {
        let pid = rustix::process::Pid::from_raw(pid).context("no process")?;
        Ok(Self { pid, status: None })
    }

    fn try_wait(&mut self) -> Result<Option<ExitStatus>> {
        use rustix::process::{WaitOptions, waitpid};
        if self.status.is_none()
            && let Some((_, status)) = waitpid(Some(self.pid), WaitOptions::NOHANG)?
        {
            self.status = Some(ExitStatus::from_raw(status.as_raw()));
        }
        Ok(self.status)
    }
}

impl Drop for Group {
    fn drop(&mut self) {
        use rustix::process::{Signal, WaitOptions, kill_process_group, waitpid};
        let _ = kill_process_group(self.pid, Signal::TERM);
        for _ in 0..20 {
            let _ = self.try_wait();
            if kill_process_group(self.pid, Signal::TERM).is_err() {
                break;
            }
            std::thread::sleep(Duration::from_millis(15));
        }
        let _ = kill_process_group(self.pid, Signal::KILL);
        if self.status.is_none() {
            let _ = waitpid(Some(self.pid), WaitOptions::empty());
        }
    }
}

fn check(cmd: &mut Command, limit: Duration) -> Result<()> {
    check_unless(cmd, limit, &STOP)
}

/// Ends the command early if it is not wanted any more.
pub fn check_unless(cmd: &mut Command, limit: Duration, off: &AtomicBool) -> Result<()> {
    let output = tempfile::tempfile()?;
    cmd.stdin(Stdio::null()).stdout(output.try_clone()?).stderr(output.try_clone()?);
    let mut group = Group::start(cmd)?;
    let start = Instant::now();
    loop {
        if let Some(status) = group.try_wait()? {
            if status.success() {
                return Ok(());
            }
            use std::os::unix::fs::FileExt;
            let mut buf = vec![0; 1 << 18];
            let n = output.read_at(&mut buf, 0)?;
            bail!("{status} {}", first_error(&String::from_utf8_lossy(&buf[..n])));
        }
        ensure!(start.elapsed() < limit, "timed out after {}s", limit.as_secs());
        ensure!(!STOP.load(Ordering::Relaxed) && !off.load(Ordering::Relaxed), "interrupted");
        std::thread::sleep(Duration::from_millis(10));
    }
}

/// The beginning of what a check said, or of its first error: compilers may say a lot before.
fn first_error(text: &str) -> &str {
    // A linker names what is missing before it says that this is an error.
    const SIGNS: [&str; 6] = [
        ": error",
        ": fatal error",
        "undefined reference to",
        "multiple definition of",
        "Undefined symbols",
        "duplicate symbol",
    ];
    let mut at = 0;
    let found = text.split_inclusive('\n').find_map(|line| {
        let from = at;
        at += line.len();
        (line.starts_with("error") || SIGNS.iter().any(|s| line.contains(s))).then_some(from)
    });
    let mut text = text[found.unwrap_or(0)..].trim();
    // Go names the package first.
    while let Some((_, rest)) = text.split_once('\n').filter(|_| text.starts_with("# ")) {
        text = rest.trim();
    }
    let text = text.split("\nFor more information about this error").next().unwrap_or(text).trim();
    &text[..text.floor_char_boundary(1024)]
}

pub fn changed(before: &Files, after: &Files) -> Names {
    before
        .keys()
        .chain(after.keys())
        .filter(|p| match (before.get(*p), after.get(*p)) {
            (Some(a), Some(b)) => !Arc::ptr_eq(a, b) && a != b,
            _ => true,
        })
        .cloned()
        .collect()
}

// Don't follow symlinks a build tool has left in a served directory.
pub fn destination(root: &Path, path: &str) -> Result<PathBuf> {
    ensure!(cfork_core::valid_path(path), "invalid path {path}");
    let mut dir = root.to_path_buf();
    for component in Path::new(path).parent().context("missing parent")? {
        dir.push(component);
        if let Ok(meta) = dir.symlink_metadata() {
            ensure!(meta.is_dir(), "{} is not a directory", dir.display());
        }
    }
    Ok(root.join(path))
}

struct Folder {
    root: PathBuf,
    files: Files,
    /// The dependencies its `node_modules` has, by `packages::key`.
    deps: Option<String>,
    install: Install,
    guard: Option<(notify::RecommendedWatcher, BTreeSet<PathBuf>)>,
    /// Programs are built here. Their build may copy files of the view again and again, which
    /// fails if the copies are read-only, and writes lockfiles.
    builds: bool,
    /// In a folder that is kept: which files of a view are in it, or were about to be.
    listed: Option<Names>,
    /// When something was built here last.
    built: SystemTime,
}

/// Beside a folder that is kept between runs.
const LIST: &str = "files";

impl Folder {
    fn new(repo: &Repo, root: PathBuf, own: &[String], builds: bool) -> Result<Self> {
        fs::create_dir_all(&root)?;
        let settings = own::ignored(repo, &root, own, builds)?;
        if root.ends_with("app") {
            own::settings(repo, &root, own, &settings)?;
        }
        // What an earlier run left keeps its times if it is still the same, and goes if the view
        // does not have it any more.
        let before = listed(&root).unwrap_or_default();
        Ok(Self::adopt(root, &before, None, builds))
    }

    /// One that an earlier program has filled.
    fn adopt(root: PathBuf, paths: &Names, deps: Option<String>, builds: bool) -> Self {
        let mut files = Files::new();
        for p in paths {
            let at = root.join(p);
            if let (Ok(bytes), Ok(m)) = (fs::read(&at), at.symlink_metadata()) {
                files.insert(p.clone(), Arc::new((bytes, m.permissions().mode() & 0o111 != 0)));
            }
        }
        let listed = listed(&root);
        let (install, built) = (Install::default(), SystemTime::UNIX_EPOCH);
        Self { root, files, deps, install, guard: None, builds, listed, built }
    }

    /// Before they are written, so that none is forgotten after a crash.
    fn list(&mut self, paths: &Names) -> Result<()> {
        let Some(listed) = self.listed.as_mut().filter(|l| !paths.is_subset(l)) else {
            return Ok(());
        };
        *listed = self.files.keys().chain(paths).cloned().collect();
        let beside = self.root.parent().context("missing parent")?;
        let mut new = tempfile::NamedTempFile::new_in(beside)?;
        serde_json::to_writer(&mut new, listed)?;
        new.persist(beside.join(LIST))?;
        Ok(())
    }

    /// Gives it the packages these files ask for. `false` if they are still being installed, which
    /// is said with `Message::Installed`. At the start, with nobody to wait, it takes its time.
    fn packages(&mut self, repo: &Repo, files: &Files) -> Result<bool> {
        let key = packages::key(files);
        if self.deps.as_ref() == Some(&key) {
            self.install.cancel();
            return Ok(true);
        }
        let Some(new) = self.install.get(repo, &self.root, files, &key)? else { return Ok(false) };
        let dest = self.root.join("node_modules");
        if dest.symlink_metadata().is_ok() {
            fs::rename(&dest, new.path().join("old"))?;
        }
        let modules = new.path().join("node_modules");
        if modules.is_dir() {
            fs::rename(modules, dest)?;
        }
        self.deps = Some(key);
        Ok(true)
    }

    // Read-only mode stops direct writes. Also catch generators that
    // replace a tracked file by rename, which bypasses those permissions.
    // Watch only source directories, never a build cache or node_modules.
    fn protect(&mut self, tx: mpsc::Sender<Message>) -> Result<()> {
        let w = notify::recommended_watcher(move |ev: notify::Result<notify::Event>| {
            if let Ok(ev) = ev
                && !matches!(ev.kind, EventKind::Access(_))
            {
                for p in ev.paths {
                    let _ = tx.send(Message::Touched(p));
                }
            }
        })?;
        self.guard = Some((w, BTreeSet::new()));
        self.watch(&self.files.keys().cloned().collect())
    }

    fn watch(&mut self, paths: &Names) -> Result<()> {
        let Some((w, watched)) = &mut self.guard else { return Ok(()) };
        if like_macos() {
            // As in `daemon::update_watches`.
            if watched.insert(self.root.clone()) {
                w.watch(&self.root, RecursiveMode::Recursive)?;
            }
            return Ok(());
        }
        let dirs: BTreeSet<_> =
            paths.iter().map(|p| self.root.join(p).parent().unwrap().to_owned()).collect();
        for dir in dirs {
            if !dir.is_dir() {
                watched.remove(&dir);
            } else if watched.insert(dir.clone()) {
                w.watch(&dir, RecursiveMode::NonRecursive)?;
            }
        }
        Ok(())
    }

    fn mode(&self, exec: bool) -> u32 {
        let mode = if exec { 0o555 } else { 0o444 };
        if self.builds { mode | 0o200 } else { mode }
    }

    fn verify(&mut self, path: &Path) -> Result<()> {
        // macOS names the real path, whatever link leads there.
        let real = || path.strip_prefix(self.root.canonicalize().ok()?).ok();
        let inside = path.strip_prefix(&self.root).ok().or_else(real);
        let Some(p) = inside.and_then(Path::to_str) else {
            return Ok(());
        };
        let Some(state) = self.files.get(p) else { return Ok(()) };
        if self.builds && kinds::is_lock(p) {
            return Ok(());
        }
        destination(&self.root, p)?;
        let mode = self.mode(state.1);
        if path
            .symlink_metadata()
            .is_ok_and(|m| m.is_file() && m.permissions().mode() & 0o777 == mode)
            && fs::read(path).is_ok_and(|b| b == state.0)
        {
            return Ok(());
        }
        eprintln!("cfork dev: restoring {p}. Configure the server to generate files elsewhere.");
        self.apply(&BTreeMap::from([(p.into(), state.clone())]), &Names::from([p.into()]))
    }

    fn apply(&mut self, next: &Files, paths: &Names) -> Result<()> {
        if self.builds && !paths.is_empty() {
            builds::next_second(self.built);
        }
        self.list(paths)?;
        for path in paths.iter().filter(|p| !next.contains_key(*p)) {
            let dest = destination(&self.root, path)?;
            match fs::remove_file(&dest) {
                Ok(()) => {}
                Err(e) if e.kind() == std::io::ErrorKind::NotFound => {}
                Err(e) => return Err(e.into()),
            }
            for d in dest.ancestors().skip(1) {
                if d == self.root || fs::remove_dir(d).is_err() {
                    break;
                }
            }
            self.files.remove(path);
        }
        for path in paths {
            let Some(file) = next.get(path) else { continue };
            let dest = destination(&self.root, path)?;
            fs::create_dir_all(dest.parent().unwrap())?;
            if dest.symlink_metadata().is_ok_and(|m| m.is_dir()) {
                fs::remove_dir(&dest)?;
            }
            // Stage outside the watched tree, on the same filesystem.
            let mut tmp = tempfile::NamedTempFile::new_in(self.root.parent().unwrap())?;
            tmp.write_all(&file.0)?;
            tmp.as_file().set_permissions(fs::Permissions::from_mode(self.mode(file.1)))?;
            tmp.persist(&dest).with_context(|| format!("publishing {path}"))?;
            self.files.insert(path.clone(), file.clone());
        }
        self.watch(paths)
    }
}

fn listed(root: &Path) -> Option<Names> {
    let text = fs::read(root.parent()?.join(LIST)).ok()?;
    Some(serde_json::from_slice(&text).unwrap_or_default())
}

// ---- last-good ----

const PARSE: &str = include_str!("gate.cjs");

fn javascript(p: &str) -> bool {
    matches!(
        p.rsplit('.').next(),
        Some("js" | "cjs" | "mjs" | "jsx" | "ts" | "tsx" | "mts" | "cts")
    )
}

fn js_config(p: &str) -> bool {
    matches!(p.rsplit('/').next(), Some("tsconfig.json" | "jsconfig.json"))
}

/// How long one check may take that only reads files, and one that compiles.
const READING: Duration = Duration::from_secs(5);
const COMPILING: Duration = Duration::from_secs(600);
/// The first time everything is compiled, which is nobody's fault.
const FROM_ZERO: Duration = Duration::from_secs(1800);
/// Beside its folder: what has been compiled there.
const BUILT: &str = "built";

struct Gate {
    dir: Folder,
    command: Option<String>,
    timeout: Option<Duration>,
    /// What has been compiled in this folder, so that only changes are left to do.
    built: Names,
    /// What does not compile here even without anybody's work.
    off: BTreeSet<(Kind, String)>,
    failed: Option<(Kind, String)>,
    /// Keeps the folder for the next time, where something is compiled in it.
    _kept: Option<Kept>,
}

impl Gate {
    fn new(repo: &Repo, args: &Args, beside: &Path, view: &str, files: &Files) -> Result<Self> {
        let command = args.gate.clone();
        let command = command.or_else(|| repo.text(&["config", "cfork.gate"]).ok());
        let command = command.filter(|s| !s.is_empty());
        let candidate = beside.join("candidate");
        let _ = fs::remove_dir_all(&candidate);
        let projects = builds::projects(files);
        let (root, kept) = if projects.is_empty() {
            (candidate, None)
        } else {
            let kept = Kept::take(repo, builds::GATE, view, "a server's check", false)?;
            let list = kept.path.with_file_name(LIST);
            if !list.exists() {
                fs::write(list, "[]")?;
            }
            (kept.path.clone(), Some(kept))
        };
        let built = fs::read_to_string(root.with_file_name(BUILT)).unwrap_or_default();
        if command.is_none() {
            let covered = |p: &String| {
                projects.iter().any(|(k, dir)| builds::within(dir, p).is_some_and(|p| k.reads(p)))
            };
            let missed: BTreeSet<_> =
                files.keys().filter(|p| !covered(p)).filter_map(|p| builds::compiled(p)).collect();
            if !missed.is_empty() {
                eprintln!(
                    "cfork dev: last-good has no check of its own for the {} here and lets every \
                     change of it through. Give it one: git config cfork.gate '<command>'",
                    missed.into_iter().collect::<Vec<_>>().join(", ")
                );
            }
        }
        Ok(Self {
            dir: Folder::new(repo, root, &[], kept.is_some())?,
            command,
            timeout: args.timeout.map(Duration::from_secs),
            built: built.lines().map(String::from).collect(),
            off: BTreeSet::new(),
            failed: None,
            _kept: kept,
        })
    }

    /// Whether it can test these files now. If not, it sees to that.
    fn ready(&mut self, repo: &Repo, files: &Files) -> bool {
        // What went wrong comes out in the test.
        !matches!(self.dir.packages(repo, files), Ok(false))
    }

    /// How long to look for a point in the past at which everything was fine.
    fn patience(&self) -> Duration {
        self.timeout.unwrap_or(if self._kept.is_some() { 12 * READING } else { READING })
    }

    /// Something that compiles `what`. The first time it may take as long as that takes.
    fn compile(&mut self, what: &str, run: impl Fn(Duration) -> Result<()>) -> Result<()> {
        if self.built.contains(what) {
            return run(self.timeout.unwrap_or(COMPILING));
        }
        eprintln!(
            "cfork dev: last-good runs {what} here for the first time. That can take a while; \
             what it builds is kept"
        );
        run(FROM_ZERO)?;
        self.built.insert(what.into());
        let all: Vec<_> = self.built.iter().map(String::as_str).collect();
        Ok(fs::write(self.dir.root.with_file_name(BUILT), all.join("\n"))?)
    }

    fn test(&mut self, repo: &Repo, next: &Files, paths: &Names) -> Result<()> {
        let done = self.test_all(repo, next, paths);
        self.dir.built = SystemTime::now();
        // Paths as in the project.
        let root = format!("{}/", self.dir.root.display());
        done.map_err(|e| match format!("{e:#}") {
            text if text.contains(&root) => anyhow!("{}", text.replace(&root, "")),
            _ => e,
        })
    }

    fn test_all(&mut self, repo: &Repo, next: &Files, paths: &Names) -> Result<()> {
        self.failed = None;
        ensure!(self.dir.packages(repo, next)?, "its packages are still being installed");
        // CMake looks for the files there are only when it is told to.
        let moved = paths.iter().any(|p| self.dir.files.contains_key(p) != next.contains_key(p));
        self.dir.apply(next, &changed(&self.dir.files, next))?;
        let root = self.dir.root.clone();
        let projects = builds::projects(next);
        if let Some(script) = self.command.clone() {
            let run = |limit| {
                let mut command = Command::new("sh");
                builds::environment(&mut command, &root);
                check(command.args(["-c", &script]).current_dir(&root), limit)
            };
            if projects.is_empty() {
                return run(self.timeout.unwrap_or(READING));
            }
            return self.compile(&format!("`{script}`"), run);
        }
        let limit = self.timeout.unwrap_or(READING);
        // Removing a target (including an imported asset) or changing
        // aliases can break imports in otherwise unchanged modules.
        let scan_all = paths.iter().any(|p| !next.contains_key(p) || js_config(p));
        let js: Vec<_> =
            next.keys().filter(|p| (scan_all || paths.contains(*p)) && javascript(p)).collect();
        let mut py = vec![];
        for p in paths.iter().filter(|p| next.contains_key(*p)) {
            match p.rsplit('.').next().unwrap() {
                "json" if !js_config(p) => {
                    serde_json::from_slice::<Value>(&next[p].0).with_context(|| p.clone())?;
                }
                "py" => py.push(p),
                _ => {}
            }
        }
        let start = Instant::now();
        if !js.is_empty() {
            let mut list = tempfile::NamedTempFile::new()?;
            let all: Vec<_> = next.keys().filter(|p| javascript(p)).collect();
            // With nothing to compare to, all there is counts as changed.
            let first = paths.len() == next.len();
            let known = root.with_file_name("loops");
            let args = json!({"files": js, "all": all, "first": first, "known": known});
            serde_json::to_writer(&mut list, &args)?;
            check(
                Command::new("node")
                    .args(["--no-warnings", "--experimental-vm-modules", "-e", PARSE])
                    .arg(list.path())
                    .current_dir(&root),
                limit,
            )?;
        }
        if !py.is_empty() {
            let ast = "import ast,sys; [ast.parse(open(p,'rb').read(),p) for p in sys.argv[1:]]";
            check(
                Command::new("python3").args(["-c", ast]).args(py).current_dir(&root),
                limit.saturating_sub(start.elapsed()),
            )?;
        }
        for (kind, dir) in projects {
            // A file of any kind may be compiled in, so its removal counts.
            let touched = paths.iter().filter_map(|p| Some((p, builds::within(&dir, p)?)));
            let mut touched =
                touched.filter(|(p, inside)| kind.reads(inside) || !next.contains_key(*p));
            let touched = touched.next().is_some();
            let project = (kind, dir);
            if !touched || self.off.contains(&project) {
                continue;
            }
            if let Err(e) = self.build(kind, &project.1, moved) {
                self.failed = Some(project);
                return Err(e);
            }
        }
        Ok(())
    }

    fn build(&mut self, kind: Kind, dir: &str, moved: bool) -> Result<()> {
        let at = self.dir.root.join(dir);
        let run = |program: &str, args: &[&str], more: &[(&str, &str)], limit| {
            let mut command = Command::new(program);
            builds::environment(&mut command, &at);
            check(command.args(args).envs(more.iter().copied()).current_dir(&at), limit)
        };
        // Without the network first: it may be slow, and is not needed for most changes.
        let offline = |first: Result<()>, sign: &str, again: &dyn Fn() -> Result<()>| match first {
            Err(e) if e.to_string().contains(sign) => again(),
            done => done,
        };
        let place = if dir.is_empty() { String::new() } else { format!(" in {dir}") };
        match kind {
            Kind::Rust => self.compile(&format!("`cargo check`{place}"), |limit| {
                let args = ["check", "--quiet", "--offline"];
                offline(run("cargo", &args, &[], limit), "--offline", &|| {
                    run("cargo", &args[..2], &[], limit)
                })
            }),
            Kind::Go => self.compile(&format!("`go build`{place}"), |limit| {
                let args = ["build", "-o", "/dev/null", "./..."];
                offline(run("go", &args, &[("GOPROXY", "off")], limit), "GOPROXY=off", &|| {
                    run("go", &args, &[], limit)
                })
            }),
            Kind::Cmake => {
                let name = if dir.is_empty() { "cmake".into() } else { format!("cmake-{dir}") };
                let to = self.dir.root.with_file_name(name);
                let fresh = !to.join("CMakeCache.txt").exists();
                let to = to.to_str().context("a path that is not text")?.to_string();
                self.compile(&format!("`cmake --build`{place}"), |limit| {
                    if fresh || moved {
                        run("cmake", &["-S", ".", "-B", &to], &[], limit)?;
                    }
                    run("cmake", &["--build", &to, "--parallel"], &[], limit)
                })
            }
            Kind::Make => {
                self.compile(&format!("`make`{place}"), |limit| run("make", &[], &[], limit))
            }
            Kind::Swift => self.compile(&format!("`swift build`{place}"), |limit| {
                run("swift", &["build"], &[], limit)
            }),
        }
    }

    /// Goes on without a check that fails although nobody has changed anything. It may lack a
    /// tool or an option. Rust at the root has always had to pass.
    fn give_up(&mut self, why: &str) -> bool {
        let Some(project) = self.failed.take() else { return false };
        if project == (Kind::Rust, String::new()) {
            return false;
        }
        let place = if project.1.is_empty() { String::new() } else { format!(" in {}", project.1) };
        eprintln!(
            "cfork dev: last-good goes on without compiling the {:?} project{place}, because that \
             fails even without anybody's work: {why}\nGive it a check that works: git config \
             cfork.gate '<command>'",
            project.0
        );
        self.off.insert(project)
    }
}

#[derive(Default)]
struct History {
    base: Vec<(String, Vec<u8>)>,
    edited: BTreeSet<u32>,
    log: Vec<Event>,
    exec: BTreeSet<u32>,
    blobs: BTreeMap<String, Vec<u8>>,
    held: BTreeMap<String, BTreeSet<Id>>,
}

impl History {
    fn add(&mut self, f: &mut Frame) -> Result<()> {
        if f.number == 0 {
            for (p, state) in f.files.drain(..) {
                let (bytes, exec) = state.context("missing base")?;
                if exec {
                    self.exec.insert(self.base.len() as u32);
                }
                let (encoded, hash) = model::encode(&bytes);
                if let Some(hash) = hash {
                    self.blobs.insert(hash, bytes);
                }
                self.base.push((p, encoded));
            }
        }
        for event in &f.events {
            if let Event::Edit(e) = event {
                self.edited.insert(e.file.0);
                // Each frame lists the edited files still executable.
                // A new save may have cleared an earlier executable bit.
                self.exec.remove(&e.file.0);
            }
        }
        self.exec.append(&mut f.exec);
        self.log.append(&mut f.events);
        self.blobs.append(&mut f.blobs);
        ensure!(self.log.len() as u64 == f.at.pos, "gap in dev stream");
        Ok(())
    }

    fn actor(&self, id: Id) -> (&str, &str) {
        let branch = |id: Id| match &self.log[id as usize - 1] {
            Event::Edit(e) => Some(e.by.branch.as_str()),
            _ => None,
        };
        match &self.log[id as usize - 1] {
            Event::Edit(e) => (&e.by.branch, &e.by.author),
            Event::Hide { by, target } | Event::Unhide { by, target } => {
                let b = match target {
                    Target::Branch(b) => b,
                    Target::Edit(id) => branch(*id).unwrap_or(by),
                };
                (b, by)
            }
            Event::Yield { by, loser, .. } => (branch(*loser).unwrap_or(by), by),
        }
    }

    // Preserve ids, the writer's read evidence and the engine's dependency
    // closure. Holding a control event must also hold its effect, without
    // shifting the positions used in later events.
    fn project(&self) -> Result<(Files, Engine)> {
        let mut log = self.log.clone();
        let mut hide = vec![];
        for &id in self.held.values().flatten() {
            let ev = &mut log[id as usize - 1];
            if matches!(ev, Event::Edit(_)) {
                hide.push(id);
            } else {
                *ev = Event::Unhide { by: String::new(), target: Target::Branch(String::new()) };
            }
        }
        let mut engine = Engine::replay(self.base.clone(), log)?;
        for id in hide {
            engine.hide("last-good", Target::Edit(id))?;
        }
        let at = At::merged(engine.head());
        let mut files = Files::new();
        for (p, f) in engine.files(&at) {
            // The base and the engine number files in path order. Avoid
            // resolving every clash again for every untouched file.
            let mut bytes = if self.edited.contains(&f.0) {
                engine.render(&at, &p).context("missing file in candidate")?
            } else {
                self.base.get(f.0 as usize).context("missing base file")?.1.clone()
            };
            if let Some(hash) = bytes.strip_prefix(model::STAND_IN) {
                bytes = self.blobs.get(std::str::from_utf8(hash)?).context("missing blob")?.clone();
            }
            files.insert(p, Arc::new((bytes, self.exec.contains(&f.0))));
        }
        Ok((files, engine))
    }
}

/// Work that was not let in, and who has been told.
struct Held {
    why: String,
    text: String,
    branch: String,
    /// Who wrote what is wrong, if that can be told.
    culprits: Names,
    since: i64,
    /// What is missing may be on its way: files are written one after the other.
    early: bool,
    /// Those who wrote it know, and then whoever leads them.
    told: u8,
}

/// How long something may be missing before its author hears of it, and then the main agent.
const ON_ITS_WAY: i64 = 20_000;
const STILL_MISSING: i64 = 180_000;

/// For tests, which cannot wait for minutes.
fn patience(of: i64) -> i64 {
    let factor = std::env::var("CFORK_PATIENCE").ok().and_then(|v| v.parse::<f64>().ok());
    (of as f64 * factor.unwrap_or(1.0)) as i64
}

struct LastGood {
    history: History,
    // These have not failed their gate. A held dependency made them
    // invisible, so try them separately as soon as the dependency passes.
    waiting: Names,
    /// Branches that need packages which are being installed.
    installing: Names,
    /// Branches whose agents were told that their work is held.
    told: Names,
    /// What is held and why. It is tried again with every change of others.
    said: BTreeMap<String, Held>,
    gate: Gate,
    // Used for blame when the accepted set is different from merged.
    projected: Option<Engine>,
    accepted: Files,
}

impl LastGood {
    /// Usually one test suffices. If we joined during a broken change, find a passing prefix,
    /// then try the rest per branch. Limit the time spent looking back before falling back to
    /// base. A server that runs already takes the base as it is rather than end.
    fn start(
        repo: &Repo,
        mut gate: Gate,
        first: &mut Frame,
        running: bool,
    ) -> Result<(Self, Files)> {
        let mut history = History::default();
        history.add(first)?;
        let strict = history.project()?.0;
        let mut accepted = strict.clone();
        let mut projected = None;
        let start = Instant::now();
        let mut tail = vec![];
        while let Err(e) = gate.test(repo, &accepted, &accepted.keys().cloned().collect()) {
            ensure!(!STOP.load(Ordering::Relaxed), "interrupted");
            if history.log.is_empty() {
                if gate.give_up(&format!("{e:#}")) {
                    // Perhaps that was all there was to it.
                    history.log.extend(tail.drain(..).rev());
                    (accepted, projected) = (strict.clone(), None);
                    continue;
                }
                ensure!(
                    running,
                    "base failed last-good: {e:#}\nIf that is the wrong check: --gate '<command>'"
                );
                break;
            }
            let keep = if start.elapsed() >= gate.patience() { 0 } else { history.log.len() - 1 };
            tail.extend(history.log.drain(keep..).rev());
            let (files, engine) = history.project()?;
            accepted = files;
            projected = Some(engine);
        }
        let pos = history.log.len() as Id;
        history.log.extend(tail.into_iter().rev());
        let (waiting, installing, told) = (Names::new(), Names::new(), Names::new());
        let said = BTreeMap::new();
        let mut good = Self { gate, history, accepted, projected, waiting, installing, told, said };
        good.advance(repo, &strict, pos)?;
        Ok((good, strict))
    }

    fn advance(&mut self, repo: &Repo, strict: &Files, from: Id) -> Result<Names> {
        let mut branches = VecDeque::new();
        let mut tried_all = false;
        for id in from + 1..=self.history.log.len() as Id {
            let b = self.history.actor(id).0.to_owned();
            if !branches.contains(&b) {
                branches.push_back(b.clone());
            }
            self.history.held.entry(b).or_default().insert(id);
        }
        if !self.gate.dir.install.running() {
            let done = std::mem::take(&mut self.installing);
            branches.extend(done.into_iter().filter(|b| !branches.contains(b)).collect::<Vec<_>>());
        }
        let mut passed = Names::new();
        while let Some(b) = branches.pop_front() {
            self.waiting.remove(&b);
            self.installing.remove(&b);
            let history = &mut self.history;
            let Some(edits) = history.held.remove(&b) else { continue };
            let mut authors: Names =
                edits.iter().map(|&id| history.actor(id).1.to_owned()).collect();
            let (candidate, engine) = if history.held.is_empty() {
                (strict.clone(), None)
            } else {
                let (files, engine) = history.project()?;
                (files, Some(engine))
            };
            let paths = changed(&self.accepted, &candidate);
            // Others go on meanwhile. One install at a time, or two branches with new packages
            // would keep calling off each other's.
            let has = self.gate.dir.deps.as_ref() == Some(&packages::key(&candidate));
            if !paths.is_empty()
                && !has
                && (!self.installing.is_empty() || !self.gate.ready(repo, &candidate))
            {
                self.history.held.insert(b.clone(), edits);
                self.installing.insert(b);
                continue;
            }
            if !paths.is_empty()
                && let Err(e) = self.gate.test(repo, &candidate, &paths)
            {
                ensure!(!STOP.load(Ordering::Relaxed), "interrupted");
                if !self.installing.is_empty() {
                    // It may lack just what is being installed. Nobody can tell before that is in.
                    self.history.held.insert(b.clone(), edits);
                    self.installing.insert(b);
                    continue;
                }
                let alone = history.held.is_empty();
                // What it lacks may be in somebody else's held work. Then its author has nothing
                // to fix. A command says only that something is wrong, not whose it is.
                let fine = !alone
                    && self.gate.command.is_none()
                    && self.gate.test(repo, strict, &paths).is_ok();
                let others: Vec<&str> = history.held.keys().map(String::as_str).collect();
                let others = others.join(", ");
                let why = e.to_string();
                let why = why.strip_prefix("exit status: ").map_or(&why[..], |w| {
                    w.trim_start_matches(|c: char| c.is_ascii_digit()).trim()
                });
                let why = if why.is_empty() { "the check fails" } else { why };
                let known = self.said.get(&b).filter(|h| h.why == why);
                if known.is_none() {
                    eprintln!("cfork dev: last-good held {b}: {why}");
                }
                if fine {
                    self.withdraw(repo, &b, &format!("last-good holds {b} only for {others} now"));
                    let held = Held {
                        why: why.into(),
                        text: String::new(),
                        branch: b.clone(),
                        culprits: Names::new(),
                        since: util::now_ms(),
                        early: false,
                        told: 2,
                    };
                    self.said.insert(b.clone(), held);
                } else {
                    let also = if alone {
                        String::new()
                    } else {
                        format!(" (without the work of {others}, which is held too)")
                    };
                    let early = why.contains(MISSING);
                    let then = if early {
                        "Once that is there, the work goes in by itself."
                    } else {
                        "Fix it and your work goes in by itself."
                    };
                    let engine = match engine {
                        Some(e) => e,
                        None => history.project()?.1,
                    };
                    let mut culprits = culprits(&engine, &candidate, &edits, why);
                    if culprits.is_empty() {
                        culprits = std::mem::take(&mut authors);
                        culprits.insert(b.clone());
                    }
                    let held = Held {
                        why: why.into(),
                        text: format!("last-good held {b}: {why}{also}. {then}"),
                        branch: b.clone(),
                        since: known.map_or_else(util::now_ms, |h| h.since),
                        // What others change may make it somebody else's, or nobody's alone.
                        told: known.filter(|h| h.culprits == culprits).map_or(0, |h| h.told),
                        early,
                        culprits,
                    };
                    self.said.insert(b.clone(), held);
                    self.remind(repo);
                }
                tried_all |= alone;
                self.history.held.insert(b, edits);
                continue;
            }
            // The engine omits work built on hidden edits. Letting it
            // reappear automatically would charge its errors to the branch
            // that just fixed its own problem. Only a genuine hold blocks
            // a chain, so a repair can itself build on a waiting edit.
            let mut delayed = BTreeSet::new();
            if let Some(e) = &engine {
                let at = At::merged(e.head());
                for &id in &edits {
                    if e.edit(id).is_some()
                        && e.status(&at, id)?.iter().all(|s| *s == Status::Absent)
                        && e.dependencies(id)?.iter().any(|dep| {
                            let owner = history.actor(*dep).0;
                            !self.waiting.contains(owner)
                                && history.held.get(owner).is_some_and(|ids| ids.contains(dep))
                        })
                    {
                        delayed.insert(id);
                    }
                }
            }
            if delayed.len() < edits.len() {
                // What passed may be what others were held for. A command can take long, so there
                // the check of everything at the end has to do.
                let retry = self.gate.command.is_none();
                let held = history.held.keys().filter(|_| retry);
                for branch in self.waiting.iter().chain(held) {
                    if !branches.contains(branch) {
                        branches.push_back(branch.clone());
                    }
                }
            }
            if !delayed.is_empty() {
                self.waiting.insert(b.clone());
                history.held.insert(b.clone(), delayed);
            }
            self.said.remove(&b);
            self.withdraw(repo, &b, "last-good has your work again");
            if !paths.is_empty() {
                passed.extend(authors);
            }
            self.accepted = candidate;
            self.projected = engine;
        }
        // Branches that fail one by one can be fine together.
        if !self.history.held.is_empty()
            && !tried_all
            && self.installing.is_empty()
            && self.gate.ready(repo, strict)
        {
            let paths = changed(&self.accepted, strict);
            if self.gate.test(repo, strict, &paths).is_ok() {
                for (b, edits) in std::mem::take(&mut self.history.held) {
                    passed.extend(edits.iter().map(|&id| self.history.actor(id).1.to_owned()));
                    self.withdraw(repo, &b, "last-good has your work again");
                }
                self.waiting.clear();
                self.said.clear();
                self.accepted = strict.clone();
                self.projected = None;
            }
            ensure!(!STOP.load(Ordering::Relaxed), "interrupted");
        }
        Ok(passed)
    }

    /// Tells those whose turn it is to hear of what is held.
    fn remind(&mut self, repo: &Repo) {
        let now = util::now_ms();
        for (b, held) in &mut self.said {
            let for_long = now - held.since >= patience(STILL_MISSING);
            let mut to = held.culprits.clone();
            match held.told {
                0 if !held.early || now - held.since >= patience(ON_ITS_WAY) => held.told = 1,
                1 if for_long => {
                    held.told = 2;
                    to.insert(held.branch.clone());
                    to.insert(crate::model::lead_of(&held.branch).into());
                }
                _ => continue,
            }
            self.told.insert(b.clone());
            let (key, pid) = (format!("last-good {b}"), std::process::id());
            report(repo, json!({"raise": key, "authors": to, "text": held.text, "pid": pid}));
        }
    }

    fn withdraw(&mut self, repo: &Repo, branch: &str, why: &str) {
        if self.told.remove(branch) {
            report(repo, json!({"settle": format!("last-good {branch}"), "text": why}));
        }
    }
}

const MISSING: &str = ": missing import ";

/// Who wrote what a check complains of: the line it names, or the last change of that file. Only
/// the authors of these edits count. Nobody if it names no file.
fn culprits(engine: &Engine, files: &Files, edits: &BTreeSet<Id>, why: &str) -> Names {
    let first = why.lines().next().unwrap_or_default();
    let has = |p: &str| files.contains_key(p);
    let (path, line) = if let Some((path, what)) = first.split_once(MISSING) {
        let what = what.split_whitespace().next().unwrap_or_default();
        let text = files.get(path).map(|f| String::from_utf8_lossy(&f.0).into_owned());
        let line = text.and_then(|t| t.lines().position(|l| l.contains(what)));
        (path, line.map(|l| l + 1))
    } else if let Some((path, line)) = why.lines().find_map(|l| crate::health::location(l, &has)) {
        (path, Some(line))
    } else {
        (first.split(": ").next().unwrap_or_default(), None)
    };
    let at = At::merged(engine.head());
    let by = |id: &Id| Some(engine.edit(*id)?.by.author.clone());
    let blame = engine.blame(&at, path).unwrap_or_default();
    let why = line.and_then(|l| blame.get(l.checked_sub(1)?));
    let wrote = why.into_iter().flat_map(|w| w.also.iter().chain([&w.edit]));
    let found: Names = wrote.filter(|id| edits.contains(id)).filter_map(by).collect();
    if !found.is_empty() {
        return found;
    }
    let file = engine.files(&at).get(path).copied();
    let here = |id: &&Id| file.is_some() && engine.edit(**id).map(|e| e.file) == file;
    edits.iter().rev().find(here).and_then(by).into_iter().collect()
}

// ---- dev server output ----

fn report(repo: &Repo, args: Value) {
    if let Err(e) = client::ask(repo, "dev-note", args) {
        eprintln!("cfork dev: could not queue note: {e}");
    }
}

/// A line of output without colours.
pub fn clean(line: &[u8]) -> String {
    let line = String::from_utf8_lossy(line);
    let mut chars = line.chars();
    let mut s = String::new();
    while let Some(c) = chars.next() {
        if c == '\x1b' {
            match chars.next() {
                Some('[') => while chars.next().is_some_and(|c| !('@'..='~').contains(&c)) {},
                // Links, titles and progress, up to a bell or `ESC \`.
                Some(']' | 'P' | 'X' | '^' | '_') => {
                    while let Some(c) = chars.next().filter(|&c| c != '\x07') {
                        if c == '\x1b' {
                            chars.next();
                            break;
                        }
                    }
                }
                // `ESC ( B` of `tput sgr0`.
                Some(' '..='/') => while chars.next().is_some_and(|c| c < '0') {},
                _ => {}
            }
        } else if !c.is_control() {
            s.push(c);
        }
    }
    s
}

/// Rebuild times, from what the server prints.
#[derive(Default)]
struct Rebuilds(Vec<(u64, i64, i64)>);

impl Rebuilds {
    fn line(&mut self, line: &str, time: i64) {
        let lower = line.to_lowercase();
        let rebuilt =
            ["compiled", "rebuilt", "hmr update", "page reload", "build complete", "hot updated"]
                .iter()
                .any(|marker| lower.contains(marker));
        if rebuilt && !lower.contains("error") {
            self.0.retain(|&(n, start, publishing)| {
                if time < publishing {
                    return true;
                }
                let reported: String = line.chars().take(180).collect();
                metric(json!({"batch":n,"rebuild_ms":time-start,"reported":reported}));
                false
            });
        }
    }
}

fn metric(value: Value) {
    let _ = writeln!(std::io::stderr(), "cfork dev {value}");
}

enum Message {
    Batch(Box<Frame>),
    Touched(PathBuf),
    /// A line, when it came, and whether it is from stderr.
    Output(String, i64, bool),
    /// The answer to a request of our own: page and status.
    Answer(String, Option<u16>),
    /// Packages for a directory are there, or there is a reason why not.
    Installed(PathBuf),
    End(String),
}

fn forward_all(
    out: &OwnedFd,
    err: &OwnedFd,
    tx: &mpsc::Sender<Message>,
) -> Result<Vec<std::thread::JoinHandle<()>>> {
    let pipe = |fd: &OwnedFd| fd.try_clone().map(fs::File::from);
    Ok(vec![
        forward(pipe(out)?, std::io::stdout(), tx.clone(), false),
        forward(pipe(err)?, std::io::stderr(), tx.clone(), true),
    ])
}

fn forward(
    mut r: impl Read + Send + 'static,
    mut w: impl Write + Send + 'static,
    tx: mpsc::Sender<Message>,
    err: bool,
) -> std::thread::JoinHandle<()> {
    std::thread::spawn(move || {
        let mut pending = Vec::new();
        let mut buf = [0; 8192];
        while let Ok(n) = r.read(&mut buf) {
            if n == 0 {
                break;
            }
            let _ = w.write_all(&buf[..n]).and_then(|_| w.flush());
            for (i, &b) in buf[..n].iter().enumerate() {
                if b == b'\n' || b == b'\r' {
                    // Turbopack prints the location before its diagnostic.
                    if b == b'\n'
                        && i + 1 < n
                        && pending.starts_with(b"[browser] ./")
                        && pending.contains(&b':')
                        && !pending.contains(&b'\n')
                    {
                        pending.extend_from_slice(b"\n ");
                        continue;
                    }
                    if !pending.is_empty() {
                        let _ = tx.send(Message::Output(clean(&pending), util::now_ms(), err));
                        pending.clear();
                    }
                } else if pending.len() < 8192 {
                    pending.push(b);
                }
            }
        }
        if !pending.is_empty() {
            let _ = tx.send(Message::Output(clean(&pending), util::now_ms(), err));
        }
    })
}

/// Something to run in the served directory, with the data that belongs to it.
fn command(
    repo: &Repo,
    args: &[String],
    root: &Path,
    own: &[String],
    port: u16,
) -> Result<Command> {
    let args: Vec<String> = args
        .iter()
        .map(|a| own::redirect(repo, root, own, a).unwrap_or_else(|| a.clone()))
        .collect();
    let (program, argv) = args.split_first().context("missing command after --")?;
    let mut cmd = Command::new(program);
    for (name, value) in std::env::vars_os() {
        if let Some(new) = value.to_str().and_then(|v| own::redirect(repo, root, own, v)) {
            cmd.env(name, new);
        }
    }
    cmd.args(argv)
        .env_remove(RESUME)
        .current_dir(root)
        .env("PORT", port.to_string())
        .env("PWD", root)
        .env(
            "PATH",
            std::env::join_paths(
                std::iter::once(root.join("node_modules/.bin"))
                    .chain(std::env::split_paths(&std::env::var_os("PATH").unwrap_or_default())),
            )?,
        )
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());
    Ok(cmd)
}

fn server(
    repo: &Repo,
    args: &[String],
    root: &Path,
    own: &[String],
    port: u16,
) -> Result<(Group, [Option<OwnedFd>; 2])> {
    let mut cmd = command(repo, args, root, own, port)?;
    let (program, argv) = args.split_first().context("missing command after --")?;
    // Vite ignores PORT. Pass it through the common package script forms.
    let tool = |s: &str| s.rsplit('/').next() == Some("vite");
    let script = argv.iter().find(|s| *s != "run" && *s != "run-script");
    let package = fs::read(root.join("package.json"))
        .ok()
        .and_then(|s| serde_json::from_slice::<Value>(&s).ok());
    let vite = matches!(program.as_str(), "npm" | "pnpm" | "yarn" | "bun")
        && script
            .and_then(|s| package.as_ref()?["scripts"][s].as_str())
            .is_some_and(|s| s.split_whitespace().next().is_some_and(tool));
    if (vite || tool(program) || program == "npx" && argv.first().is_some_and(|s| tool(s)))
        && !argv.iter().any(|s| s.starts_with("--port"))
    {
        if program == "npm" && !argv.iter().any(|s| s == "--") {
            cmd.arg("--");
        }
        cmd.args(["--port", &port.to_string(), "--strictPort"]);
    }
    Group::with_output(&mut cmd)
}

fn list(repo: &Repo) -> Result<()> {
    use rustix::fs::{FlockOperation, flock};
    let mut all: Vec<_> =
        builds::slots(repo, builds::DEV)?.iter().map(|s| s.join("lock")).collect();
    if let Ok(dir) = fs::read_dir(repo.views().join(".dev")) {
        all.extend(dir.flatten().map(|e| e.path().join("server")));
    }
    for entry in all {
        let Ok(mut f) = fs::File::open(entry) else { continue };
        if flock(&f, FlockOperation::NonBlockingLockShared).is_ok() {
            continue;
        }
        let mut name = String::new();
        f.read_to_string(&mut name)?;
        println!("{}", name.trim_end());
    }
    Ok(())
}

/// What is not shown yet because it needs packages that are being installed.
struct Late {
    authors: Names,
    /// The last position at which everything was shown.
    since: Id,
    start: i64,
}

struct Live {
    folder: Folder,
    strict: Files,
    good: Option<LastGood>,
    rebuilds: Rebuilds,
    health: Option<Health>,
    log: i64,
    at: At,
    /// Where the view is, also if not all of it is shown.
    newest: At,
    late: Option<Late>,
    view: String,
    /// How often files were put in place. The program, if it is one, is behind by that.
    shown: u64,
    /// A program is built here and started again, so there is nobody to tell about single files.
    native: bool,
}

fn update(files: &mut Files, changes: Vec<(String, Option<State>)>) {
    for (path, change) in changes {
        if let Some(state) = change {
            files.insert(path, Arc::new(state));
        } else {
            files.remove(&path);
        }
    }
}

impl Live {
    fn start(
        repo: &Repo,
        root: &Root,
        args: &Args,
        mut first: Frame,
        before: Option<&Handover>,
        native: bool,
    ) -> Result<Self> {
        let app = root.path.join("app");
        let mut folder = match before {
            Some(h) => {
                let mut folder = Folder::adopt(app, &h.paths, h.deps.clone(), native);
                if h.keys != packages::KEYS && h.deps.is_some() {
                    // The same packages by another name. No reason to install them again.
                    folder.deps = Some(packages::key(&folder.files));
                }
                folder
            }
            None => {
                let folder = Folder::new(repo, app, &root.own, native)?;
                own::give(repo, &folder.root, &root.own, args.fresh)?;
                folder
            }
        };
        let mut strict = Files::new();
        let mut good = None;
        if first.view == "last-good" {
            let mut files = Files::new();
            update(&mut files, first.files.clone());
            let gate = Gate::new(repo, args, &root.path, &first.view, &files)?;
            let (mut last, files) = LastGood::start(repo, gate, &mut first, before.is_some())?;
            last.told.extend(before.iter().flat_map(|h| h.told.iter().cloned()));
            (good, strict) = (Some(last), files);
        } else {
            update(&mut strict, first.files);
        }
        let files = good.as_ref().map_or(&strict, |g| &g.accepted);
        if let Err(e) = folder.packages(repo, files) {
            ensure!(before.is_some(), e);
            eprintln!("cfork dev: {e:#}");
        }
        let paths = changed(&folder.files, files);
        let shown = u64::from(!paths.is_empty());
        folder.apply(files, &paths)?;
        let rebuilds = Rebuilds::default();
        let (log, at, view) = (first.log, first.at, first.view);
        let newest = at.clone();
        let (health, late) = (None, None);
        Ok(Self {
            folder,
            strict,
            good,
            rebuilds,
            health,
            log,
            at,
            newest,
            late,
            view,
            shown,
            native,
        })
    }

    /// For people, that is too much beside what a compiler prints.
    fn metric(&self, value: Value) {
        use std::io::IsTerminal;
        if !self.native || !std::io::stderr().is_terminal() {
            metric(value);
        }
    }

    /// From here on installs run beside everything else.
    fn install_aside(&mut self, tx: &mpsc::Sender<Message>) {
        let gate = self.good.as_mut().map(|g| &mut g.gate.dir);
        for dir in std::iter::once(&mut self.folder).chain(gate) {
            let (tx, root) = (tx.clone(), dir.root.clone());
            dir.install.aside(move || {
                let _ = tx.send(Message::Installed(root.clone()));
            });
        }
    }

    fn installing(&self) -> bool {
        let gate = self.good.as_ref().is_some_and(|g| g.gate.dir.install.running());
        gate || self.folder.install.running()
    }

    /// Shows what waited for packages.
    fn installed(&mut self, repo: &Repo, root: &Path) -> Result<()> {
        let mut authors = Names::new();
        if let Some(g) = self.good.as_mut().filter(|g| g.gate.dir.root == root) {
            g.gate.dir.install.finished();
            authors = g.advance(repo, &self.strict, g.history.log.len() as Id)?;
        } else {
            self.folder.install.finished();
        }
        self.show(repo, authors, self.newest.clone(), 0, 0, util::now_ms()).map(|_| ())
    }

    fn publish(&mut self, repo: &Repo, mut frames: Vec<Frame>) -> Result<bool> {
        let from = self.good.as_ref().map_or(0, |g| g.history.log.len() as Id);
        let mut authors = Names::new();
        let start = frames.iter().map(|f| f.time).min().unwrap();
        let last = frames.last().unwrap();
        let number = last.number;
        let at = last.at.clone();
        let count = frames.len();
        for f in &mut frames {
            if let Some(g) = &mut self.good {
                g.history.add(f)?;
            }
            authors.append(&mut f.authors);
            update(&mut self.strict, std::mem::take(&mut f.files));
        }
        if let Some(g) = &mut self.good {
            authors = g.advance(repo, &self.strict, from)?;
        }
        self.show(repo, authors, at, number, count, start)
    }

    /// After a time without a daemon: everything there is now, in the same log or a new one.
    fn catch_up(&mut self, repo: &Repo, mut f: Frame) -> Result<bool> {
        let same = f.log == self.log;
        self.log = f.log;
        if let Some(h) = &mut self.health {
            h.report_again();
            if !same {
                h.new_log();
            }
        }
        let mut authors = Names::new();
        if let Some(g) = &mut self.good {
            let from = g.history.log.len();
            if same && f.events.len() >= from {
                f.events.drain(..from);
                f.files.clear();
                g.history.add(&mut f)?;
                let held = std::mem::take(&mut g.history.held);
                self.strict = g.history.project()?.0;
                g.history.held = held;
                authors = g.advance(repo, &self.strict, from as Id)?;
            } else {
                let mut old = self.good.take().context("no last-good")?;
                let told = std::mem::take(&mut old.told);
                let (mut new, strict) = LastGood::start(repo, old.gate, &mut f, true)?;
                // Held for something that is not in this log.
                for branch in told {
                    new.told.insert(branch.clone());
                    if !new.history.held.contains_key(&branch) {
                        new.withdraw(repo, &branch, "last-good has caught up; nothing is held.");
                    }
                }
                (self.good, self.strict) = (Some(new), strict);
            }
        } else {
            self.strict.clear();
            update(&mut self.strict, std::mem::take(&mut f.files));
        }
        eprintln!("cfork dev: the daemon is back");
        self.show(repo, authors, f.at, 0, 1, f.time)
    }

    /// Puts what is accepted now into the served directory.
    fn show(
        &mut self,
        repo: &Repo,
        mut authors: Names,
        at: At,
        number: u64,
        count: usize,
        mut start: i64,
    ) -> Result<bool> {
        let next = self.good.as_ref().map_or(&self.strict, |g| &g.accepted);
        self.newest = at.clone();
        let mut paths = changed(&self.folder.files, next);
        let mut failed = None;
        if paths.iter().any(|p| manifest(p)) {
            match self.folder.packages(repo, next) {
                Ok(true) => {}
                Ok(false) => {
                    let late = packages::needing(&self.folder.files, next, &paths);
                    paths.retain(|p| !late.contains(p));
                    let since = self.at.pos;
                    let new = || Late { authors: Names::new(), since, start };
                    self.late.get_or_insert_with(new).authors.extend(authors.iter().cloned());
                }
                Err(e) => failed = Some(e),
            }
        } else {
            // Taken back before it was in.
            self.folder.install.cancel();
        }
        if !self.folder.install.running()
            && let Some(late) = self.late.take()
        {
            authors.extend(late.authors);
            start = start.min(late.start);
            if let Some(h) = &mut self.health {
                h.unsure_since(late.since);
            }
        }
        if paths.is_empty() {
            let held: Vec<_> = self.good.iter().flat_map(|g| g.history.held.keys()).collect();
            if held.is_empty() {
                self.at = at;
            }
            self.metric(json!({"view":self.view,"batch":number,"combined":count,"files":0,
                "written_ms":null,"edit_time_ms":start,"held":held}));
            return Ok(false);
        }
        self.at = at;
        let same = |p: &str| packages::only_scripts(self.folder.files.get(p), next.get(p));
        let restart = paths.iter().find(|p| {
            manifest(p) && !same(p)
                || kinds::is_lock(p)
                || p.contains(".config.")
                || p.ends_with("tsconfig.json")
        });
        if let Some(p) = restart.filter(|_| !self.native) {
            let text =
                format!("{} changed in {}. The dev server may need a restart.", p, self.view);
            eprintln!("cfork dev: {text}");
            report(repo, json!({"authors":authors,"text":text}));
        }
        if let Some(e) = failed {
            // A manifest and its lockfile often arrive in separate writes.
            // Keep serving strict bytes, and never pass stale modules off as
            // belonging to the new lock. Retry on the next manifest change.
            self.folder.deps = None;
            let modules = self.folder.root.join("node_modules");
            if modules.symlink_metadata().is_ok() {
                fs::remove_dir_all(modules)?;
            }
            let text =
                format!("{} has no node_modules until dependencies install: {e:#}", self.view);
            eprintln!("cfork dev: {text}");
            report(repo, json!({"authors":authors,"text":text}));
        }
        // A watcher can report the first rename before we finish the
        // batch (or even before this thread runs again on a busy CPU).
        let publishing = util::now_ms();
        self.folder.apply(next, &paths)?;
        let time = util::now_ms();
        self.shown += 1;
        self.metric(json!({"view":self.view,"batch":number,"combined":count,"files":paths.len(),
            "written_ms":time-start,"edit_time_ms":start,"authors":authors}));
        if let Some(h) = self.health.as_mut().filter(|_| !self.native) {
            h.published(&paths, self.at.clone(), authors);
        }
        // Keep a bounded window even for commands that never report rebuilds.
        if self.rebuilds.0.len() == 128 {
            self.rebuilds.0.remove(0);
        }
        self.rebuilds.0.push((number, start, publishing));
        Ok(true)
    }

    fn line(&mut self, text: &str, time: i64) {
        self.rebuilds.line(text, time);
        let Some(health) = &mut self.health else { return };
        let engine = self.good.as_ref().and_then(|g| g.projected.as_ref());
        let line = text.replace(&format!("{}/", self.folder.root.display()), "");
        health.line(&line, time, &|p| self.folder.files.contains_key(p), engine);
    }

    fn tell(&mut self, repo: &Repo, news: Option<Value>) {
        if let Some(news) = news
            && let Err(e) = client::ask(repo, "app-health", news)
        {
            eprintln!("cfork dev: could not report on the app: {e:#}");
        }
    }
}

// ---- the process ----

/// The server's directory: temporary, or kept for the data of its own in it or for what is built
/// there.
struct Root {
    repo: Repo,
    path: PathBuf,
    own: Vec<String>,
}

impl Root {
    /// With `builds` what is built in there is kept for the next run.
    fn new(
        repo: &Repo,
        home: &Path,
        name: &str,
        own: Vec<String>,
        builds: bool,
    ) -> Result<(Self, fs::File)> {
        use rustix::fs::{FlockOperation, flock};
        if builds && own.is_empty() {
            let mut kept = Kept::take(repo, builds::DEV, name, "", false)?;
            let path = kept.path.parent().context("no parent")?.to_path_buf();
            let root = Self { repo: repo.clone(), path, own };
            root.keep()?;
            return Ok((root, kept.lock.take().context("a server inside a server")?));
        }
        let path = if own.is_empty() {
            tempfile::tempdir_in(home)?.keep()
        } else {
            let plain = |c: char| if c.is_alphanumeric() || "-_.".contains(c) { c } else { '-' };
            let path = home.join(name.chars().map(plain).collect::<String>());
            fs::create_dir_all(path.join("app"))?;
            path
        };
        fs::set_permissions(&path, fs::Permissions::from_mode(0o700))?;
        let mut entry = fs::File::options()
            .read(true)
            .write(true)
            .create(true)
            .truncate(false)
            .open(path.join("server"))?;
        // `--list` holds it for a moment, too.
        let until = Instant::now() + Duration::from_secs(1);
        while flock(&entry, FlockOperation::NonBlockingLockExclusive).is_err() {
            if Instant::now() > until {
                let mut line = String::new();
                entry.read_to_string(&mut line)?;
                bail!(
                    "you already have a server with this data; use that one or stop it:\n{}",
                    line.trim_end()
                );
            }
            std::thread::sleep(Duration::from_millis(20));
        }
        entry.set_len(0)?;
        let root = Self { repo: repo.clone(), path, own };
        if !builds || !root.keeps() {
            root.clear()?;
        }
        if builds {
            fs::write(root.path.join(builds::DATA), serde_json::to_vec(&root.own)?)?;
            root.keep()?;
        }
        Ok((root, entry))
    }

    fn keeps(&self) -> bool {
        self.path.join(LIST).exists()
    }

    fn keep(&self) -> Result<()> {
        if !self.keeps() {
            fs::write(self.path.join(LIST), "[]")?;
        }
        Ok(())
    }

    /// Takes away everything but the data. Also what was left after a crash.
    fn clear(&self) -> Result<()> {
        if self.own.is_empty() {
            return Ok(());
        }
        own::clear(&self.repo, &self.path.join("app"), &self.own)?;
        for entry in fs::read_dir(&self.path)? {
            let entry = entry?;
            if entry.file_type()?.is_dir() {
                if entry.file_name() != "app" {
                    fs::remove_dir_all(entry.path())?;
                }
            } else if entry.file_name() != "server" {
                fs::remove_file(entry.path())?;
            }
        }
        Ok(())
    }
}

impl Drop for Root {
    fn drop(&mut self) {
        if self.keeps() {
            let _ = fs::remove_dir_all(self.path.join("candidate"));
            return builds::done(&self.repo, &self.path.join("app"));
        }
        let done = if self.own.is_empty() {
            fs::remove_dir_all(&self.path).map_err(Into::into)
        } else {
            self.clear()
        };
        if let Err(e) = done {
            eprintln!("cfork dev: cleaning up {}: {e:#}", self.path.display());
        }
    }
}

/// Where a new program finds what the one before it was running.
const RESUME: &str = "CFORK_DEV_RESUME";

/// What a `cfork dev` leaves to the new program that takes its place. The process stays the same,
/// so the server goes on as its child.
#[derive(Serialize, Deserialize)]
struct Handover {
    pid: i32,
    port: u16,
    /// Open files: the server's output and the lock.
    out: RawFd,
    err: RawFd,
    lock: RawFd,
    own: Vec<String>,
    paths: Names,
    deps: Option<String>,
    /// The version of `packages::key` this is from.
    #[serde(default)]
    keys: u32,
    told: Names,
    troubles: Value,
    /// A program to build and start again. Without a process it has ended.
    #[serde(default)]
    native: Option<native::State>,
}

impl Handover {
    fn take() -> Result<Option<(PathBuf, Self)>> {
        let Some(path) = std::env::var_os(RESUME).map(PathBuf::from) else { return Ok(None) };
        let file = path.join("handover");
        // Only once. A server's own commands may have the variable, too.
        let Ok(text) = fs::read(&file) else { return Ok(None) };
        fs::remove_file(file)?;
        Ok(Some((path, serde_json::from_slice(&text)?)))
    }
}

struct Running {
    /// `None` if a program has not been built yet, or has ended.
    child: Option<Group>,
    port: u16,
    out: Option<OwnedFd>,
    err: Option<OwnedFd>,
    lock: fs::File,
    /// Whose it is, for `--list`.
    name: String,
}

impl Running {
    /// Goes on as the new program. Returns only if that fails.
    fn hand_over(&self, live: &Live, root: &Root, native: Option<&Native>) -> Result<()> {
        use rustix::io::{FdFlags, fcntl_setfd};
        let troubles = live.health.as_ref().map(|h| &h.troubles);
        let state = Handover {
            pid: self.child.as_ref().map_or(0, |c| c.pid.as_raw_nonzero().get()),
            port: self.port,
            out: self.out.as_ref().map_or(-1, AsRawFd::as_raw_fd),
            err: self.err.as_ref().map_or(-1, AsRawFd::as_raw_fd),
            lock: self.lock.as_raw_fd(),
            own: root.own.clone(),
            paths: live.folder.files.keys().cloned().collect(),
            deps: live.folder.deps.clone(),
            keys: packages::KEYS,
            told: live.good.iter().flat_map(|g| g.told.iter().cloned()).collect(),
            troubles: serde_json::to_value(troubles)?,
            native: native.map(Native::state),
        };
        let file = root.path.join("handover");
        fs::write(&file, serde_json::to_vec(&state)?)?;
        let keep = |flags| {
            let output = [&self.out, &self.err].into_iter().flatten().map(|fd| fd.as_fd());
            for fd in output.chain([self.lock.as_fd()]) {
                fcntl_setfd(fd, flags)?;
            }
            Ok::<_, anyhow::Error>(())
        };
        keep(FdFlags::empty())?;
        let error = Command::new(&daemon::program().0)
            .args(std::env::args_os().skip(1))
            .env(RESUME, &root.path)
            .exec();
        keep(FdFlags::CLOEXEC)?;
        let _ = fs::remove_file(file);
        Err(error).context("going on as the new cfork")
    }
}

pub fn run(repo: &Repo, here: &Path, args: Args) -> Result<ExitCode> {
    let home = repo.views().join(".dev");
    if args.list {
        list(repo)?;
        return Ok(ExitCode::SUCCESS);
    }
    let view = args.view.as_deref().context("missing view")?;
    ensure!(args.gate.is_none() || view == "last-good", "--gate requires last-good");
    let mut signals = signal_hook::iterator::Signals::new([
        signal_hook::consts::SIGTERM,
        signal_hook::consts::SIGINT,
        signal_hook::consts::SIGHUP,
    ])?;
    std::thread::spawn(move || {
        signals.forever().next();
        STOP.store(true, Ordering::Relaxed);
    });
    // From here on an error ends the server as well.
    let mut resumed = None;
    if let Some((path, h)) = Handover::take()? {
        // SAFETY: the program before us kept these open for us and nobody else has them.
        let open = |fd| (fd >= 0).then(|| unsafe { OwnedFd::from_raw_fd(fd) });
        let [out, err, lock] = [h.out, h.err, h.lock].map(open);
        for fd in [&out, &err, &lock].into_iter().flatten() {
            rustix::io::fcntl_setfd(fd, rustix::io::FdFlags::CLOEXEC)?;
        }
        let root = Root { repo: repo.clone(), path, own: h.own.clone() };
        let child = (h.pid != 0).then(|| Group::of(h.pid)).transpose()?;
        let lock = lock.context("no lock")?.into();
        let running = Running { child, port: h.port, out, err, lock, name: String::new() };
        resumed = Some((root, running, h));
    }
    let own = own::paths(repo, here, &args.own)?;
    fs::create_dir_all(&home)?;
    ensure!(
        !home.canonicalize()?.starts_with(&repo.root),
        "set XDG_CACHE_HOME outside the repository"
    );
    // The same for the next program in this process, and for no other server.
    let id = format!("{}-{}", std::process::id(), home.display());
    let private = !args.own.is_empty();
    let mut ask = json!({"view":view, "server":id, "own":private, "again":resumed.is_some()});
    let (mut first, reader) = subscribe(repo, &ask)?;
    let (frozen, me) = (first.frozen, std::mem::take(&mut first.me));
    let view = first.view.clone();
    (ask["view"], ask["again"]) = (view.clone().into(), true.into());
    let owner = private.then(|| me.clone());
    let (tx, rx) = mpsc::channel();
    // A server from before `cfork` knew about programs stays what it was.
    let program = match &resumed {
        Some((.., h)) if h.native.is_none() => None,
        _ => native::find(repo, &args, &first)?,
    };
    let builds = program.is_some();
    let mut name = format!("by {me}");
    let (root, mut running, mut live, troubles, state) = match resumed {
        Some((root, running, h)) => {
            let live = Live::start(repo, &root, &args, first, Some(&h), builds)?;
            eprintln!("cfork dev: going on with the new cfork");
            (root, running, live, h.troubles, h.native)
        }
        None => {
            builds::sweep(repo);
            let (root, mut lock) = Root::new(repo, &home, &format!("{view}@{me}"), own, builds)?;
            let live = Live::start(repo, &root, &args, first, None, builds)?;
            let socket = TcpListener::bind(("127.0.0.1", args.port.unwrap_or(0)))?;
            let port = socket.local_addr()?.port();
            drop(socket);
            if !root.own.is_empty() {
                name.push_str(&format!(", own {}", root.own.join(", ")));
            }
            let dir = &live.folder.root;
            let mut output = [None, None];
            let mut child = None;
            if builds {
                eprintln!("cfork dev: {view}  PORT={port}  {}  {name}", dir.display());
            } else {
                let (group, pipes) = server(repo, &args.command, dir, &root.own, port)?;
                let line = format!(
                    "{view}  http://localhost:{port}  pid={}  {}  {name}",
                    group.pid.as_raw_nonzero(),
                    dir.display()
                );
                writeln!(lock, "{line}")?;
                eprintln!("cfork dev: {line}");
                (child, output) = (Some(group), pipes);
            }
            let [out, err] = output;
            let running = Running { child, port, out, err, lock, name: String::new() };
            (root, running, live, Value::Null, None)
        }
    };
    running.name = name;
    if !frozen {
        {
            let (repo, tx) = (repo.clone(), tx.clone());
            std::thread::spawn(move || follow(&repo, &ask, reader, &tx));
        }
        let answers = tx.clone();
        let port = running.port;
        let from = Server { id, view: view.clone(), port, program: builds, owner };
        let root = live.folder.root.clone();
        let mut health = Health::new(from, root, live.at.clone(), move |page, status| {
            let _ = answers.send(Message::Answer(page, status));
        });
        // Those of another build may look different.
        health.troubles =
            serde_json::from_value::<BTreeMap<String, Trouble>>(troubles).unwrap_or_default();
        live.health = Some(health);
    }
    live.folder.protect(tx.clone())?;
    live.install_aside(&tx);
    let mut native = program.map(|p| Native::new(p, &root, &live, state));
    let mut readers = vec![];
    if let (Some(out), Some(err)) = (&running.out, &running.err) {
        match &mut native {
            Some(native) => native.read(out, err, &tx)?,
            None => readers = forward_all(out, err, &tx)?,
        }
    }
    let mut queue = vec![];
    // Nothing is published while a program is being built, so that it is all from one moment.
    let mut later = vec![];
    let mut due = Instant::now();
    let mut looked = Instant::now();
    let mut build = daemon::build();
    let mut said = false;
    loop {
        if STOP.load(Ordering::Relaxed) {
            let news = live.health.as_mut().and_then(|h| h.end(false));
            live.tell(repo, news);
            if let Some(native) = &mut native {
                native.stop(&mut running);
            }
            return Ok(ExitCode::from(130));
        }
        let status = running.child.as_mut().map(Group::try_wait).transpose()?.flatten();
        if let Some(status) = status {
            if let Some(native) = &mut native {
                native.ended(&mut live, &mut running, status, &rx, &mut later)?;
                if frozen {
                    return Ok(crate::code(status));
                }
                continue;
            }
            drop(running);
            for reader in readers {
                let _ = reader.join();
            }
            for message in rx.try_iter() {
                if let Message::Output(s, time, _) = message {
                    live.line(&s, time)
                }
            }
            let news = live.health.as_mut().and_then(|h| h.end(!status.success()));
            live.tell(repo, news);
            return Ok(crate::code(status));
        }
        if looked.elapsed() > Duration::from_millis(500) {
            looked = Instant::now();
            let now = daemon::current_build();
            // Twice the same, so it is all there.
            if now != daemon::build()
                && std::mem::replace(&mut build, now.clone()) == now
                && !live.installing()
                && !native.as_ref().is_some_and(Native::is_building)
                && let Err(e) = running.hand_over(&live, &root, native.as_ref())
                && !std::mem::replace(&mut said, true)
            {
                eprintln!("cfork dev: {e:#}; trying again");
            }
        }
        if let Some(good) = live.good.as_mut() {
            good.remind(repo);
        }
        let news = live.health.as_mut().and_then(|h| h.tick(util::now_ms()));
        live.tell(repo, news);
        if let Some(native) = native.as_mut().filter(|_| queue.is_empty()) {
            let here = Place { repo, root: &root, port: running.port };
            if let Some(code) = native.tick(&here, &mut live, &mut running, &tx, frozen)? {
                return Ok(code);
            }
        }
        let building = native.as_ref().is_some_and(Native::is_building);
        if !queue.is_empty() && Instant::now() >= due {
            if live.publish(repo, std::mem::take(&mut queue))? {
                due = Instant::now() + Duration::from_millis(args.interval);
            }
            continue;
        }
        let wait = Duration::from_millis(40);
        let wait = if queue.is_empty() {
            wait
        } else {
            wait.min(due.saturating_duration_since(Instant::now()))
        };
        // A slow gate can leave many batches already waiting. Drain a
        // bounded burst before the next publication, even when it is due.
        let mut messages = if building { vec![] } else { std::mem::take(&mut later) };
        if messages.is_empty() {
            match rx.recv_timeout(wait) {
                Ok(first) => messages.push(first),
                Err(mpsc::RecvTimeoutError::Disconnected) => std::thread::sleep(wait),
                Err(mpsc::RecvTimeoutError::Timeout) => {}
            }
        }
        messages.extend(rx.try_iter().take(1024));
        for msg in messages {
            match msg {
                Message::Batch(_) | Message::Installed(_) if building => later.push(msg),
                Message::Batch(f) if f.number == 0 => {
                    if !queue.is_empty() {
                        live.publish(repo, std::mem::take(&mut queue))?;
                    }
                    live.catch_up(repo, *f)?;
                }
                Message::Batch(f) => queue.push(*f),
                Message::Touched(p) => live.folder.verify(&p)?,
                Message::Output(s, time, err) => match &mut native {
                    Some(native) => native.line(s, err),
                    None => live.line(&s, time),
                },
                Message::Answer(page, status) => {
                    if let Some(h) = &mut live.health {
                        h.answer(&page, status);
                    }
                }
                Message::Installed(root) => live.installed(repo, &root)?,
                Message::End(e) => bail!("{e}"),
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::first_error;

    #[test]
    fn the_first_error_is_what_counts() {
        let linker = "main.c: In function 'main':\nmain.c:2:9: warning: implicit declaration of \
                      function 'utile'\n/usr/bin/ld: /tmp/a.o: in function `main':\nmain.c:(.text\
                      +0xe): undefined reference to `utile'\ncollect2: error: ld returned 1\n";
        assert!(first_error(linker).starts_with("main.c:(.text+0xe): undefined reference"));
        let rust = "warning: unused\n --> a.rs:1:1\n\nerror[E0308]: mismatched types\n --> a.rs:2:2\n\n\
                    For more information about this error, try `rustc --explain E0308`.\n";
        assert_eq!(first_error(rust), "error[E0308]: mismatched types\n --> a.rs:2:2");
        assert_eq!(
            first_error("# example.com/app\n./a.go:1:2: undefined: x\n"),
            "./a.go:1:2: undefined: x"
        );
        assert_eq!(first_error("no sign of anything\n"), "no sign of anything");
    }
}
