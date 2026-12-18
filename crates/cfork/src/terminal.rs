//! The terminal that a command gets while cfork reads along, and the real one.
//!
//! The command has a pseudo-terminal of its own for input, output and jobs, in a session of its
//! own, see `keeper`. The real terminal is not raw as it is under `script` or `tmux`, but has the
//! settings that the command makes in its own. So the real one edits lines, shows what is typed
//! and turns Ctrl-C into a signal, what is typed stays in it until the command wants it, and
//! whatever happens to cfork, it is in no other state than the command wanted.

use crate::reading;
use crate::system::like_macos;
use rustix::process::{Pid, Signal, getpgrp, kill_process_group};
use rustix::termios::{Winsize, tcgetpgrp, tcgetwinsize, tcsetwinsize};
use std::cell::UnsafeCell;
use std::collections::VecDeque;
use std::fs::File;
use std::io::{self, Read, Write};
use std::mem::MaybeUninit;
use std::os::fd::{AsRawFd, BorrowedFd, OwnedFd, RawFd};
use std::os::unix::ffi::OsStrExt;
use std::os::unix::fs::{MetadataExt, OpenOptionsExt};
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, AtomicI32, AtomicU64, Ordering::SeqCst};
use std::time::{Duration, Instant};

/// How often settings and sizes are compared without any output.
pub const TICK: Duration = Duration::from_millis(50);
/// How soon to look again whether somebody wants what was typed, and how much later at most.
const SOON: Duration = Duration::from_millis(1);
const LATER: Duration = Duration::from_millis(200);
/// How many single keys are passed on at once. macOS takes about a thousand until some are read.
const KEYS: usize = 512;

/// A new terminal: the end to read from, and the one for a program.
pub fn open() -> io::Result<(File, OwnedFd, PathBuf)> {
    use rustix::fs::{Mode, OFlags};
    use rustix::pty::{OpenptFlags, grantpt, openpt, ptsname, unlockpt};
    let ours = openpt(OpenptFlags::RDWR | OpenptFlags::NOCTTY)?;
    // macOS has no flag for it.
    rustix::io::fcntl_setfd(&ours, rustix::io::FdFlags::CLOEXEC)?;
    grantpt(&ours)?;
    unlockpt(&ours)?;
    let name = ptsname(&ours, vec![])?;
    let flags = OFlags::RDWR | OFlags::NOCTTY | OFlags::CLOEXEC;
    let end = rustix::fs::open(&name, flags, Mode::empty())?;
    let path = PathBuf::from(std::ffi::OsStr::from_bytes(name.as_bytes()));
    Ok((File::from(ours), end, path))
}

/// Also if one of them was opened as `/dev/tty`: only of the own one can it be asked who is in
/// front.
pub fn is_same_terminal(a: BorrowedFd, b: BorrowedFd) -> bool {
    let device = |fd| rustix::fs::fstat(fd).map(|s| s.st_rdev).ok();
    device(a) == device(b) || (tcgetpgrp(a).is_ok() && tcgetpgrp(b).is_ok())
}

pub struct Terminal {
    real: File,
    /// Opened again if possible, so that reading never waits here and still does for others.
    keys: File,
    /// Whether the window was closed. cfork may still be there after that, see nohup.
    gone: bool,
    /// Our end of the command's, and the command's.
    ours: File,
    end: Option<OwnedFd>,
    pub path: PathBuf,
    device: u64,
    /// The settings of the real one without the command.
    before: libc::termios,
    /// Those that the command's was given, and what it has now.
    given: libc::termios,
    inner: libc::termios,
    /// Those that the real one has for that.
    outer: libc::termios,
    /// Whether only the command's makes "\r\n" of "\n" for now, see `flood`.
    flooded: bool,
    shared: &'static Shared,
    size: Option<Winsize>,
    front: bool,
    /// When to look next whether somebody wants what was typed, if nobody did the last time.
    look: Option<Instant>,
    step: Duration,
    reader: Option<PathBuf>,
    echo: Echo,
}

