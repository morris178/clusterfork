//! The first process in the command's session. It is the command's parent there, since a process
//! whose parent is in another session can't be stopped with Ctrl-Z. It also stays when cfork has
//! gone: to pass on what a program in the background still writes, for as long as that has the
//! output open, and to put the real terminal in order if cfork was killed.
//!
//! It is a copy of cfork made with `fork`, and does nothing but system calls.

use crate::output::Way;
use crate::terminal::{Terminal, poll, without_stopping};
use anyhow::{Context, Result, bail};
use rustix::process::{Pid, Signal, getpid, kill_process_group, setpgid, setsid};
use rustix::termios::{tcgetpgrp, tcsetpgrp};
use std::fs::File;
use std::io::{self, Read, Write};
use std::os::fd::{AsRawFd, RawFd};
use std::os::unix::net::UnixStream;
use std::os::unix::process::{CommandExt, ExitStatusExt};
use std::process::{Command, ExitStatus};
use std::sync::atomic::{AtomicI32, Ordering::SeqCst};

pub struct Keeper {
    talk: UnixStream,
    /// Not if a thread of this process does its work.
    process: Option<i32>,
    pub command: i32,
}

/// What it tells.
pub enum Event {
    Stopped(i32),
    Ended(ExitStatus),
}

const STARTED: u8 = b'+';
const FAILED: u8 = b'!';
const STOPPED: u8 = b's';
const ENDED: u8 = b'x';

/// What it is told. A digit closes that way.
const IN_FRONT: u8 = b'f';
const IN_BACKGROUND: u8 = b'b';
const GO_ON: u8 = b'c';
const HANG_UP: u8 = b'h';
const PASS_ON: u8 = b'p';
const KILL: u8 = b'k';
const DONE: u8 = b'q';

impl Keeper {
    /// Starts the command in its own session. For a landing, also watch for the death
    /// of the client when there is no terminal, so a test cannot keep writing in the copy.
    pub fn start(
        command: &mut Command,
        ways: &mut [Way],
        terminal: Option<&Terminal>,
        testing: bool,
    ) -> Result<Keeper> {
        let (talk, theirs) = UnixStream::pair()?;
        // SAFETY: the new process only makes system calls, apart from what `exec` does.
        let process = match unsafe { libc::fork() } {
            -1 => return Err(io::Error::last_os_error().into()),
            0 => {
                let work = Keep { talk: theirs, command: None, terminal, front: None };
                work.keep(command, ways, testing);
                unsafe { libc::_exit(0) }
            }
            process => process,
        };
        drop(theirs);
        let mut keeper = Keeper { talk, process: Some(process), command: 0 };
        match keeper.hear()? {
            (STARTED, command) => keeper.command = command,
            (FAILED, error) => return Err(io::Error::from_raw_os_error(error).into()),
            _ => bail!("the command could not be started"),
        }
        Ok(keeper)
    }

    /// For a command that stays in this session.
    pub fn thread(mut child: std::process::Child) -> Result<Keeper> {
        let (talk, mut theirs) = UnixStream::pair()?;
        let command = child.id() as i32;
        std::thread::spawn(move || {
            if let Ok(status) = child.wait() {
                say(&mut theirs, ENDED, status.into_raw());
            }
        });
        Ok(Keeper { talk, process: None, command })
    }

    fn hear(&mut self) -> Result<(u8, i32)> {
        let mut said = [0; 5];
        self.talk.read_exact(&mut said).context("what watched the command was killed")?;
        Ok((said[0], i32::from_ne_bytes(said[1..].try_into().expect("four"))))
    }

    pub fn event(&mut self) -> Result<Event> {
        match self.hear()? {
            (STOPPED, signal) => Ok(Event::Stopped(signal)),
            (FAILED, error) => Err(io::Error::from_raw_os_error(error).into()),
            (_, status) => Ok(Event::Ended(ExitStatus::from_raw(status))),
        }
    }

    fn tell(&mut self, what: u8) {
        if self.process.is_some() {
            let _ = self.talk.write_all(&[what]);
        }
    }

    /// Whether the command is in front in its session. In the background, reading stops it.
    pub fn set_front(&mut self, front: bool) {
        self.tell(if front { IN_FRONT } else { IN_BACKGROUND });
    }

    pub fn go_on(&mut self) {
        self.tell(GO_ON);
    }

    pub fn cancel(&mut self) {
        self.tell(KILL);
    }

    pub fn hang_up(&mut self) {
        self.tell(HANG_UP);
    }

