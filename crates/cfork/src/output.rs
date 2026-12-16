//! Runs a command and reads along in what it writes. In a terminal the command must not notice,
//! so there it writes to a second terminal, from which everything is copied to the real one. Its
//! input is still the real terminal, and it stays in the session and the process group that it
//! would be in, so keys, Ctrl-C, Ctrl-Z and `fg` need nothing done here.

use crate::dev::clean;
use anyhow::Result;
use rustix::process::{Signal, getpgid, getpgrp, getppid, kill_process_group};
use rustix::termios::{Winsize, tcgetpgrp, tcgetwinsize, tcsetwinsize};
use std::collections::VecDeque;
use std::fs::File;
use std::io::{self, ErrorKind, IsTerminal, Read, Write};
use std::mem::MaybeUninit;
use std::os::fd::{AsFd, AsRawFd, BorrowedFd, OwnedFd, RawFd};
use std::process::{Command, ExitStatus, Stdio};
use std::sync::atomic::{AtomicBool, AtomicI32, AtomicU64, Ordering::Relaxed};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

/// How many lines are kept, and how long one may be.
const LINES: usize = 10_000;
const LENGTH: usize = 4000;
/// How often sizes and settings of terminals are compared.
const TICK: Duration = Duration::from_millis(50);

/// Runs a command with this process's input and output. Also returns the last lines it wrote,
/// without colours, the oldest first. What overwrites a line of a progress bar is a line, too. If
/// there is no terminal to be had, the command writes to the real one itself, and there are none.
/// So does a shell that somebody types in: it needs the real one to have jobs.
pub fn run(command: &mut Command) -> Result<(ExitStatus, Vec<String>)> {
    if io::stdin().is_terminal() && io::stderr().is_terminal() && is_shell(command) {
        return Ok((command.status()?, vec![]));
    }
    let same = match (rustix::fs::fstat(io::stdout()), rustix::fs::fstat(io::stderr())) {
        (Ok(a), Ok(b)) => (a.st_dev, a.st_ino) == (b.st_dev, b.st_ino),
        _ => false,
    };
    // In one, so that both stay in order.
    let ways = || -> io::Result<_> {
        let (out, end) = Way::to(io::stdout().as_fd())?;
        Ok(if same {
            let twin = end.try_clone()?;
            (vec![out], end, twin)
        } else {
            let (err, other) = Way::to(io::stderr().as_fd())?;
            (vec![out, err], end, other)
        })
    };
    let Ok((ways, out, err)) = ways() else { return Ok((command.status()?, vec![])) };
    let terminals: Vec<_> = ways.iter().filter_map(|w| w.terminal.clone()).collect();
    size_at_once(&terminals);
    let signals = (!terminals.is_empty()).then(Signals::catch);
    let mut child = command.stdout(out).stderr(err).spawn()?;
    // Or its ends stay open here.
    command.stdout(Stdio::null()).stderr(Stdio::null());

    let seen = Arc::new(Seen::default());
    let copy = |way: Way| {
        let seen = seen.clone();
        std::thread::spawn(move || way.copy(&seen))
    };
    let copies: Vec<_> = ways.into_iter().map(copy).collect();
    let ended = Arc::new(AtomicBool::new(false));
    let watch = signals.is_some().then(|| {
        let (terminals, seen, ended) = (terminals.clone(), seen.clone(), ended.clone());
        std::thread::spawn(move || watch(&terminals, &seen, &ended))
    });
    let status = child.wait()?;
    size_at_once(&[]);
    for t in &terminals {
        t.close();
    }
    // Something it left running may keep them open for ever.
    let (end, mut last) = (Instant::now() + Duration::from_secs(5), (0, Instant::now()));
    while !copies.iter().all(|c| c.is_finished()) && Instant::now() < end {
        let now = seen.bytes.load(Relaxed);
        if now != last.0 {
            last = (now, Instant::now());
        } else if last.1.elapsed() > Duration::from_millis(300) {
            break;
        }
        std::thread::sleep(Duration::from_millis(5));
    }
    ended.store(true, Relaxed);
    if let Some(watch) = watch {
        watch.thread().unpark();
        let _ = watch.join();
    }
    for t in &terminals {
        t.restore();
    }
    drop(signals);
    // Ctrl-C ends this process as well, only not before the command has cleaned up.
    for signal in [libc::SIGINT, libc::SIGQUIT, libc::SIGTERM, libc::SIGTSTP] {
        if caught(signal) {
            raise(signal);
        }
    }
    let lines = std::mem::take(&mut *seen.lines.lock().expect("no panic"));
    Ok((status, lines.iter().flat_map(|l| on_screen(l)).collect()))
}