impl Terminal {
    /// For a command that would otherwise have this one. Also returns our end to read from.
    pub fn new(real: BorrowedFd) -> io::Result<(Terminal, File)> {
        let (ours, end, path) = open()?;
        let real = File::from(real.try_clone_to_owned()?);
        let before = settings(&real)?;
        apply(&end, &before)?;
        let size = tcgetwinsize(&real).ok();
        if let Some(size) = size {
            tcsetwinsize(&end, size)?;
        }
        // Says when the command discards what was typed, with a byte in front of everything read.
        packets(&ours)?;
        let keys = again(&real).map_or_else(|| real.try_clone(), Ok)?;
        let device = rustix::fs::fstat(&end)?.st_rdev as u64;
        let t = Terminal {
            front: is_in_front(&real),
            given: settings(&end)?,
            inner: settings(&end)?,
            outer: before,
            flooded: false,
            shared: Shared::new()?,
            ours: ours.try_clone()?,
            end: Some(end),
            look: None,
            step: SOON,
            reader: None,
            echo: Echo::default(),
            real,
            keys,
            gone: false,
            path,
            device,
            before,
            size,
        };
        Ok((t, ours))
    }

    pub fn real(&self) -> &File {
        &self.real
    }

    pub fn shared(&self) -> &'static Shared {
        self.shared
    }

    pub fn end(&self) -> &OwnedFd {
        self.end.as_ref().expect("open until the command has ended")
    }

    pub fn is_front(&self) -> bool {
        self.front
    }

    /// Whether this changed since it was last asked: a shell's `fg` says nothing to somebody who
    /// was running already.
    pub fn front_changed(&mut self) -> bool {
        let was = std::mem::replace(&mut self.front, is_in_front(&self.real));
        FRONT.store(self.front, SeqCst);
        was != self.front
    }

    /// Gives the real terminal a setting that the command has made in its own, and the command's
    /// the size of the real one.
    pub fn keep_up(&mut self) {
        let Some(end) = &self.end else { return };
        let size = tcgetwinsize(&self.real).ok();
        if let Some(to) = size.filter(|_| size != self.size) {
            self.size = size;
            // This also tells the command.
            let _ = tcsetwinsize(end, to);
        }
        let Ok(inner) = settings(end) else { return };
        if self.front && !is_same(&inner, &self.inner) {
            self.make(inner, self.flooded);
        }
    }

    fn make(&mut self, inner: libc::termios, flooded: bool) {
        let (from, to) = (for_real(&self.inner, self.flooded), for_real(&inner, flooded));
        (self.inner, self.flooded) = (inner, flooded);
        if !is_same(&from, &to)
            && let Ok(real) = settings(&self.real)
        {
            self.set(&changed(&real, &from, &to));
        }
    }

    /// While very much is written, the real one takes it as it comes: that both look at every
    /// line takes longer than all the rest. Ends as soon as there is a pause, since until then
    /// the real one makes no "\r\n" for anybody else either.
    pub fn flood(&mut self, flooded: bool) {
        if flooded != self.flooded && self.front && self.end.is_some() {
            self.make(self.inner, flooded);
        }
    }

    pub fn is_flooded(&self) -> bool {
        self.flooded
    }

    /// Before what the command wrote is written to the real one, and after it. Whoever hides what
    /// is typed does so before asking for it. But what was written without a translation of "\n"
    /// must not get one.
    pub fn keep_up_before(&mut self) -> bool {
        let later = self.end.as_ref().and_then(|e| settings(e).ok()).is_some_and(|now| {
            self.inner.c_oflag & libc::OPOST == 0 && now.c_oflag & libc::OPOST != 0
        });
        if !later {
            self.keep_up();
        }
        later
    }

    fn set(&mut self, to: &libc::termios) {
        self.shared.announce([self.before, self.outer, *to]);
        let _ = apply(&self.real, to);
        self.outer = *to;
    }

    fn is_changed(&self) -> bool {
        !is_same(&self.outer, &self.before)
    }

    /// For somebody else, while this process is stopped or when it ends.
    pub fn give_back(&mut self) {
        if self.front && self.is_changed() {
            let _ = apply(&self.real, &self.before);
            (self.outer, self.flooded) = (self.before, false);
        }
        self.shared.announced.store(false, SeqCst);
    }

    /// After that, or when this process has come to the front. What the real one had while it was
    /// in the background was a shell's business. A command that has changed nothing gets what is
    /// set now, as it would without cfork, and one that has keeps its changes.
    pub fn take_again(&mut self) {
        self.front_changed();
        if self.front
            && let Some(end) = &self.end
            && let (Ok(real), Ok(inner)) = (settings(&self.real), settings(end))
        {
            // Stopped and continued by somebody who left the settings as they were.
            if self.is_changed() && is_same(&real, &self.outer) {
                return self.keep_up();
            }
            (self.before, self.outer) = (real, real);
            if is_same(&inner, &self.given) && apply(end, &real).is_ok() {
                self.given = settings(end).unwrap_or(real);
            }
            (self.inner, self.flooded) = (self.given, false);
        }
        self.keep_up();
    }

    /// Takes out what the command's terminal repeats of a line that the real one has shown already.
    pub fn without_echo(&mut self, bytes: &mut Vec<u8>) {
        self.echo.take_out(bytes);
    }

    /// The command no longer wants what was typed so far, see TCSAFLUSH.
    pub fn discard(&self) {
        if self.front {
            // SAFETY: a system call with plain values.
            unsafe { libc::tcflush(self.real.as_raw_fd(), libc::TCIFLUSH) };
        }
    }

    /// What to wait for if something typed is of interest now.
    pub fn keys(&self) -> Option<RawFd> {
        let of_interest = self.front && !self.gone && self.look.is_none() && self.end.is_some();
        of_interest.then(|| self.keys.as_raw_fd())
    }

    pub fn patience(&self) -> Duration {
        self.look.map_or(TICK, |at| TICK.min(at.saturating_duration_since(Instant::now())))
    }

    fn look_again(&mut self, at_most: Duration) {
        self.look = Some(Instant::now() + self.step);
        self.step = (self.step * 2).min(at_most);
    }

    /// Whether something was typed and the command wants it. Otherwise it stays where it is, for
    /// whoever reads the real terminal next. Before it is passed on, all has to be read that the
    /// command did before it wanted it: it may have discarded what was typed until then.
    pub fn wants_keys(&mut self) -> bool {
        let Some(end) = &self.end else { return false };
        if !self.front || self.gone || self.look.is_some_and(|at| at > Instant::now()) {
            return false;
        }
        self.look = None;
        let state = state(&self.keys);
        self.gone = state & libc::POLLHUP != 0;
        if self.gone || state & libc::POLLIN == 0 {
            self.step = SOON;
            return false;
        }
        // What came before has not been read yet. This way, nothing here ever waits for that.
        if rustix::io::ioctl_fionread(end).unwrap_or(0) > 0 {
            self.look_again(TICK / 2);
            return false;
        }
        // Who changes the settings does it to read.
        if self.inner.c_lflag & libc::ICANON != 0 && is_same(&self.inner, &self.given) {
            // `cfork check .. | less`
            let others = settings(&self.real).is_ok_and(|now| !is_same(&now, &self.outer));
            let front = tcgetpgrp(&self.ours).map_or(0, |p| p.as_raw_nonzero().get());
            if others || !reading::is_wanted(front, self.device, &mut self.reader) {
                self.look_again(LATER);
                return false;
            }
        }
        true
    }

    pub fn pass_keys(&mut self) {
        self.keep_up();
        if state(&self.keys) & libc::POLLIN == 0 {
            return;
        }
        let in_lines = self.inner.c_lflag & libc::ICANON != 0;
        let mut buf = [0; 4096];
        let Ok(n) = self.keys.read(&mut buf[..if in_lines { 4096 } else { KEYS }]) else {
            return self.look_again(LATER);
        };
        self.step = SOON;
        let mut bytes = buf[..n].to_vec();
        if in_lines {
            let (quoted, echo) = line(&buf[..n], &self.inner);
            bytes = quoted;
            if self.inner.c_lflag & libc::ECHO != 0 {
                self.echo.lines.push_back(echo);
            }
        }
        TYPED.store(!bytes.is_empty(), SeqCst);
        let _ = write(&mut self.ours, &bytes);
    }

    /// The command has ended. What it never read goes back, where that is possible: Linux forbids
    /// it since 6.2 in most distributions, but there only those get something who ask for it.
    pub fn close(&mut self) {
        self.keep_up();
        self.give_back();
        let Some(end) = self.end.take() else { return };
        let left = rustix::io::ioctl_fionread(&end).unwrap_or(0);
        if left == 0 && TYPED.load(SeqCst) {
            // It went on after a Ctrl-C and read more. So that wasn't meant to end it.
            caught(libc::SIGINT);
            caught(libc::SIGQUIT);
        }
        let is_forbidden = !like_macos()
            && std::fs::read("/proc/sys/dev/tty/legacy_tiocsti").is_ok_and(|f| f.starts_with(b"0"));
        if left > 0 && self.front && !is_forbidden {
            let _ = self.put_back(&end);
        }
        close(end);
    }

    fn put_back(&self, end: &OwnedFd) -> io::Result<()> {
        // Line by line or not, all that is there.
        let silent = |mut set: libc::termios, lines: bool| {
            set.c_lflag &= !(libc::ECHO | libc::ECHONL);
            if !lines {
                set.c_lflag &= !libc::ICANON;
                (set.c_cc[libc::VMIN], set.c_cc[libc::VTIME]) = (0, 0);
            }
            set
        };
        let before = settings(&self.real)?;
        apply(end, &silent(self.inner, false))?;
        apply(&self.real, &silent(before, false))?;
        let (mut first, mut then) = ([0; 4096], [0; 4096]);
        let n = rustix::io::read(end, &mut first).unwrap_or(0);
        // Or it would come before that.
        let ready = state(&self.keys) & libc::POLLIN != 0;
        let m = if ready { (&self.keys).read(&mut then).unwrap_or(0) } else { 0 };
        apply(&self.real, &silent(before, true))?;
        for byte in first[..n].iter().chain(&then[..m]) {
            // SAFETY: it reads one byte.
            unsafe { libc::ioctl(self.keys.as_raw_fd(), libc::TIOCSTI as _, byte as *const u8) };
        }
        apply(&self.real, &before)
    }
}

