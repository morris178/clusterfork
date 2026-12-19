//! The process that owns the log: one per repository, started by the first command that needs it.

use crate::core::{Core, ViewName};
use crate::measure::Measure;
use crate::repo::Repo;
use crate::system::like_macos;
use crate::util;
use anyhow::{Context, Result, bail};
use notify::{EventKind, RecommendedWatcher, RecursiveMode, Watcher, event::AccessKind};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use std::collections::BTreeSet;
use std::fs;
use std::io::{BufRead, BufReader, Write};
use std::os::unix::fs::{DirBuilderExt, MetadataExt};
use std::os::unix::net::{UnixListener, UnixStream};
use std::path::{Component, Path, PathBuf};
use std::sync::mpsc::{Receiver, RecvTimeoutError, channel};
use std::sync::{Arc, Mutex, MutexGuard};
use std::time::{Duration, Instant};

/// One line of JSON each way per connection.
#[derive(Serialize, Deserialize)]
pub struct Request {
    /// The program asking; a daemon from another build makes way.
    pub build: String,
    pub name: String,
    #[serde(default)]
    pub args: Value,
    #[serde(default)]
    pub env: Value,
}

#[derive(Serialize, Deserialize, Default)]
pub struct Response {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub error: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub warning: Option<String>,
    /// Set by a daemon that is stopping because the program was replaced.
    #[serde(default)]
    pub outdated: bool,
    /// It could not tell who was asking. Nothing was done, and a moment later it may know.
    #[serde(default)]
    pub unclear: bool,
    #[serde(default)]
    pub text: String,
    #[serde(default)]
    pub data: Value,
}

/// This program's file and which build it was when this process started. Looked up once: after
/// an update the system no longer knows where the file of a running process was.
pub fn program() -> &'static (PathBuf, String) {
    static PROGRAM: std::sync::OnceLock<(PathBuf, String)> = std::sync::OnceLock::new();
    PROGRAM.get_or_init(|| {
        let path = std::env::current_exe().unwrap_or_default();
        let build = build_of(&path);
        (path, build)
    })
}

fn build_of(path: &Path) -> String {
    let file = fs::metadata(path);
    let file = file.map(|m| format!("{}.{}.{}", m.mtime(), m.mtime_nsec(), m.len()));
    format!("{} {}", env!("CARGO_PKG_VERSION"), file.unwrap_or_default())
}

/// Changes when the program is rebuilt.
pub fn build() -> String {
    program().1.clone()
}

/// Whether another build has taken this program's place. A server runs for days; it must not
/// send the daemon of the new build away.
pub fn replaced() -> bool {
    current_build() != program().1
}

/// The build that is in this program's place now.
pub fn current_build() -> String {
    build_of(&program().0)
}

type Shared = Arc<Mutex<Core>>;

pub(crate) fn lock(core: &Shared) -> MutexGuard<'_, Core> {
    // A panic while the state was being changed leaves it unreliable, but the log is sound.
    core.lock().unwrap_or_else(|_| {
        eprintln!("stopping after a panic; the next command starts afresh from the log");
        std::process::exit(4)
    })
}