/// Whether it is only a shell, with nothing for it to do: `bash`, `sh -c "zsh -l"`.
fn is_shell(command: &Command) -> bool {
    let mut words: Vec<&str> = vec![command.get_program().to_str().unwrap_or_default()];
    words.extend(command.get_args().map(|a| a.to_str().unwrap_or_default()));
    if let ["sh", "-c", line] = words[..] {
        words = line.split_whitespace().collect();
    }
    let name = words.first().map_or("", |w| w.rsplit('/').next().unwrap_or_default());
    matches!(name, "sh" | "bash" | "zsh" | "fish" | "dash" | "ksh" | "$SHELL" | "\"$SHELL\"")
        && words[1..].iter().all(|w| w.starts_with('-') && !(w.ends_with('c') && *w != "--norc"))
}

// ---- copying ----

#[derive(Default)]
struct Seen {
    bytes: AtomicU64,
    /// As they were written.
    lines: Mutex<VecDeque<Vec<u8>>>,
}

/// From what the command writes to, to where it would have written.
struct Way {
    from: File,
    to: File,
    terminal: Option<Arc<Terminal>>,
}

impl Way {
    /// Also returns the end for the command.
    fn to(to: BorrowedFd) -> io::Result<(Way, OwnedFd)> {
        let real = File::from(to.try_clone_to_owned()?);
        if !to.is_terminal() {
            let (from, end) = io::pipe()?;
            let from = File::from(OwnedFd::from(from));
            return Ok((Way { from, to: real, terminal: None }, end.into()));
        }
        let (from, end) = open()?;
        let terminal = Terminal::new(real.try_clone()?, from.try_clone()?, end.try_clone()?)?;
        Ok((Way { from, to: real, terminal: Some(Arc::new(terminal)) }, end))
    }

    fn copy(mut self, seen: &Seen) {
        let (mut buf, mut lines) = (vec![0; 1 << 16], Lines::default());
        loop {
            let n = match self.from.read(&mut buf) {
                Err(e) if e.kind() == ErrorKind::Interrupted => continue,
                // A terminal that nobody writes to any more is an error in Linux.
                Ok(0) | Err(_) => break,
                Ok(n) => n,
            };
            // Whoever hides what is typed does so before asking for it.
            if let Some(t) = &self.terminal {
                t.keep_up();
            }
            // Whoever reads it has gone. Then the command is to notice, as it would have.
            if !write(&mut self.to, &buf[..n]) {
                if let Some(t) = &self.terminal {
                    t.now.lock().expect("no panic").keys = None;
                }
                return;
            }
            seen.bytes.fetch_add(n as u64, Relaxed);
            lines.add(&buf[..n], &mut seen.lines.lock().expect("no panic"));
        }
        lines.end(&mut seen.lines.lock().expect("no panic"));
    }
}

fn write(to: &mut File, mut bytes: &[u8]) -> bool {
    while !bytes.is_empty() {
        match to.write(bytes) {
            Ok(0) => return false,
            Ok(n) => bytes = &bytes[n..],
            Err(e) if e.kind() == ErrorKind::Interrupted => {}
            // Set by the command for its input, which is the same open terminal.
            Err(e) if e.kind() == ErrorKind::WouldBlock => {
                std::thread::sleep(Duration::from_millis(1));
            }
            Err(_) => return false,
        }
    }
    true
}

#[derive(Default)]
struct Lines {
    line: Vec<u8>,
    /// Whether the last one ended without `\n`, which then is not an empty one.
    cut: bool,
}

impl Lines {
    fn add(&mut self, mut bytes: &[u8], to: &mut VecDeque<Vec<u8>>) {
        // Progress bars go back to the start of the line, spinners by one.
        while let Some(n) = memchr::memchr3(b'\n', b'\r', b'\x08', bytes) {
            self.part(&bytes[..n]);
            if !self.line.is_empty() {
                self.end(to);
                self.cut = bytes[n] != b'\n';
            } else if bytes[n] == b'\n' && !std::mem::take(&mut self.cut) {
                keep(vec![], to);
            }
            bytes = &bytes[n + 1..];
        }
        self.part(bytes);
    }