/// Also if something went wrong here.
impl Drop for Terminal {
    fn drop(&mut self) {
        self.give_back();
    }
}

/// On macOS, closing the last one waits until all that was written has been read, and that is done
/// in this thread.
fn close(end: OwnedFd) {
    std::thread::spawn(move || drop(end));
}

/// The same terminal, opened for reading without waiting.
fn again(real: &File) -> Option<File> {
    let open = |path: &std::ffi::OsStr| {
        let flags = libc::O_NONBLOCK | libc::O_NOCTTY;
        File::options().read(true).custom_flags(flags).open(path).ok()
    };
    let name = rustix::termios::ttyname(real, vec![]).ok();
    let is_it =
        |f: &File| f.metadata().ok().map(|m| m.rdev()) == real.metadata().ok().map(|m| m.rdev());
    name.and_then(|n| open(std::ffi::OsStr::from_bytes(n.as_bytes())).filter(is_it))
        .or_else(|| open("/dev/tty".as_ref()).filter(|_| tcgetpgrp(real).is_ok()))
}

/// In a terminal that is not this process's own, nobody is in the background.
fn is_in_front(real: &File) -> bool {
    tcgetpgrp(real).map_or(true, |front| front == getpgrp())
}

/// Whether there is something to read, or it has gone.
fn state(fd: &impl AsRawFd) -> libc::c_short {
    let mut one = [libc::pollfd { fd: fd.as_raw_fd(), events: libc::POLLIN, revents: 0 }];
    poll(&mut one, Some(Duration::ZERO));
    one[0].revents
}