pub fn run(repo: Repo, create: bool) -> Result<()> {
    let state = repo.state();
    fs::create_dir_all(&state)?;
    let guard = fs::File::create(state.join("lock"))?;
    if rustix::fs::flock(&guard, rustix::fs::FlockOperation::NonBlockingLockExclusive).is_err() {
        return Ok(()); // Somebody was faster; the client finds that one.
    }
    let _ = rustix::process::setsid();
    let socket = repo.socket();
    let dir = socket.parent().context("socket path")?;
    fs::DirBuilder::new().recursive(true).mode(0o700).create(dir)?;
    if fs::metadata(dir)?.uid() != rustix::process::getuid().as_raw() {
        bail!("{} belongs to somebody else", dir.display());
    }
    let started = Instant::now();
    let core = Core::open(repo.clone(), create)?;
    eprintln!("started in {:?} with {} events", started.elapsed(), core.model.pos());
    let core: Shared = Arc::new(Mutex::new(core));

    let _ = fs::remove_file(&socket);
    let listener = UnixListener::bind(&socket).with_context(|| socket.display().to_string())?;
    fs::write(state.join("pid"), std::process::id().to_string())?;
    #[cfg(target_os = "linux")]
    std::thread::spawn(leave_session);
    // The folder can be deleted and made anew, with a daemon of its own, while we run; and the
    // socket can be cleaned away, so that nobody reaches us.
    let ours = {
        let (lock, at, socket) = (guard.metadata()?.ino(), state.join("lock"), socket.clone());
        let bound = fs::metadata(&socket)?.ino();
        let is = |path: &Path, inode: u64| fs::metadata(path).is_ok_and(|m| m.ino() == inode);
        move || (is(&at, lock), is(&socket, bound))
    };
    let stop = {
        let (core, socket, ours) = (core.clone(), socket.clone(), ours.clone());
        move || -> ! {
            let (folder, reachable) = ours();
            if !folder {
                std::process::exit(0);
            }
            // With the lock held nothing is half done.
            let mut core = lock(&core);
            core.sync();
            core.seen.last_look();
            core.save();
            if reachable {
                let _ = fs::remove_file(&socket);
            }
            eprintln!("stopped");
            std::process::exit(0)
        }
    };
    {
        let stop = stop.clone();
        let mut signals = signal_hook::iterator::Signals::new([
            signal_hook::consts::SIGTERM,
            signal_hook::consts::SIGINT,
        ])?;
        std::thread::spawn(move || {
            if signals.forever().next().is_some() {
                stop()
            }
        });
    }
    {
        let core = core.clone();
        std::thread::spawn(move || watch(&core));
    }
    {
        let (core, stop, ours) = (core.clone(), stop.clone(), ours.clone());
        let (state, shared) = (state.clone(), core.clone());
        std::thread::spawn(move || {
            loop {
                std::thread::sleep(Duration::from_secs(1));
                if !state.join("log.db").exists() || ours() != (true, true) {
                    stop();
                }
                crate::titles::ask(&core);
                crate::titles::find(&core);
                crate::trust::listen(&core);
                let mut core = lock(&core);
                if let Err(e) = core.sweep() {
                    eprintln!("checking displaced files: {e:#}");
                }
                core.end_commands();
                core.forget_issues();
                core.sweep_apps();
                core.hear_waiting(crate::client::HOOK_TIMEOUT.as_millis() as i64 + 1000);
                if let Some((branch, child)) = core.start_landing() {
                    look_after(&shared, branch, child);
                }
                // Started on demand, so there is no reason to stay for nobody.
                let idle = util::now_ms() - core.last_request > 4 * 3600 * 1000;
                let working = core.agents.values().any(|a| a.busy());
                if idle && !working {
                    drop(core);
                    stop();
                }
            }
        });
    }
    // Accepted only with the list of the unserved in hand, so that one who leaves misses nobody.
    listener.set_nonblocking(true)?;
    let _ = LISTENER.set(listener.try_clone()?);
    let mut id = 0;
    loop {
        use std::os::fd::AsRawFd;
        let fd = listener.as_raw_fd();
        crate::terminal::poll(&mut [libc::pollfd { fd, events: libc::POLLIN, revents: 0 }], None);
        let mut waiting = unserved();
        while let Ok((stream, _)) = listener.accept() {
            // Some systems pass on the listener's mode.
            if stream.set_nonblocking(false).is_err() {
                continue;
            }
            id += 1;
            if let Ok(copy) = stream.try_clone() {
                waiting.push((id, copy));
            }
            let (core, unserved) = (core.clone(), Unserved(id));
            std::thread::spawn(move || {
                if let Err(e) = serve(&core, stream, unserved) {
                    eprintln!("connection: {e:#}");
                }
            });
        }
    }
}

/// A landing reports its own result. If its process is killed, somebody else has to.
fn look_after(core: &Shared, mut branch: String, mut child: std::process::Child) {
    let shared = core.clone();
    std::thread::spawn(move || {
        loop {
            let _ = child.wait();
            let mut core = lock(&shared);
            if core.waiting.iter().any(|w| w.branch == branch && w.is_run_by(child.id())) {
                let text = "its process ended without a result";
                let _ = core.land_failed(&json!({ "waited": branch, "text": text }));
                core.save();
            }
            // Drain ready requests without making each one wait a second for the next sweep.
            if core.stopping || core.waiting.is_empty() {
                break;
            }
            let Some(next) = core.start_landing() else { break };
            (branch, child) = next;
        }
    });
}