    /// No more than shows that it is too long.
    fn part(&mut self, bytes: &[u8]) {
        let room = (LENGTH + 1).saturating_sub(self.line.len());
        self.line.extend_from_slice(&bytes[..bytes.len().min(room)]);
    }

    fn end(&mut self, to: &mut VecDeque<Vec<u8>>) {
        let line = std::mem::take(&mut self.line);
        if !line.is_empty() && line.len() <= LENGTH {
            keep(line, to);
        }
    }
}

fn keep(line: Vec<u8>, to: &mut VecDeque<Vec<u8>>) {
    if to.len() == LINES {
        to.pop_front();
    }
    to.push_back(line);
}

/// The text in a line, in several if the cursor goes somewhere else in between.
fn on_screen(line: &[u8]) -> Vec<String> {
    let (mut parts, mut start, mut at) = (vec![], 0, 0);
    while let Some(n) = memchr::memchr(b'\x1b', &line[at..]) {
        let escape = at + n;
        at = escape + 1;
        if line.get(at) != Some(&b'[') {
            continue;
        }
        at += 1;
        let Some(n) = line[at..].iter().position(|b| (b'@'..=b'~').contains(b)) else { break };
        at += n + 1;
        if b"ABEFGHdf".contains(&line[at - 1]) {
            parts.push(&line[start..escape]);
            start = at;
        }
    }
    parts.push(&line[start..]);
    let texts = parts.into_iter().map(|p| {
        // A path may end at a tab.
        let spaced: Vec<u8> = p.iter().map(|&b| if b == b'\t' { b' ' } else { b }).collect();
        clean(&spaced)
    });
    let texts: Vec<String> = texts.collect();
    let alone = texts.len() == 1;
    texts.into_iter().filter(|t| alone || !t.is_empty()).collect()
}

// ---- terminals ----

/// A new terminal: the end to read from, and the one to write to.
fn open() -> io::Result<(File, OwnedFd)> {
    use rustix::fs::{Mode, OFlags};
    use rustix::pty::{OpenptFlags, grantpt, openpt, ptsname, unlockpt};
    let ours = openpt(OpenptFlags::RDWR | OpenptFlags::NOCTTY)?;
    // macOS has no flag for it.
    rustix::io::fcntl_setfd(&ours, rustix::io::FdFlags::CLOEXEC)?;
    grantpt(&ours)?;
    unlockpt(&ours)?;
    let name = ptsname(&ours, vec![])?;
    let flags = OFlags::RDWR | OFlags::NOCTTY | OFlags::CLOEXEC;
    Ok((File::from(ours), rustix::fs::open(name, flags, Mode::empty())?))
}

/// The real terminal, and what is different in the one before it.
struct Terminal {
    real: File,
    /// Its settings before the command, and those that the command found in the other one.
    before: libc::termios,
    first: libc::termios,
    now: Mutex<Now>,
}

struct Now {
    /// The command's end. It is open here until the command has ended, so that what was written
    /// last can be read everywhere.
    end: Option<OwnedFd>,
    size: Option<Winsize>,
    set: libc::termios,
    /// Whether the real one was ever changed here.
    changed: bool,
    keys: Option<Keys>,
}

/// For programs such as `less`, which read keys from where they write to.
struct Keys {
    /// Opened again, so that reading never waits here and still does for everybody else.
    from: File,
    to: File,
    /// Since when there have been some that nobody took.
    left: Option<Instant>,
    /// Whether those passed on were taken.
    wanted: bool,
}

impl Terminal {
    fn new(real: File, ours: File, end: OwnedFd) -> io::Result<Terminal> {
        let before = settings(&real)?;
        let mut set = before;
        // The real one makes "\r\n" of "\n".
        set.c_oflag &= !libc::OPOST;
        apply(&end, &set)?;
        let set = settings(&end)?;
        let size = tcgetwinsize(&real).ok();
        if let Some(size) = size {
            tcsetwinsize(&end, size)?;
        }
        use std::os::unix::fs::OpenOptionsExt;
        let flags = libc::O_NONBLOCK | libc::O_NOCTTY;
        let from = File::options().read(true).custom_flags(flags).open("/dev/tty").ok();
        let keys = from.map(|from| Keys { from, to: ours, left: None, wanted: false });
        let now = Now { end: Some(end), size, set, changed: false, keys };
        Ok(Terminal { real, before, first: set, now: Mutex::new(now) })
    }