    /// Nobody reads any more what goes that way, and the command is to notice.
    pub fn close(&mut self, way: usize) {
        self.tell(b'0' + way as u8);
    }

    /// After the command has ended. If somebody still has an end of a way, it goes on until
    /// nobody does, but without this process.
    pub fn leave(mut self, ways: &mut Vec<Way>) {
        ways.retain(|w| w.is_open() && !w.is_awaited());
        self.tell(if ways.is_empty() { DONE } else { PASS_ON });
        if let Some(process) = self.process {
            if ways.is_empty() {
                // SAFETY: a system call with plain values.
                unsafe { libc::waitpid(process, std::ptr::null_mut(), 0) };
            }
        } else if !ways.is_empty() {
            // SAFETY: as in `start`.
            if unsafe { libc::fork() } == 0 {
                close_all_but(&Way::all(ways));
                ignore(&[libc::SIGINT, libc::SIGQUIT, libc::SIGTTOU]);
                pass_on(ways);
                unsafe { libc::_exit(0) }
            }
        }
    }
}

impl AsRawFd for Keeper {
    fn as_raw_fd(&self) -> RawFd {
        self.talk.as_raw_fd()
    }
}

fn say(to: &mut UnixStream, what: u8, value: i32) {
    let mut all = [what; 5];
    all[1..].copy_from_slice(&value.to_ne_bytes());
    let _ = to.write_all(&all);
}

/// Copies until nobody has an end any more, or whoever reads it has gone.
fn pass_on(ways: &mut [Way]) {
    let mut buf = Vec::new();
    ways.iter_mut().filter(|w| w.is_awaited()).for_each(Way::close);
    while ways.iter().any(Way::is_open) {
        let mut fds: Vec<_> = ways.iter().flat_map(Way::both).collect();
        poll(&mut fds, None);
        for (way, [from, to]) in ways.iter_mut().zip(fds.as_chunks().0) {
            let gone = to.revents & (libc::POLLHUP | libc::POLLERR) != 0;
            if gone || (from.revents != 0 && !way.copy(&mut buf)) {
                way.close();
            }
        }
    }
}

// ---- in the new process ----

struct Keep<'a> {
    talk: UnixStream,
    command: Option<Pid>,
    terminal: Option<&'a Terminal>,
    /// Who was in front in the session before it went to the background.
    front: Option<Pid>,
}

static WAKE: AtomicI32 = AtomicI32::new(-1);

extern "C" fn wake(_: libc::c_int) {
    // SAFETY: a system call, which a signal handler may make.
    unsafe { libc::write(WAKE.load(SeqCst), [0u8].as_ptr().cast(), 1) };
}

fn ignore(signals: &[libc::c_int]) {
    for &s in signals {
        // SAFETY: plain values.
        unsafe { libc::signal(s, libc::SIG_IGN) };
    }
}

/// Anything else that is open here belongs to cfork, such as the lock on the copy that the command
/// runs in.
fn close_all_but(keep: &[RawFd]) {
    let mut keep = keep.to_vec();
    keep.sort_unstable();
    let mut from = 0;
    for end in keep.into_iter().chain([RawFd::MAX]) {
        close_range(from, end - 1);
        from = end.saturating_add(1);
    }
}

fn close_range(from: RawFd, to: RawFd) {
    if from > to {
        return;
    }
    // SAFETY: numbers of files that nothing uses any more.
    unsafe {
        #[cfg(target_os = "linux")]
        if libc::syscall(libc::SYS_close_range, from, to, 0) == 0 {
            return;
        }
        for fd in from..=to.min(libc::getdtablesize().min(1 << 16)) {
            libc::close(fd);
        }
    }
}