/// Whoever runs agents may put each session into a systemd scope and end it with everything in
/// it; a session of one's own does not help against that. So the daemon moves to a scope of its
/// own. Done by itself and once it answers, so that nobody waits for it. Without systemd
/// everything stays as it is.
#[cfg(target_os = "linux")]
fn leave_session() {
    let pid = std::process::id().to_string();
    let manager = ["org.freedesktop.systemd1", "/org/freedesktop/systemd1"];
    let _ = std::process::Command::new("busctl")
        .args(["--user", "--quiet", "--timeout=10", "call"])
        .args(manager)
        .args(["org.freedesktop.systemd1.Manager", "StartTransientUnit", "ssa(sv)a(sa(sv))"])
        .args([&format!("cfork-{pid}.scope"), "fail", "3"])
        .args(["PIDs", "au", "1", &pid])
        .args(["Description", "s", "Clusterfork daemon"])
        .args(["CollectMode", "s", "inactive-or-failed", "0"])
        .stdin(std::process::Stdio::null())
        .stdout(std::process::Stdio::null())
        .stderr(std::process::Stdio::null())
        .status();
}

/// Connections whose request nobody has taken up yet. A daemon that leaves for another build sends
/// them on to the next one, so that a command started right after an update is not left without an
/// answer: nothing of theirs has been done.
static UNSERVED: Mutex<Vec<(usize, UnixStream)>> = Mutex::new(Vec::new());
static LISTENER: std::sync::OnceLock<UnixListener> = std::sync::OnceLock::new();

fn unserved() -> MutexGuard<'static, Vec<(usize, UnixStream)>> {
    UNSERVED.lock().unwrap_or_else(std::sync::PoisonError::into_inner)
}

/// A connection until its request is taken up, or it has ended.
struct Unserved(usize);

impl Unserved {
    fn taken(&self) {
        unserved().retain(|(id, _)| *id != self.0);
    }
}

impl Drop for Unserved {
    fn drop(&mut self) {
        self.taken();
    }
}

/// Tells everybody who is waiting, or still in the queue of the socket, to ask the next daemon.
/// The socket is gone by then, so nobody comes after.
fn turn_away() {
    let mut line =
        serde_json::to_vec(&Response { outdated: true, ..Response::default() }).unwrap_or_default();
    line.push(b'\n');
    let tell = |stream: &UnixStream| {
        let _ = stream.set_nonblocking(false);
        let _ = stream.set_write_timeout(Some(Duration::from_millis(100)));
        let _ = (&*stream).write_all(&line);
    };
    let mut waiting = unserved();
    waiting.drain(..).for_each(|(_, stream)| tell(&stream));
    while let Some(Ok((stream, _))) = LISTENER.get().map(UnixListener::accept) {
        tell(&stream);
    }
}