    /// Passes on a new size, and settings that the command makes where it writes.
    fn keep_up(&self) {
        let now = &mut *self.now.lock().expect("no panic");
        let Some(end) = &now.end else { return };
        let size = tcgetwinsize(&self.real).ok();
        if let Some(to) = size.filter(|_| size != now.size) {
            now.size = size;
            let _ = tcsetwinsize(end, to);
            // The command may have been told before it was set, see `size_at_once`.
            if let Ok(front) = tcgetpgrp(&self.real) {
                let _ = kill_process_group(front, Signal::WINCH);
            }
        }
        if let Ok(set) = settings(end)
            && !is_same(&set, &now.set)
            && self.is_in_front()
        {
            change(&self.real, &now.set, &set);
            (now.set, now.changed) = (set, true);
        }
    }

    /// Gives the command keys that lie there, if it asks for single keys where it writes and
    /// doesn't take them from the real terminal. Returns whether it is that kind of program.
    fn pass_keys(&self) -> bool {
        let now = &mut *self.now.lock().expect("no panic");
        let (Some(end), Some(keys)) = (&now.end, &mut now.keys) else { return false };
        let is_single = |set: &libc::termios| set.c_lflag & libc::ICANON == 0;
        if is_single(&self.first) || !is_single(&now.set) {
            (keys.left, keys.wanted) = (None, false);
            return false;
        }
        let waiting = |fd: BorrowedFd| rustix::io::ioctl_fionread(fd).unwrap_or(0);
        // If nobody takes what came before, those are somebody else's.
        if waiting(end.as_fd()) > 0 || waiting(keys.from.as_fd()) == 0 {
            keys.left = None;
            return keys.wanted;
        }
        let left = *keys.left.get_or_insert_with(Instant::now);
        // Reading from the background would stop this process.
        let in_front = tcgetpgrp(&keys.from) == Ok(getpgrp());
        // A program of the other kind may be busy for a while. Its keys would be lost.
        if in_front && (keys.wanted || left.elapsed() >= 10 * TICK) {
            let mut buf = [0; 256];
            if let Ok(n @ 1..) = keys.from.read(&mut buf) {
                write(&mut keys.to, &buf[..n]);
                (keys.left, keys.wanted) = (None, true);
            }
        }
        keys.wanted
    }

    /// In the background, the shell has the terminal. Another group in front may be one that the
    /// command made.
    fn is_in_front(&self) -> bool {
        let Ok(front) = tcgetpgrp(&self.real) else { return true };
        let shell = getppid().and_then(|p| getpgid(Some(p)).ok());
        front == getpgrp() || shell != Some(front)
    }

    fn close(&self) {
        self.keep_up();
        let now = &mut *self.now.lock().expect("no panic");
        (now.end, now.keys) = (None, None);
    }

    /// What was set here, the command may not have been able to take back. Or a shell in it took it
    /// for how the terminal was.
    fn restore(&self) {
        let now = &mut *self.now.lock().expect("no panic");
        if now.changed && self.is_in_front() {
            let _ = apply(&self.real, &self.before);
            now.changed = false;
        }
    }
}

fn settings(of: &impl AsRawFd) -> io::Result<libc::termios> {
    let mut set = MaybeUninit::uninit();
    // SAFETY: it is filled if the call succeeds.
    match unsafe { libc::tcgetattr(of.as_raw_fd(), set.as_mut_ptr()) } {
        0 => Ok(unsafe { set.assume_init() }),
        _ => Err(io::Error::last_os_error()),
    }
}

fn apply(to: &impl AsRawFd, set: &libc::termios) -> io::Result<()> {
    // SAFETY: plain values, and the signal mask is that of this thread and put back. Without it,
    // a command that has put a group of its own in front would be stopped.
    unsafe {
        let (mut block, mut old) = (MaybeUninit::uninit(), MaybeUninit::uninit());
        libc::sigemptyset(block.as_mut_ptr());
        libc::sigaddset(block.as_mut_ptr(), libc::SIGTTOU);
        libc::pthread_sigmask(libc::SIG_BLOCK, block.as_ptr(), old.as_mut_ptr());
        let done = libc::tcsetattr(to.as_raw_fd(), libc::TCSANOW, set);
        let error = io::Error::last_os_error();
        libc::pthread_sigmask(libc::SIG_SETMASK, old.as_ptr(), std::ptr::null_mut());
        if done == 0 { Ok(()) } else { Err(error) }
    }
}