/// Waits like `poll`, which on macOS knows no terminals: `select` does, but not that one has gone.
/// Who waits only for that gets `events` of 0 and has to ask again.
#[cfg(target_vendor = "apple")]
pub fn poll(fds: &mut [libc::pollfd], time: Option<Duration>) -> bool {
    let second = Duration::from_secs(1);
    let only_gone = fds.iter().any(|f| f.fd >= 0 && f.events == 0);
    let time = if only_gone { Some(time.map_or(second, |t| t.min(second))) } else { time };
    let mut left =
        time.map(|t| libc::timeval { tv_sec: t.as_secs() as _, tv_usec: t.subsec_micros() as _ });
    let left = left.as_mut().map_or(std::ptr::null_mut(), std::ptr::from_mut);
    let none = std::ptr::null_mut();
    // SAFETY: an empty set, and numbers that fit into it.
    let (n, set) = unsafe {
        let mut set: libc::fd_set = std::mem::zeroed();
        let mut most = -1;
        for f in fds.iter().filter(|f| (0..1024).contains(&f.fd) && f.events != 0) {
            libc::FD_SET(f.fd, &mut set);
            most = most.max(f.fd);
        }
        (libc::select(most + 1, &mut set, none, none, left), set)
    };
    for f in fds.iter_mut() {
        f.revents = if f.fd < 0 {
            0
        } else if f.events == 0 {
            let gone = [libc::EIO, libc::ENXIO, libc::EBADF].map(Some);
            let gone = settings(&f.fd).is_err_and(|e| gone.contains(&e.raw_os_error()));
            if gone { libc::POLLHUP } else { 0 }
        } else if n > 0 && f.fd < 1024 && unsafe { libc::FD_ISSET(f.fd, &set) } {
            libc::POLLIN
        } else {
            0
        };
    }
    fds.iter().any(|f| f.revents != 0)
}