impl Keep<'_> {
    fn keep(mut self, command: &mut Command, ways: &mut [Way], testing: bool) {
        if let Err(e) = setsid() {
            return say(&mut self.talk, FAILED, e.raw_os_error());
        }
        if let Some(t) = self.terminal {
            let _ = rustix::process::ioctl_tiocsctty(t.end());
        }
        let Ok((mut woken, waker)) = io::pipe() else { return };
        WAKE.store(waker.as_raw_fd(), SeqCst);
        // SAFETY: `wake` only does what a signal handler may.
        unsafe {
            let wake = wake as extern "C" fn(libc::c_int) as libc::sighandler_t;
            libc::signal(libc::SIGCHLD, wake);
        }
        // SAFETY: as in `start`.
        let child = match unsafe { libc::fork() } {
            -1 => return say(&mut self.talk, FAILED, libc::EAGAIN),
            0 => {
                unsafe { libc::signal(libc::SIGCHLD, libc::SIG_DFL) };
                let _ = setpgid(None, None);
                if let Some(t) = self.terminal.filter(|t| t.is_front()) {
                    let _ = without_stopping(|| tcsetpgrp(t.end(), getpid()));
                }
                let error = command.exec();
                say(&mut self.talk, FAILED, error.raw_os_error().unwrap_or(libc::EINVAL));
                unsafe { libc::_exit(127) }
            }
            child => child,
        };
        self.command = Pid::from_raw(child);
        // Whichever of the two is first.
        let _ = setpgid(self.command, self.command);
        use libc::{SIGHUP, SIGINT, SIGQUIT, SIGTERM, SIGTSTP, SIGTTIN, SIGTTOU};
        ignore(&[SIGHUP, SIGINT, SIGQUIT, SIGTERM, SIGTSTP, SIGTTIN, SIGTTOU]);
        let mut keep = Way::all(ways);
        keep.extend([self.talk.as_raw_fd(), woken.as_raw_fd(), waker.as_raw_fd()]);
        if let Some(t) = self.terminal {
            keep.push(t.real().as_raw_fd());
        }
        close_all_but(&keep);
        say(&mut self.talk, STARTED, child);

        let mut ended = false;
        loop {
            while !ended && let Some((what, value)) = self.news() {
                ended = what == ENDED;
                if ended {
                    self.set_front(false);
                }
                say(&mut self.talk, what, value);
            }
            let wait = |fd: &dyn AsRawFd| libc::pollfd {
                fd: fd.as_raw_fd(),
                events: libc::POLLIN,
                revents: 0,
            };
            let mut fds = [wait(&self.talk), wait(&woken)];
            poll(&mut fds, None);
            if fds[1].revents != 0 {
                let _ = woken.read(&mut [0; 64]);
            }
            if fds[0].revents == 0 {
                continue;
            }
            let mut said = [0; 1];
            match self.talk.read(&mut said).map(|n| (n, said[0])) {
                Ok((1, PASS_ON)) => break,
                Ok((1, DONE)) => return,
                Ok((1, way @ b'0'..=b'9')) => {
                    if let Some(way) = ways.get_mut((way - b'0') as usize) {
                        way.close();
                    }
                }
                Ok((1, what)) => self.told(what, ended),
                Err(e) if e.kind() == io::ErrorKind::Interrupted => {}
                // It was killed, or its terminal was closed.
                _ => {
                    if let Some(t) = self.terminal {
                        t.shared().restore(t.real());
                    }
                    self.told(if testing { KILL } else { HANG_UP }, ended);
                    break;
                }
            }
        }
        unsafe { libc::signal(libc::SIGTERM, libc::SIG_DFL) };
        pass_on(ways);
    }

    /// What has become of the command.
    fn news(&self) -> Option<(u8, i32)> {
        let mut status = 0;
        let flags = libc::WNOHANG | libc::WUNTRACED;
        // SAFETY: it writes an integer.
        let n = unsafe { libc::waitpid(Pid::as_raw(self.command), &mut status, flags) };
        (n > 0).then(|| match libc::WIFSTOPPED(status) {
            true => (STOPPED, libc::WSTOPSIG(status)),
            false => (ENDED, status),
        })
    }

    fn told(&mut self, what: u8, ended: bool) {
        match what {
            _ if ended => {}
            IN_FRONT => self.set_front(true),
            IN_BACKGROUND => self.set_front(false),
            GO_ON => self.send(Signal::CONT),
            KILL => self.send(Signal::KILL),
            _ => {
                self.send(Signal::HUP);
                self.send(Signal::CONT);
            }
        }
    }

    fn send(&self, signal: Signal) {
        let front =
            self.front.or_else(|| File::open("/dev/tty").and_then(|t| Ok(tcgetpgrp(t)?)).ok());
        for group in [self.command, front.filter(|f| *f != getpid() && Some(*f) != self.command)] {
            let _ = group.map(|g| kill_process_group(g, signal));
        }
    }

    fn set_front(&mut self, front: bool) {
        if self.terminal.is_none() {
            return;
        }
        let Ok(terminal) = File::open("/dev/tty") else { return };
        let now = tcgetpgrp(&terminal).ok();
        if front && now == Some(getpid()) {
            let was = self.front.take().filter(|f| tcsetpgrp(&terminal, *f).is_ok());
            if let Some(command) = self.command.filter(|_| was.is_none()) {
                let _ = tcsetpgrp(&terminal, command);
            }
        } else if !front && now != Some(getpid()) {
            self.front = now;
            let _ = tcsetpgrp(&terminal, getpid());
        }
    }
}