fn is_same(a: &libc::termios, b: &libc::termios) -> bool {
    let flags = |t: &libc::termios| (t.c_iflag, t.c_oflag, t.c_cflag, t.c_lflag);
    flags(a) == flags(b) && a.c_cc == b.c_cc
}

/// Changes only what is different, as the rest may have been set through the input.
fn change(real: &File, from: &libc::termios, to: &libc::termios) {
    let Ok(mut set) = settings(real) else { return };
    type Flags = libc::tcflag_t;
    let flag = |old: Flags, from: Flags, to: Flags| (old & !(from ^ to)) | (to & (from ^ to));
    set.c_iflag = flag(set.c_iflag, from.c_iflag, to.c_iflag);
    set.c_oflag = flag(set.c_oflag, from.c_oflag, to.c_oflag);
    set.c_cflag = flag(set.c_cflag, from.c_cflag, to.c_cflag);
    set.c_lflag = flag(set.c_lflag, from.c_lflag, to.c_lflag);
    for ((set, from), to) in set.c_cc.iter_mut().zip(from.c_cc).zip(to.c_cc) {
        if from != to {
            *set = to;
        }
    }
    let _ = apply(real, &set);
}

// ---- signals ----

static CAUGHT: AtomicU64 = AtomicU64::new(0);
/// The real terminal and the command's, if there is one for its output and for its errors.
static SIZES: [[AtomicI32; 2]; 2] = [const { [const { AtomicI32::new(-1) }; 2] }; 2];

extern "C" fn catch(signal: libc::c_int) {
    CAUGHT.fetch_or(1 << signal, Relaxed);
    if signal != libc::SIGWINCH {
        return;
    }
    for [real, end] in &SIZES {
        let (real, end) = (real.load(Relaxed), end.load(Relaxed));
        if real >= 0 && end >= 0 {
            // SAFETY: both are open as long as they are in there, and a signal handler may do this.
            let [real, end] = [real, end].map(|fd: RawFd| unsafe { BorrowedFd::borrow_raw(fd) });
            let _ = tcgetwinsize(real).and_then(|size| tcsetwinsize(end, size));
        }
    }
}

/// A new size is told to the command in the same moment as to this process. Asked for later than in
/// the signal handler, it would be too late.
fn size_at_once(terminals: &[Arc<Terminal>]) {
    for (n, [real, end]) in SIZES.iter().enumerate() {
        let fds = terminals.get(n).and_then(|t| {
            let now = t.now.lock().expect("no panic");
            Some((t.real.as_raw_fd(), now.end.as_ref()?.as_raw_fd()))
        });
        let fds = fds.unwrap_or((-1, -1));
        real.store(fds.0, Relaxed);
        end.store(fds.1, Relaxed);
    }
}

/// Whether one has come since it was last asked.
fn caught(signal: libc::c_int) -> bool {
    let bit = 1 << signal;
    CAUGHT.fetch_and(!bit, Relaxed) & bit != 0
}

/// Those that a terminal sends to everybody in it. The command may still write something then, so
/// this process must not be gone or stopped at once. The old ways are back when it is dropped.
struct Signals(Vec<(libc::c_int, libc::sigaction)>);

impl Signals {
    fn catch() -> Signals {
        CAUGHT.store(0, Relaxed);
        let all = [libc::SIGINT, libc::SIGQUIT, libc::SIGTERM, libc::SIGTSTP, libc::SIGWINCH];
        // Where they are ignored, they have to be for the command as well.
        let old = |&s: &libc::c_int| {
            Some((s, handle(s, None)?)).filter(|(_, old)| old.sa_sigaction != libc::SIG_IGN)
        };
        let old: Vec<_> = all.iter().filter_map(old).collect();
        for &(signal, _) in &old {
            handle(signal, Some(&ours()));
        }
        Signals(old)
    }
}

impl Drop for Signals {
    fn drop(&mut self) {
        for (signal, old) in &self.0 {
            handle(*signal, Some(old));
        }
    }
}

fn ours() -> libc::sigaction {
    // SAFETY: all of it may be zero, which is an empty mask and no flags.
    let mut new: libc::sigaction = unsafe { std::mem::zeroed() };
    new.sa_sigaction = catch as extern "C" fn(libc::c_int) as libc::sighandler_t;
    new.sa_flags = libc::SA_RESTART;
    new
}