/// Whether something happened. A signal ends it, too.
#[cfg(not(target_vendor = "apple"))]
pub fn poll(fds: &mut [libc::pollfd], time: Option<Duration>) -> bool {
    // Rounded up, or the last part of a millisecond would be spent asking.
    let time = time.map_or(-1, |t| t.as_micros().div_ceil(1000) as libc::c_int);
    // SAFETY: the pointer and the length belong together.
    let n = unsafe { libc::poll(fds.as_mut_ptr(), fds.len() as libc::nfds_t, time) };
    if n < 0 {
        fds.iter_mut().for_each(|f| f.revents = 0);
    }
    n > 0
}

/// Writes all of it, and returns whether that went well.
pub fn write(to: &mut File, mut bytes: &[u8]) -> bool {
    use io::ErrorKind::{Interrupted, WouldBlock};
    while !bytes.is_empty() {
        match to.write(bytes) {
            Ok(0) => return false,
            Ok(n) => bytes = &bytes[n..],
            Err(e) if e.kind() == Interrupted => {}
            // Somebody else who has the same open file wants it like that.
            Err(e) if e.kind() == WouldBlock => std::thread::sleep(SOON),
            Err(_) => return false,
        }
    }
    true
}

// ---- lines ----

/// A line as the real terminal gives it, so that another one takes it as it is. Also returns what
/// that one will repeat of it. An empty one is the end of the input.
fn line(text: &[u8], set: &libc::termios) -> (Vec<u8>, Vec<u8>) {
    let off = if cfg!(target_os = "linux") { 0 } else { 0xff };
    let quote = set.c_cc[libc::VLNEXT];
    let quotes = set.c_lflag & libc::IEXTEN != 0 && quote != off;
    let is_special = |b: u8| b != off && (b == b'\r' || (b != b'\n' && set.c_cc.contains(&b)));
    let (mut out, mut echo) = (Vec::with_capacity(text.len() + 1), vec![]);
    for &b in text {
        if quotes && is_special(b) && (b < b' ' || b == 0x7f) {
            out.push(quote);
            echo.extend(b"^\x08");
        }
        out.push(b);
        let shown = (b < b' ' && b != b'\t' && b != b'\n') || b == 0x7f;
        if shown && set.c_lflag & libc::ECHOCTL != 0 {
            echo.extend([b'^', b ^ 0x40]);
        } else if b == b'\n' && set.c_oflag & libc::OPOST != 0 && set.c_oflag & libc::ONLCR != 0 {
            echo.extend(b"\r\n");
        } else {
            echo.push(b);
        }
    }
    if !text.ends_with(b"\n") {
        out.push(set.c_cc[libc::VEOF]);
    }
    (out, echo)
}

/// What the command's terminal will repeat of lines. It comes before anything that is written in
/// answer to it, but maybe not in one piece.
#[derive(Default)]
struct Echo {
    lines: VecDeque<Vec<u8>>,
    /// How much of the first one has come.
    came: usize,
    /// How much else has come since.
    other: usize,
}

impl Echo {
    fn take_out(&mut self, new: &mut Vec<u8>) {
        let mut from = 0;
        while let Some(line) = self.lines.front().filter(|_| from < new.len()) {
            let rest = &line[self.came..];
            let fits = |at: &usize| new[*at..].iter().zip(rest).all(|(a, b)| a == b);
            let mut starts = if self.came > 0 { from..from + 1 } else { from..new.len() };
            let Some(at) = starts.find(fits) else {
                // Either it was something else that only began like it, or it is still to come,
                // after what was written before.
                new.splice(from..from, line[..std::mem::take(&mut self.came)].iter().copied());
                self.other += new.len();
                if self.other > 1 << 16 {
                    *self = Echo::default();
                }
                return;
            };
            let n = rest.len().min(new.len() - at);
            self.came += n;
            if self.came == line.len() {
                (self.came, self.other) = (0, 0);
                self.lines.pop_front();
            }
            new.drain(at..at + n);
            from = at;
        }
    }
}

