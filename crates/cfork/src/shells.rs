//! Which agent a shell of Claude Code belonged to, also when the shell is gone.
//!
//! A subagent's command says whose it is in its last line, and what it starts has that in
//! `CFORK_AGENT`. A session that began before there was a hook for that has only the line, and
//! `nohup ./land.sh &` outlives the shell that has it. But each shell has a process session of its
//! own, which what it started stays in. So a thread looks at the shells of such a session while
//! they are there. They may be gone after a millisecond or two, and nothing in the system tells
//! of them to somebody who is not root. So it looks often, but only until it has seen them, and
//! has them wait for it with a `Gate`.
//!
//! What it has not seen it doesn't know. That only one agent had a command running proves
//! nothing: what a person types after `!` in Claude Code has a shell like any other, and no hook.

use crate::running::{Given, Process, children, given, line, processes, stat, variables};
use crate::shell;
use crate::system::like_macos;
use crate::util;
use serde::{Deserialize, Serialize};
use std::collections::{BTreeMap, BTreeSet};
use std::path::PathBuf;
use std::sync::{Arc, Condvar, Mutex, MutexGuard};
use std::time::{Duration, Instant};

/// The person may take a while to allow a command.
const AT_MOST: Duration = Duration::from_secs(600);
/// For so long after a shell has started its own children are looked at. With `setsid` they leave
/// its session.
const YOUNG: Duration = Duration::from_millis(100);

/// A shell that was seen.
#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct Seen {
    /// Claude Code's.
    pub session: String,
    pub shell: Given,
    /// Key of its agent, once that is known.
    pub agent: Option<String>,
    /// A command that it may have run ended before that was known. So it never will be.
    #[serde(default)]
    pub doubtful: bool,
    /// Numbers of the process sessions that it and what it started are in. A number is not used
    /// again as long as anything is in that session.
    sessions: BTreeSet<i32>,
    /// What it started and is known to run, as long as the shell itself is gone.
    left: Vec<Process>,
}

impl Seen {
    fn new(session: String, shell: Given) -> Seen {
        let agent = shell::signer(&shell.line).map(|id| format!("{session}/{id}"));
        let (sessions, left) = (BTreeSet::new(), vec![]);
        let mut seen = Seen { session, shell, agent, doubtful: false, sessions, left };
        seen.enter(seen.shell.process);
        seen
    }

    /// Takes note of a process session if it was begun by this process. Any other is either known
    /// or shared with somebody else.
    fn enter(&mut self, p: Process) {
        if p.session == p.pid {
            self.sessions.insert(p.session);
        }
    }

    /// Whether one of these processes was started by that shell.
    pub fn has(&self, inside: &[Process]) -> bool {
        let known = |p: &Process| self.left.iter().any(|l| l.pid == p.pid && l.start == p.start);
        inside.iter().any(|p| self.sessions.contains(&p.session) || known(p))
    }

    /// Whether anything of it still runs. `all` is asked only if what was known has ended.
    fn lives(&mut self, all: &mut Option<Vec<Process>>) -> bool {
        if self.shell.process.is_there() {
            return true;
        }
        self.left.retain(Process::is_there);
        if self.left.is_empty() {
            let all = all.get_or_insert_with(processes);
            let of = all.iter().filter(|p| self.sessions.contains(&p.session));
            self.left = of.take(16).copied().collect();
        }
        !self.left.is_empty()
    }

    /// Looks at what it has started by now.
    fn follow(&mut self) {
        let known: Vec<i32> = self.left.iter().map(|p| p.pid).collect();
        let mut next = children(self.shell.process.pid);
        next.extend(&known);
        for _ in 0..64 {
            let Some(pid) = next.pop() else { break };
            let Some((now, _)) = stat(pid) else { continue };
            match self.left.iter().find(|p| p.pid == pid) {
                Some(before) if before.start != now.start => continue,
                Some(_) => {}
                None => self.left.push(now),
            }
            self.enter(now);
            next.extend(children(pid).into_iter().filter(|c| !known.contains(c)));
        }
    }
}