/// True if the daemon should stop.
fn serve(core: &Shared, stream: UnixStream, unserved: Unserved) -> Result<()> {
    let begun = Instant::now();
    let mut line = String::new();
    let mut reader = BufReader::new(stream.try_clone()?);
    reader.read_line(&mut line)?;
    if line.trim().is_empty() {
        return Ok(());
    }
    let request: Request = serde_json::from_str(&line)?;
    let answer = |r: &Response| -> Result<()> {
        let mut text = serde_json::to_vec(r)?;
        text.push(b'\n');
        (&stream).write_all(&text)?;
        Ok(())
    };
    if request.build != build() {
        // Who asks from inside a command of the relay build can't start another one.
        if !request.env[crate::relay::CONFINED].is_null() {
            return answer(&Response { outdated: true, ..Response::default() });
        }
        let mut core = lock(core);
        unserved.taken();
        core.sync();
        core.seen.last_look();
        core.save();
        leave(&core, || {
            turn_away();
            answer(&Response { outdated: true, ..Response::default() })
        });
    }
    // These answer in a form of their own, and find the next daemon by themselves.
    if matches!(request.name.as_str(), "dev" | "subscribe") {
        unserved.taken();
    }
    if request.name == "dev" {
        return crate::dev::serve(core, &request.args, &request.env, stream);
    }
    if request.name == "subscribe" {
        return subscribe(core, &request.args, &stream);
    }
    let mut guard = lock(core);
    unserved.taken();
    guard.last_request = util::now_ms();
    let mut response = if request.name == "hook" {
        Response { data: guard.hook(&request.args, &request.env), ..Response::default() }
    } else {
        match guard.command(&request.name, &request.args, &request.env) {
            Ok(r) => Response { text: r.text, data: r.data, ..Response::default() },
            Err(e) => {
                let unclear = e.is::<crate::caller::Unclear>();
                Response { error: Some(format!("{e:#}")), unclear, ..Response::default() }
            }
        }
    };
    // A follower may have just queued, or the next candidate may now be
    // known. Start promptly, even if a test takes less than one sweep.
    if response.error.is_none()
        && (request.name == "land_after"
            || request.name == "land_prepare"
                && (response.data["queued"] == true || response.data["tree"].is_string()))
        && let Some((branch, child)) = guard.start_ahead()
    {
        look_after(core, branch, child);
    }
    // Keep diagnostics separate from stdout (JSON, diffs, and so on).
    // Status and doctor already include every affected session.
    if request.env.get("cli_pid").is_some() && !matches!(request.name.as_str(), "status" | "doctor")
    {
        response.warning = crate::caller::session(&request.env)
            .and_then(|key| guard.agents.get(key))
            .and_then(crate::agents::Agent::hook_warning);
    }
    let stopping = guard.stopping;
    if stopping {
        guard.seen.last_look();
    }
    // Which tools are running must not be lost in a crash: it says whose the next change is.
    guard.save();
    if stopping {
        leave(&guard, || answer(&response));
    }
    drop(guard);
    // A client that stops reading must not hold up everyone else.
    let here = begun.elapsed();
    let sent = answer(&response);
    if request.name == "hook" {
        crate::titles::ask(core);
        crate::titles::find(core);
        // The client says how long it all took, its own start included.
        let mut took = String::new();
        // macOS refuses this when the client has gone, and then there is nothing to wait for.
        let _ = stream.set_read_timeout(Some(Duration::from_millis(500)));
        let _ = reader.read_line(&mut took);
        let took = took.trim().parse().unwrap_or(here.as_micros() as i64);
        let args = &request.args;
        let mut core = lock(core);
        let agent = core.name_of(args);
        let tool = args["tool_name"].as_str().or(args["hook_event_name"].as_str());
        let m = Measure::new("hook", &agent).tool(tool.unwrap_or_default());
        let m = m.detail(args["hook_event_name"].as_str().unwrap_or_default());
        core.measure(Measure { micros: took, size: here.as_micros() as i64, ..m });
    }
    sent
}

/// Ends the daemon with this answer. Whoever gets it takes it that nobody looks any more. A last
/// look after that would put the next change down to a command that still runs, and it may be while
/// the next daemon looks, too. So the core stays locked until the end.
fn leave(core: &Core, answer: impl FnOnce() -> Result<()>) -> ! {
    let _ = fs::remove_file(core.repo.socket());
    let _ = answer();
    eprintln!("stopped");
    std::process::exit(0);
}

/// Sends a line per batch until the other side hangs up: first every path of the view, with
/// `number` 0, then what changes.
fn subscribe(core: &Shared, args: &Value, stream: &UnixStream) -> Result<()> {
    let (first, batches) = {
        let mut core = lock(core);
        let view = match args["view"].as_str() {
            None | Some("merged") => ViewName::Merged,
            Some(name) => {
                let human = core.human.clone();
                ViewName::Branch(core.branch_named(name, &human)?)
            }
        };
        let files = core.snapshot(&view)?;
        (
            json!({ "number": 0, "view": args["view"], "by": "", "files": files }),
            core.subscribe(view),
        )
    };
    let mut out = stream;
    writeln!(out, "{first}")?;
    for batch in batches {
        writeln!(out, "{}", serde_json::to_string(&batch)?)?;
    }
    Ok(())
}

// ---- the file watcher ----

fn watch(core: &Shared) {
    let (tx, rx) = channel::<notify::Result<notify::Event>>();
    let mut watcher = match notify::recommended_watcher(tx) {
        Ok(w) => Some(w),
        Err(e) => {
            eprintln!("no file watching ({e}); looking every two seconds instead");
            None
        }
    };
    let mut watched: BTreeSet<PathBuf> = BTreeSet::new();
    let mut failed = false;
    let root = lock(core).repo.root.clone();
    loop {
        if let Some(w) = &mut watcher
            && !update_watches(core, w, &mut watched)
            && !failed
        {
            failed = true;
            eprintln!("cannot watch every directory; also looking every two seconds");
        }
        let polling = failed || watcher.is_none();
        let wait = Duration::from_secs(if polling { 2 } else { 20 });
        // Git has no event for "done".
        let left = !lock(core).later.is_empty();
        let found = collect(&rx, &root, if left { Duration::from_millis(50) } else { wait });
        match found {
            Some((paths, false)) => {
                let mut core = lock(core);
                let paths = paths.iter().filter_map(|p| core.tree.relative(p)).collect();
                core.sync_paths(&paths);
                if left {
                    core.again();
                }
                core.save();
            }
            None if left => {
                let mut core = lock(core);
                core.again();
                core.save();
            }
            // Nothing, or more than the kernel could queue.
            _ => {
                let mut core = lock(core);
                core.sync();
                core.save();
            }
        }
    }
}