// ---- settings ----

pub fn settings(of: &impl AsRawFd) -> io::Result<libc::termios> {
    // musl takes it straight from the kernel, whose `c_cc` is shorter: the rest would be whatever
    // was there before, and the same settings would look different.
    let mut set = MaybeUninit::zeroed();
    // SAFETY: all of it may be zero, and the rest is filled if the call succeeds.
    match unsafe { libc::tcgetattr(of.as_raw_fd(), set.as_mut_ptr()) } {
        0 => {
            let mut set = unsafe { set.assume_init() };
            // macOS sets this by itself for a moment.
            set.c_lflag &= !libc::PENDIN;
            Ok(set)
        }
        _ => Err(io::Error::last_os_error()),
    }
}

pub fn apply(to: &impl AsRawFd, set: &libc::termios) -> io::Result<()> {
    without_stopping(|| {
        // SAFETY: a system call that reads from the pointer.
        match unsafe { libc::tcsetattr(to.as_raw_fd(), libc::TCSANOW, set) } {
            0 => Ok(()),
            _ => Err(io::Error::last_os_error()),
        }
    })
}

/// Whoever changes a terminal from the background is stopped otherwise.
pub fn without_stopping<T>(work: impl FnOnce() -> T) -> T {
    let (mut block, mut old) = (MaybeUninit::uninit(), MaybeUninit::uninit());
    // SAFETY: plain values, and the signal mask is that of this thread and put back.
    unsafe {
        libc::sigemptyset(block.as_mut_ptr());
        libc::sigaddset(block.as_mut_ptr(), libc::SIGTTOU);
        libc::pthread_sigmask(libc::SIG_BLOCK, block.as_ptr(), old.as_mut_ptr());
    }
    let done = work();
    unsafe { libc::pthread_sigmask(libc::SIG_SETMASK, old.as_ptr(), std::ptr::null_mut()) };
    done
}

/// Whether "\n" becomes "\r\n".
pub fn translates(set: &libc::termios) -> bool {
    set.c_oflag & libc::OPOST != 0 && set.c_oflag & libc::ONLCR != 0
}

pub fn is_same(a: &libc::termios, b: &libc::termios) -> bool {
    let flags = |t: &libc::termios| (t.c_iflag, t.c_oflag, t.c_cflag, t.c_lflag);
    flags(a) == flags(b) && a.c_cc == b.c_cc
}

/// Lines are shown by the real terminal while they are typed, single keys by the command's when it
/// gets them.
fn for_real(inner: &libc::termios, flooded: bool) -> libc::termios {
    let mut set = *inner;
    if flooded {
        set.c_oflag &= !libc::OPOST;
    }
    if set.c_lflag & libc::ICANON == 0 {
        set.c_lflag &= !libc::ECHO;
    }
    if set.c_lflag & libc::ECHO == 0 {
        set.c_lflag &= !libc::ECHONL;
    }
    set
}

/// Only with what is different, as the rest may have been set by somebody else.
fn changed(real: &libc::termios, from: &libc::termios, to: &libc::termios) -> libc::termios {
    type Flags = libc::tcflag_t;
    let flag = |old: Flags, from: Flags, to: Flags| (old & !(from ^ to)) | (to & (from ^ to));
    let mut set = *real;
    set.c_iflag = flag(set.c_iflag, from.c_iflag, to.c_iflag);
    set.c_oflag = flag(set.c_oflag, from.c_oflag, to.c_oflag);
    set.c_cflag = flag(set.c_cflag, from.c_cflag, to.c_cflag);
    set.c_lflag = flag(set.c_lflag, from.c_lflag, to.c_lflag);
    for ((set, from), to) in set.c_cc.iter_mut().zip(from.c_cc).zip(to.c_cc) {
        if from != to {
            *set = to;
        }
    }
    set
}

fn packets(ours: &File) -> io::Result<()> {
    let on: libc::c_int = 1;
    // SAFETY: it reads an integer.
    match unsafe { libc::ioctl(ours.as_raw_fd(), libc::TIOCPKT as _, &on) } {
        0 => Ok(()),
        _ => Err(io::Error::last_os_error()),
    }
}

/// What the keeper has to know of the real terminal if this process is killed.
pub struct Shared {
    /// Before the command, and for it: the last and the one that is being made of it.
    sets: UnsafeCell<[libc::termios; 3]>,
    announced: AtomicBool,
}