/// Returns what was done before.
fn handle(signal: libc::c_int, new: Option<&libc::sigaction>) -> Option<libc::sigaction> {
    let mut old = MaybeUninit::uninit();
    let new = new.map_or(std::ptr::null(), std::ptr::from_ref);
    // SAFETY: `catch` only does what a signal handler may, and `old` is filled if the call succeeds.
    unsafe { (libc::sigaction(signal, new, old.as_mut_ptr()) == 0).then(|| old.assume_init()) }
}

/// What the signal does to a process that doesn't catch it. Not with SIGSTOP for Ctrl-Z: without a
/// shell that could continue it, it must not stop.
fn raise(signal: libc::c_int) {
    // SAFETY: as in `ours`. Zero is the default.
    let old = handle(signal, Some(&unsafe { std::mem::zeroed() }));
    unsafe { libc::raise(signal) };
    if let Some(old) = old {
        handle(signal, Some(&old));
    }
}

/// While the command runs. Ctrl-Z stops this process when the command has nothing more to say: a
/// program that uses the whole screen clears it first.
fn watch(terminals: &[Arc<Terminal>], seen: &Seen, ended: &AtomicBool) {
    let mut waiting: Option<(libc::c_int, Instant)> = None;
    let (mut last, mut tick) = ((0, Instant::now()), TICK);
    while !ended.load(Relaxed) {
        std::thread::park_timeout(tick);
        let mut wanted = false;
        for t in terminals {
            t.keep_up();
            wanted |= t.pass_keys();
        }
        tick = if wanted { TICK / 5 } else { TICK };
        let bytes = seen.bytes.load(Relaxed);
        if bytes != last.0 {
            last = (bytes, Instant::now());
        }
        if let Some((signal, since)) = waiting {
            let quiet = last.1.max(since).elapsed() >= TICK;
            if quiet || since.elapsed() > Duration::from_secs(1) {
                waiting = None;
                if signal == libc::SIGTERM {
                    terminals.iter().for_each(|t| t.restore());
                }
                raise(signal);
            }
        } else {
            let come = [libc::SIGTERM, libc::SIGTSTP].into_iter().find(|&s| caught(s));
            waiting = come.map(|s| (s, Instant::now()));
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_shell_to_type_in() {
        let is = |line: &str| is_shell(Command::new("sh").args(["-c", line]));
        assert!(is("bash") && is("/bin/zsh -l") && is("$SHELL") && is("bash --norc -i"));
        assert!(
            !is("bash test.sh") && !is("bash -c true") && !is("sh -ec true") && !is("npm test")
        );
        assert!(!is("") && !is("bash -e test.sh") && !is("bash < test.sh"));
        assert!(is_shell(&Command::new("bash")));
        assert!(!is_shell(Command::new("bash").arg("test.sh")));
    }

    #[test]
    fn lines_of_an_output() {
        let lines = |parts: &[&str]| {
            let (mut lines, mut to) = (Lines::default(), VecDeque::new());
            parts.iter().for_each(|p| lines.add(p.as_bytes(), &mut to));
            lines.end(&mut to);
            to.iter().flat_map(|l| on_screen(l)).collect::<Vec<_>>()
        };
        assert_eq!(lines(&["a\r\n\r\nb\n\nc"]), ["a", "", "b", "", "c"]);
        // However it was cut.
        assert_eq!(lines(&["a\r", "\nb\x1b", "[1", "mc", "\x1b[0m\n"]), ["a", "bc"]);
        assert_eq!(lines(&["1%\r2%\x1b[2K\x1b[1Ga.rs:1\x1b[K: b"]), ["1%", "2%", "a.rs:1: b"]);
        assert_eq!(lines(&["|\x08/\x08done\n"]), ["|", "/", "done"]);
        let link = "\x1b]8;;file:///a\x1b\\a.rs:1\x1b]8;;\x07\x1b(B!\tb\n";
        assert_eq!(lines(&[link]), ["a.rs:1! b"]);
        // Too long for a message, and not kept in memory.
        assert_eq!(lines(&["x".repeat(LENGTH).as_str(), "xx", "x\ny\n"]), ["y"]);
        let many: String = (0..LINES + 5).map(|n| format!("{n}\n")).collect();
        let found = lines(&[many.as_str()]);
        assert_eq!((found.len(), found[0].as_str()), (LINES, "5"));
    }
}