/// Waits for events and then for a short silence, so that what belongs together arrives
/// together. The flag says that some events were lost.
fn collect(
    rx: &Receiver<notify::Result<notify::Event>>,
    root: &Path,
    wait: Duration,
) -> Option<(BTreeSet<PathBuf>, bool)> {
    const SILENCE: Duration = Duration::from_millis(40);
    const AT_MOST: Duration = Duration::from_millis(250);
    let mut paths = BTreeSet::new();
    let mut lost = false;
    let mut first: Option<Instant> = None;
    let deadline = Instant::now() + wait;
    loop {
        let timeout = match first {
            None => deadline.saturating_duration_since(Instant::now()),
            Some(t) if t.elapsed() > AT_MOST => break,
            Some(_) => SILENCE,
        };
        match rx.recv_timeout(timeout) {
            Ok(Ok(event)) => {
                lost |= event.need_rescan();
                let reading = matches!(event.kind, EventKind::Access(k)
                    if !matches!(k, AccessKind::Close(notify::event::AccessMode::Write)));
                let new: Vec<PathBuf> =
                    event.paths.into_iter().filter(|p| !is_left(root, p)).collect();
                if !reading && (lost || !new.is_empty()) {
                    paths.extend(new);
                    first.get_or_insert_with(Instant::now);
                }
            }
            Ok(Err(_)) => lost = true,
            Err(RecvTimeoutError::Timeout) if first.is_some() => break,
            Err(RecvTimeoutError::Timeout) => return None,
            Err(RecvTimeoutError::Disconnected) => {
                std::thread::sleep(wait);
                return None;
            }
        }
    }
    Some((paths, lost))
}

/// Whether nothing at this path is of interest. Where a whole folder is watched, every file that an
/// install writes is reported.
fn is_left(root: &Path, path: &Path) -> bool {
    let name = |c: Component| c.as_os_str().to_str().is_some_and(crate::ignores::is_store);
    path.strip_prefix(root).unwrap_or(path).components().any(name)
}

/// One watch for each directory that is not ignored. On macOS one for the whole folder: there
/// each new watch starts the others again, and what happens meanwhile is lost.
fn update_watches(
    core: &Shared,
    watcher: &mut RecommendedWatcher,
    watched: &mut BTreeSet<PathBuf>,
) -> bool {
    if like_macos() {
        let root = lock(core).repo.root.clone();
        let done =
            watched.contains(&root) || watcher.watch(&root, RecursiveMode::Recursive).is_ok();
        if done && watched.insert(root) {
            // What happened before it was watched.
            let mut core = lock(core);
            core.sync();
            core.save();
        }
        return done;
    }
    let dirs = lock(core).tree.dirs.clone();
    let gone: Vec<PathBuf> = watched.iter().filter(|d| !d.is_dir()).cloned().collect();
    for dir in gone {
        let _ = watcher.unwatch(&dir);
        watched.remove(&dir);
    }
    let mut all = true;
    let first = watched.is_empty();
    let mut new = BTreeSet::new();
    for dir in dirs {
        if !watched.contains(&dir) && dir.is_dir() {
            match watcher.watch(&dir, RecursiveMode::NonRecursive) {
                Ok(()) => {
                    watched.insert(dir.clone());
                    new.insert(dir);
                }
                Err(_) => all = false,
            }
        }
    }
    if !first && !new.is_empty() {
        // What appeared in them before they were watched.
        let mut guard = lock(core);
        let new = new.iter().filter_map(|d| guard.tree.relative(d)).collect();
        guard.sync_paths(&new);
        guard.save();
        drop(guard);
        return update_watches(core, watcher, watched) && all;
    }
    all
}