impl Shared {
    /// In memory that both processes have.
    fn new() -> io::Result<&'static Shared> {
        let (can, kind) = (libc::PROT_READ | libc::PROT_WRITE, libc::MAP_SHARED | libc::MAP_ANON);
        // SAFETY: new memory, large enough, aligned to a page, and never given back.
        unsafe {
            let at = libc::mmap(std::ptr::null_mut(), size_of::<Shared>(), can, kind, -1, 0);
            if at == libc::MAP_FAILED {
                return Err(io::Error::last_os_error());
            }
            // It is zero, as all of it may be.
            Ok(&*at.cast::<Shared>())
        }
    }

    fn announce(&self, sets: [libc::termios; 3]) {
        // SAFETY: only this process writes it, and the keeper reads it when this one is gone.
        unsafe { self.sets.get().write(sets) };
        self.announced.store(true, SeqCst);
    }

    /// In the keeper, after the other process has gone. If a shell was faster, it stays as that
    /// wants it.
    pub fn restore(&self, real: &File) {
        // SAFETY: as above.
        let [before, last, set] = unsafe { &*self.sets.get() };
        let is_ours = |now: libc::termios| is_same(&now, set) || is_same(&now, last);
        if self.announced.load(SeqCst) && settings(real).is_ok_and(is_ours) {
            let _ = apply(real, before);
        }
    }
}

// ---- signals ----

static CAUGHT: AtomicU64 = AtomicU64::new(0);
static REAL: AtomicI32 = AtomicI32::new(-1);
static OURS: AtomicI32 = AtomicI32::new(-1);
static COMMAND: AtomicI32 = AtomicI32::new(0);
static FRONT: AtomicBool = AtomicBool::new(false);
/// Whether keys were passed on after the last Ctrl-C.
static TYPED: AtomicBool = AtomicBool::new(false);

/// What is sent to this process is meant for the command, whoever sends it. All of this is allowed
/// in a signal handler, and nothing here has to be awake for it.
extern "C" fn catch(signal: libc::c_int) {
    CAUGHT.fetch_or(1 << signal, SeqCst);
    if signal == libc::SIGINT || signal == libc::SIGQUIT {
        TYPED.store(false, SeqCst);
    }
    let (real, ours) = (REAL.load(SeqCst), OURS.load(SeqCst));
    if real < 0 || ours < 0 {
        return;
    }
    // SAFETY: both are open as long as they are in there.
    let [real, ours] = [real, ours].map(|fd| unsafe { BorrowedFd::borrow_raw(fd) });
    let group = Pid::from_raw(COMMAND.load(SeqCst));
    let named = Signal::from_named_raw(signal);
    match signal {
        libc::SIGWINCH => {
            let _ = tcgetwinsize(real).and_then(|size| tcsetwinsize(ours, size));
        }
        libc::SIGCONT => {}
        // As if it came from the keys: to whoever is in front there, also to another user's.
        libc::SIGINT | libc::SIGQUIT | libc::SIGTSTP
            if FRONT.load(SeqCst)
                && unsafe { libc::ioctl(ours.as_raw_fd(), SEND as _, signal) } == 0 => {}
        _ => {
            if let (Some(group), Some(signal)) = (group, named) {
                let _ = kill_process_group(group, signal);
            }
        }
    }
}

/// TIOCSIG, which libc doesn't have.
#[cfg(any(target_os = "linux", target_os = "android"))]
const SEND: u32 = 0x4004_5436;
#[cfg(not(any(target_os = "linux", target_os = "android")))]
const SEND: u32 = 0x2000_745f;

/// Whether one has come since it was last asked.
pub fn caught(signal: libc::c_int) -> bool {
    let bit = 1 << signal;
    CAUGHT.fetch_and(!bit, SeqCst) & bit != 0
}

/// While it exists, signals go to the command. The old ways are back when it is dropped.
pub struct Signals(Vec<(libc::c_int, libc::sigaction)>);