/// The first thing that each shell of Claude Code does is to read a file with the functions of the
/// person's own shell. Whoever has a lease on a file is asked before somebody else may open it. So
/// we have one while we expect a shell, and give it back once we have seen who is there. If we
/// should hang, the system takes it away after 45 seconds, and if we end, at once.
#[cfg(target_os = "linux")]
struct Gate(std::fs::File);

#[cfg(target_os = "linux")]
impl Gate {
    fn lease(file: &std::fs::File, command: i32, argument: i32) -> i32 {
        use std::os::fd::AsRawFd;
        // SAFETY: integer argument and a live descriptor.
        unsafe { libc::fcntl(file.as_raw_fd(), command, argument) }
    }

    /// `None` while somebody has it open, or where there are no leases.
    fn close(path: &str) -> Option<Gate> {
        /// From `linux/fcntl.h`. The signal that tells of somebody at the gate.
        const F_SETSIG: i32 = 10;
        let file = std::fs::File::open(path).ok()?;
        // Usually that is one which ends the program. This one is ignored.
        let quiet = Gate::lease(&file, F_SETSIG, libc::SIGURG) == 0;
        let closed = quiet && Gate::lease(&file, libc::F_SETLEASE, libc::F_WRLCK) == 0;
        closed.then_some(Gate(file))
    }

    /// Whether a shell waits there.
    fn is_wanted(&self) -> bool {
        Gate::lease(&self.0, libc::F_GETLEASE, 0) != libc::F_WRLCK
    }
}

#[cfg(target_os = "linux")]
impl Drop for Gate {
    fn drop(&mut self) {
        // Closing would do as well, unless a program that we start has a copy for a moment.
        Gate::lease(&self.0, libc::F_SETLEASE, libc::F_UNLCK);
    }
}

#[cfg(not(target_os = "linux"))]
struct Gate;

#[cfg(not(target_os = "linux"))]
impl Gate {
    fn close(_path: &str) -> Option<Gate> {
        None
    }

    fn is_wanted(&self) -> bool {
        false
    }
}

/// The file that a shell of Claude Code begins with.
fn first_file(line: &str) -> Option<&str> {
    let path = line.split_once("source ")?.1.split_once(" 2>")?.0;
    path.contains("/shell-snapshots/").then(|| path.trim_matches('\''))
}

/// The files that the shells of this Claude Code may begin with, as long as none was seen. It makes
/// one when it starts, with the time in the name, and so do others that start then.
fn first_files(claude: i32) -> Vec<String> {
    let (now, all) = (util::now_ms(), variables(claude).unwrap_or_default());
    let began = stat(claude).and_then(|(p, _)| p.since(now)).unwrap_or(now);
    let var = |name: &str| {
        let mut all = all.split(|b| *b == 0).filter_map(|v| std::str::from_utf8(v).ok());
        all.find_map(|v| v.strip_prefix(name)?.strip_prefix('=').map(PathBuf::from))
    };
    let dir = var("CLAUDE_CONFIG_DIR").or_else(|| Some(var("HOME")?.join(".claude")));
    let Some(dir) = dir.map(|d| d.join("shell-snapshots")) else { return vec![] };
    // `snapshot-bash-1797429527532-o8omvw.sh`
    let time = |name: &str| name.split('-').nth(2)?.parse::<i64>().ok();
    let names = std::fs::read_dir(&dir).into_iter().flatten().flatten().map(|e| e.file_name());
    let names = names.filter_map(|n| n.into_string().ok());
    let timed = names.filter_map(|n| Some((time(&n).filter(|t| *t >= began - 1000)?, n)));
    let timed: BTreeSet<(i64, String)> = timed.collect();
    timed.into_iter().take(4).map(|(_, n)| dir.join(n).display().to_string()).collect()
}

/// A command whose shell is about to start.
struct Expected {
    claude: i32,
    session: String,
    call: String,
    /// What the shell will be given, if no other hook changes it.
    text: String,
    since: Instant,
}

#[derive(Default)]
struct State {
    expected: Vec<Expected>,
    seen: Vec<Seen>,
    /// What the shells of each Claude Code begin with, once one was seen.
    first: BTreeMap<i32, String>,
    gates: BTreeMap<(i32, String), Gate>,
    /// Something is not saved yet.
    changed: bool,
    looking: bool,
}