impl Signals {
    pub fn catch(terminal: &Terminal, command: i32) -> Signals {
        CAUGHT.store(0, SeqCst);
        FRONT.store(terminal.front, SeqCst);
        COMMAND.store(command, SeqCst);
        OURS.store(terminal.ours.as_raw_fd(), SeqCst);
        REAL.store(terminal.real.as_raw_fd(), SeqCst);
        use libc::{SIGCONT, SIGINT, SIGQUIT, SIGTERM, SIGTSTP, SIGWINCH};
        // Where they are ignored, they are for the command as well.
        let old = [SIGINT, SIGQUIT, SIGTERM, SIGTSTP, SIGWINCH, SIGCONT]
            .into_iter()
            .filter_map(|s| Some((s, handle(s, None)?)))
            .filter(|(_, old)| old.sa_sigaction != libc::SIG_IGN);
        let old: Vec<_> = old.collect();
        // SAFETY: all of it may be zero, which is an empty mask and no flags.
        let mut new: libc::sigaction = unsafe { std::mem::zeroed() };
        new.sa_sigaction = catch as extern "C" fn(libc::c_int) as libc::sighandler_t;
        new.sa_flags = libc::SA_RESTART;
        for &(signal, _) in &old {
            handle(signal, Some(&new));
        }
        Signals(old)
    }
}

impl Drop for Signals {
    fn drop(&mut self) {
        for (signal, old) in &self.0 {
            handle(*signal, Some(old));
        }
        REAL.store(-1, SeqCst);
        OURS.store(-1, SeqCst);
    }
}

/// Returns what was done before.
fn handle(signal: libc::c_int, new: Option<&libc::sigaction>) -> Option<libc::sigaction> {
    let mut old = MaybeUninit::uninit();
    let new = new.map_or(std::ptr::null(), std::ptr::from_ref);
    // SAFETY: `catch` only does what a signal handler may, and `old` is filled if the call succeeds.
    unsafe { (libc::sigaction(signal, new, old.as_mut_ptr()) == 0).then(|| old.assume_init()) }
}

/// What the signal does to a process that doesn't catch it.
pub fn raise(signal: libc::c_int) {
    // SAFETY: as in `catch`. Zero is the default.
    let old = handle(signal, Some(&unsafe { std::mem::zeroed() }));
    unsafe { libc::raise(signal) };
    if let Some(old) = old {
        handle(signal, Some(&old));
    }
}

/// Stops this process as the command was. Returns whether it was stopped: without a shell that
/// could continue it, it isn't, and never by SIGSTOP, which would do it all the same.
pub fn stop(signal: libc::c_int) -> bool {
    caught(libc::SIGCONT);
    raise(if signal == libc::SIGSTOP { libc::SIGTSTP } else { signal });
    caught(libc::SIGCONT)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_line_for_another_terminal() {
        let (_ours, end, _) = open().unwrap();
        let set = settings(&end).unwrap();
        let line = |text: &[u8]| line(text, &set);
        assert!(translates(&set));
        assert_eq!(line(b"a\tb\n"), (b"a\tb\n".to_vec(), b"a\tb\r\n".to_vec()));
        // The end of the input, also after some text.
        let end = set.c_cc[libc::VEOF];
        assert_eq!(line(b"").0, [end]);
        assert_eq!(line(b"a").0, [b'a', end]);
        // Typed after Ctrl-V, so it is no Ctrl-C.
        assert_eq!(line(b"\x03\n"), (b"\x16\x03\n".to_vec(), b"^\x08^C\r\n".to_vec()));
    }

    #[test]
    fn a_line_is_shown_once() {
        let shown = |parts: &[&str]| {
            let mut echo = Echo::default();
            echo.lines.extend([b"hana\r\n".to_vec(), b"kim\r\n".to_vec()]);
            let mut out = b"> ".to_vec();
            for p in parts {
                let mut new = p.as_bytes().to_vec();
                echo.take_out(&mut new);
                out.extend(new);
            }
            String::from_utf8(out).unwrap()
        };
        assert_eq!(shown(&["hana\r\nhello hana\r\n"]), "> hello hana\r\n");
        assert_eq!(shown(&["ha", "na\r", "\nhello"]), "> hello");
        assert_eq!(shown(&["1 of 2\r\nhana\r\nhana\r\n"]), "> 1 of 2\r\nhana\r\n");
        assert_eq!(shown(&["ha", "t\r\n"]), "> hat\r\n");
        assert_eq!(shown(&["hat\r\n", "hana\r\n."]), "> hat\r\n.");
        assert_eq!(shown(&["hana\r\nhi\r\nkim\r\nhello"]), "> hi\r\nhello");
        assert_eq!(shown(&["hana\r\nk", "im\r", "\nhello"]), "> hello");
    }
}