impl State {
    /// Before each shell that is expected, also if it was opened for the one before.
    fn close_gates(&mut self, claude: i32) {
        let paths = self.first.get(&claude).map(|p| vec![p.clone()]);
        for path in paths.unwrap_or_else(|| first_files(claude)) {
            let key = (claude, path);
            if !self.gates.contains_key(&key) {
                self.gates.extend(Gate::close(&key.1).map(|gate| (key, gate)));
            }
        }
    }
}

#[derive(Default)]
pub struct Shells {
    state: Mutex<State>,
    more: Condvar,
}

impl Shells {
    /// What an earlier daemon has seen and still runs.
    pub fn new(mut seen: Vec<Seen>) -> Arc<Shells> {
        // Nobody looked since, and the machine may have been started again. So a number of a
        // session says nothing now, only the processes that were known themselves.
        seen.retain(|s| s.shell.process.is_there() || s.left.iter().any(Process::is_there));
        let state = State { seen, changed: true, ..State::default() };
        let shells = Arc::new(Shells { state: Mutex::new(state), more: Condvar::new() });
        shells.look();
        shells
    }

    fn lock(&self) -> MutexGuard<'_, State> {
        self.state.lock().unwrap_or_else(|e| e.into_inner())
    }

    /// Claude Code is about to start a command.
    pub fn expect(self: &Arc<Self>, claude: i32, session: &str, call: &str, text: &str) {
        if like_macos() {
            return;
        }
        let mut state = self.lock();
        state.expected.push(Expected {
            claude,
            session: session.into(),
            call: call.into(),
            text: text.into(),
            since: Instant::now(),
        });
        // Not left to the thread, which may take a while to come to it on a busy machine.
        state.close_gates(claude);
        drop(state);
        self.look();
    }

    /// Whether the next shell of this Claude Code will wait to be seen.
    pub fn is_prepared(&self, claude: i32) -> bool {
        self.lock().first.contains_key(&claude)
    }

    /// It has ended, or never came to run.
    pub fn over(&self, call: &str) {
        self.lock().expected.retain(|e| e.call != call);
    }

    pub fn of(&self, session: &str) -> Vec<Seen> {
        self.lock().seen.iter().filter(|s| s.session == session).cloned().collect()
    }

    /// The one that has started one of these processes.
    pub fn around(&self, inside: &[Process]) -> Option<Seen> {
        self.lock().seen.iter().find(|s| s.has(inside)).cloned()
    }

    /// What can be said of a shell when the commands that it may have run are known for the last
    /// time.
    pub fn belongs(&self, shell: &Process, agent: Option<String>) {
        let mut state = self.lock();
        if let Some(seen) = state.seen.iter_mut().find(|s| s.shell.process == *shell)
            && !seen.doubtful
        {
            (seen.doubtful, seen.agent) = (agent.is_none(), agent);
            state.changed = true;
        }
    }

    /// Finds out what of them still runs, for the next daemon.
    pub fn last_look(&self) {
        let (mut state, mut all) = (self.lock(), None);
        state.seen.retain_mut(|s| s.lives(&mut all));
        state.changed = true;
    }

    /// All of them, if that has changed since the last time.
    pub fn unsaved(&self) -> Option<Vec<Seen>> {
        let mut state = self.lock();
        std::mem::take(&mut state.changed).then(|| state.seen.clone())
    }

    /// Has a thread look as long as there is something to look for.
    fn look(self: &Arc<Self>) {
        let mut state = self.lock();
        let idle = state.expected.is_empty() && state.seen.is_empty();
        if !idle && !std::mem::replace(&mut state.looking, true) {
            let shells = self.clone();
            std::thread::spawn(move || shells.watch());
        }
        self.more.notify_all();
    }

    fn watch(&self) {
        // Children that were no shells so far, since when they are known, and whether that is final,
        // as with servers of tools. Time alone doesn't make it final: on a busy machine this thread
        // may come back only after a while, and what was a copy of Claude Code is a shell by then.
        let mut others: BTreeMap<i32, (Instant, bool)> = BTreeMap::new();
        let mut begun: BTreeMap<i32, Instant> = BTreeMap::new();
        let mut checked = Instant::now();
        loop {
            let (claudes, known, wanted) = {
                let mut state = self.lock();
                state.expected.retain(|e| e.since.elapsed() < AT_MOST);
                if state.expected.is_empty() && state.seen.is_empty() {
                    state.gates.clear();
                    state.looking = false;
                    return;
                }
                let claudes = state.expected.iter().map(|e| e.claude).collect::<BTreeSet<_>>();
                // The folder is looked at only once for each shell.
                let known_file = |claude: &&i32| state.first.contains_key(claude);
                let again: Vec<i32> = claudes.iter().filter(known_file).copied().collect();
                again.into_iter().for_each(|claude| state.close_gates(claude));
                // Who waits there now is among the children that are looked at next.
                let wanted = state.gates.iter().filter(|(_, gate)| gate.is_wanted());
                let wanted: Vec<_> = wanted.map(|(key, _)| key.clone()).collect();
                let known = state.seen.iter().map(|s| s.shell.process.pid).collect::<BTreeSet<_>>();
                (claudes, known, wanted)
            };
            // Without the lock: nobody waits for this.
            for claude in claudes {
                let now = children(claude);
                let is_new = |pid: &&i32| {
                    !others.get(*pid).is_some_and(|(_, is_final)| *is_final)
                        && !known.contains(*pid)
                };
                let new: Vec<i32> = now.iter().filter(is_new).copied().collect();
                // A moment after its start it is still a copy of Claude Code.
                let own = if new.is_empty() { String::new() } else { line(claude) };
                for pid in new {
                    let found = given(pid);
                    let is_itself = found.as_ref().is_some_and(|g| g.line != own);
                    let shell = found.filter(|g| g.is_shell() && is_itself);
                    if shell.is_some_and(|shell| self.add(claude, shell)) {
                        begun.insert(pid, Instant::now());
                    } else {
                        let (since, is_final) =
                            others.entry(pid).or_insert((Instant::now(), false));
                        *is_final = is_itself && since.elapsed() > YOUNG;
                    }
                }
            }
            self.lock().gates.retain(|key, _| !wanted.contains(key));
            others.retain(|pid, (t, _)| t.elapsed() < YOUNG || stat(*pid).is_some());
            begun.retain(|_, t| t.elapsed() < YOUNG);
            let mut state = self.lock();
            let mut young = false;
            state.changed |= !begun.is_empty();
            for seen in state.seen.iter_mut().filter(|s| begun.contains_key(&s.shell.process.pid)) {
                young |= seen.shell.process.is_there();
                seen.follow();
            }
            if checked.elapsed() > Duration::from_secs(1) {
                checked = Instant::now();
                let mut all = None;
                let before = state.seen.len();
                state.seen.retain_mut(|s| s.lives(&mut all));
                state.changed |= before != state.seen.len() || all.is_some();
            }
            let State { gates, expected, .. } = &mut *state;
            gates.retain(|(claude, _), _| expected.iter().any(|e| e.claude == *claude));
            let age = state.expected.iter().map(|e| e.since.elapsed()).min();
            let wait = match age {
                _ if young => Duration::from_micros(300),
                Some(age) if age < Duration::from_millis(500) => Duration::from_micros(300),
                Some(age) if age < Duration::from_secs(5) => Duration::from_millis(1),
                Some(_) => Duration::from_millis(4),
                None => Duration::from_secs(1),
            };
            drop(self.more.wait_timeout(state, wait));
        }
    }

    fn add(&self, claude: i32, shell: Given) -> bool {
        let mut state = self.lock();
        // After `/clear` there may be some of an earlier session.
        let Some(session) = shell.session.clone() else { return false };
        if !state.expected.iter().any(|e| e.session == session) {
            return false;
        }
        // Another session may begin with another file, and we would wait at the wrong one.
        if let Some(path) = first_file(&shell.line) {
            state.first.insert(claude, path.into());
        }
        let of = |e: &Expected| shell::is_given(&shell.line, &e.text);
        if let Some(i) = state.expected.iter().position(of) {
            state.expected.remove(i);
        }
        // A number that was free again.
        state.seen.retain(|s| s.shell.process.pid != shell.process.pid);
        state.seen.push(Seen::new(session, shell));
        state.changed = true;
        true
    }
}
