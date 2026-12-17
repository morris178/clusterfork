//! Runs a command and reads along in what it writes. Where it would write to a pipe or a file, it
//! writes to a pipe to here. In a terminal the command must not notice, so there it gets one of
//! its own, see `terminal`, and everything is copied to the real one.

use crate::dev::clean;
use crate::keeper::{Event, Keeper};
use crate::terminal;
use crate::terminal::{Signals, Terminal, is_same_terminal, poll, settings, translates, write};
use anyhow::Result;
use std::collections::VecDeque;
use std::fs::File;
use std::io::{self, ErrorKind, IsTerminal, Read};
use std::os::fd::{AsFd, AsRawFd, BorrowedFd, OwnedFd, RawFd};
use std::process::{Command, ExitStatus, Stdio};
use std::time::{Duration, Instant};

/// How many lines are kept, and how long one may be.
const LINES: usize = 10_000;
const LENGTH: usize = 4000;
/// How much is written at once, and how much is kept before lines are made of it.
const PIECE: usize = 1 << 16;
const RAW: usize = 1 << 22;
/// How long to read along after the command has ended, if something that it started still has the
/// output open, such as the `tee` in `cargo test > >(tee log)`: until it says nothing for so long,
/// and in all.
const QUIET: Duration = Duration::from_millis(100);
const REST: Duration = Duration::from_secs(1);
/// A command that writes line by line without a pause would wake this process for each one. After
/// so many in a row, each sooner than that after the one before, they are left to gather for as
/// long.
const MANY: u32 = 16;
const GATHER: Duration = Duration::from_micros(200);
/// And when that is over, see `Terminal::flood`.
const PAUSE: Duration = Duration::from_millis(1);

/// Called periodically during a landing test. An error stops the whole test group.
pub type Watch<'a> = &'a mut dyn FnMut() -> Result<()>;

/// A waiting landing writes straight to a log, but needs the same supervision.
pub fn logged(command: &mut Command, watch: Watch<'_>) -> Result<ExitStatus> {
    Ok(Along::start(command, vec![], None, true)?.run(Some(watch))?.0)
}

/// Runs a command with this process's input and output. Also returns the last lines it wrote,
/// without colours, the oldest first. What overwrites a line of a progress bar is a line, too. If
/// there is no terminal to be had, the command writes to the real one itself, and there are none.
/// Nor is a shell that somebody types in read along: what is in there is no output of a check.
pub fn run(command: &mut Command, watch: Option<Watch<'_>>) -> Result<(ExitStatus, Vec<String>)> {
    if watch.is_none()
        && io::stdin().is_terminal()
        && io::stderr().is_terminal()
        && is_shell(command)
    {
        return Ok((command.status()?, vec![]));
    }
    let Ok((ways, terminal)) = ways(command) else {
        command.stdin(Stdio::inherit()).stdout(Stdio::inherit()).stderr(Stdio::inherit());
        return match watch {
            Some(watch) => Ok((logged(command, watch)?, vec![])),
            None => Ok((command.status()?, vec![])),
        };
    };
    Along::start(command, ways, terminal, watch.is_some())?.run(watch)
}

/// Gives the command its input and output.
fn ways(command: &mut Command) -> io::Result<(Vec<Way>, Option<Terminal>)> {
    let (stdin, stdout, stderr) = (io::stdin(), io::stdout(), io::stderr());
    // The one that keys come from, if there are two.
    let is_own = |fd: &BorrowedFd| rustix::termios::tcgetpgrp(fd).is_ok();
    let outputs = [stdout.as_fd(), stderr.as_fd()];
    let screens = || outputs.into_iter().filter(|fd| fd.is_terminal());
    let real = screens().find(is_own).or_else(|| screens().next());
    let (mut ways, mut terminal, mut end) = (vec![], None, None);
    if let Some(real) = real {
        let (t, from) = Terminal::new(real)?;
        ways.push(Way::new(from, real, true)?);
        end = Some(t.end().try_clone()?);
        if stdin.is_terminal() && is_same_terminal(stdin.as_fd(), real) {
            command.stdin(t.end().try_clone()?);
        }
        // For the pinentry of GnuPG, which it starts in another session.
        let name = rustix::termios::ttyname(real, vec![]).ok();
        let gpg = std::env::var("GPG_TTY").ok();
        if gpg.is_some() && gpg.as_deref() == name.as_ref().and_then(|n| n.to_str().ok()) {
            command.env("GPG_TTY", &t.path);
        }
        terminal = Some(t);
    }
    let is_real =
        |fd: BorrowedFd| real.is_some_and(|r| is_same_terminal(fd, r)) && fd.is_terminal();
    let same = match (rustix::fs::fstat(outputs[0]), rustix::fs::fstat(outputs[1])) {
        (Ok(a), Ok(b)) => (a.st_dev, a.st_ino) == (b.st_dev, b.st_ino),
        _ => false,
    };
    let mut last: Option<OwnedFd> = None;
    let mut ends = vec![];
    for to in outputs {
        ends.push(if let Some(end) = end.as_ref().filter(|_| is_real(to)) {
            end.try_clone()?
        } else if let Some(last) = last.as_ref().filter(|_| same) {
            // In one, so that both stay in order.
            last.try_clone()?
        } else if to.is_terminal() {
            let (from, end, _) = terminal::open()?;
            terminal::apply(&end, &settings(&to)?)?;
            rustix::termios::tcsetwinsize(&end, rustix::termios::tcgetwinsize(to)?)?;
            ways.push(Way::new(from, to, false)?);
            end
        } else {
            let (from, end) = io::pipe()?;
            ways.push(Way::new(OwnedFd::from(from).into(), to, false)?);
            end.into()
        });
        last = Some(ends[ends.len() - 1].try_clone()?);
    }
    command.stderr(ends.pop().expect("two")).stdout(ends.pop().expect("two"));
    Ok((ways, terminal))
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

/// From what the command writes to, to where it would have written.
pub struct Way {
    from: Option<File>,
    to: File,
    /// Whether there is a byte in front of everything that is read, see `Terminal::new`.
    packets: bool,
    /// Whether it ends in a terminal.
    screen: bool,
    /// Whether it ends at somebody who reads until nobody can write any more, such as an agent's
    /// tool. That one is not to wait for what the command left running in the background.
    awaited: bool,
}

/// In the byte in front, if the command discards what was typed. The same on Linux and macOS.
const FLUSHREAD: u8 = 1;

/// What reading gave, besides the text.
#[derive(Default)]
struct Got {
    end: bool,
    discard: bool,
}

impl Way {
    fn new(from: File, to: BorrowedFd, packets: bool) -> io::Result<Way> {
        use rustix::fs::{OFlags, fcntl_getfl, fcntl_setfl};
        fcntl_setfl(&from, fcntl_getfl(&from)? | OFlags::NONBLOCK)?;
        let screen = to.is_terminal();
        let kind = rustix::fs::FileType::from_raw_mode(rustix::fs::fstat(to)?.st_mode);
        let awaited = kind.is_fifo() || kind.is_socket();
        Ok(Way { from: Some(from), to: to.try_clone_to_owned()?.into(), packets, screen, awaited })
    }

    pub fn is_open(&self) -> bool {
        self.from.is_some()
    }

    pub fn close(&mut self) {
        self.from = None;
    }

    pub fn is_awaited(&self) -> bool {
        self.awaited
    }

    /// What is open in all of them.
    pub fn all(ways: &[Way]) -> Vec<RawFd> {
        let both = |w: &Way| [w.from.as_ref().map(File::as_raw_fd), Some(w.to.as_raw_fd())];
        ways.iter().flat_map(both).flatten().collect()
    }

    /// To wait for something to read, and for that nobody is there any more to read it.
    pub fn both(&self) -> [libc::pollfd; 2] {
        let from = self.from.as_ref().map_or(-1, File::as_raw_fd);
        let to = if self.is_open() { self.to.as_raw_fd() } else { -1 };
        [(from, libc::POLLIN), (to, 0)].map(|(fd, events)| libc::pollfd { fd, events, revents: 0 })
    }

    /// Adds what there is, as far as it is for one piece.
    fn read(&mut self, buf: &mut Vec<u8>) -> Got {
        let mut got = Got::default();
        let Some(from) = &mut self.from else { return got };
        // "\r\n" is not cut in two, see `write`.
        while buf.len() < PIECE || buf.last() == Some(&b'\r') {
            // The byte in front of a packet takes the place of the last one before it meanwhile.
            let (len, over) = (buf.len(), usize::from(self.packets && !buf.is_empty()));
            let last = buf.last().copied();
            buf.resize(len + PIECE / 4, 0);
            let n = from.read(&mut buf[len - over..]);
            let Ok(n @ 1..) = n else {
                buf.truncate(len);
                match n {
                    Err(e) if e.kind() == ErrorKind::Interrupted => continue,
                    Err(e) if e.kind() == ErrorKind::WouldBlock => {}
                    // A terminal that nobody has any more is an error in Linux.
                    _ => got.end = true,
                }
                break;
            };
            let Some(start) = self.packets.then(|| buf[len - over]) else {
                buf.truncate(len + n);
                continue;
            };
            if over == 1 {
                buf[len - 1] = last.expect("not empty");
            } else if start == 0 {
                buf.copy_within(1..n, 0);
            }
            buf.truncate(if start == 0 { len + n - 1 } else { len });
            got.discard |= start & FLUSHREAD != 0;
        }
        got
    }

    fn write(&mut self, bytes: &mut Vec<u8>) -> bool {
        // Both terminals would make "\r\n" of "\n".
        if self.screen && settings(&self.to).is_ok_and(|set| translates(&set)) {
            once(bytes);
        }
        write(&mut self.to, bytes)
    }

    /// Returns whether it goes on.
    pub fn copy(&mut self, buf: &mut Vec<u8>) -> bool {
        buf.clear();
        let got = self.read(buf);
        self.write(buf) && !got.end
    }
}

/// Makes "\n" of every "\r\n".
fn once(bytes: &mut Vec<u8>) {
    let (mut to, mut from, mut at) = (0, 0, 0);
    while let Some(n) = memchr::memchr(b'\n', &bytes[at..]) {
        let end = at + n;
        at = end + 1;
        if end > from && bytes[end - 1] == b'\r' {
            bytes.copy_within(from..end - 1, to);
            to += end - 1 - from;
            from = end;
        }
    }
    if from > 0 {
        let rest = bytes.len() - from;
        bytes.copy_within(from.., to);
        bytes.truncate(to + rest);
    }
}

struct Along {
    ways: Vec<Way>,
    terminal: Option<Terminal>,
    keeper: Keeper,
    /// Only if there is a terminal. Otherwise they end this process, as ever.
    signals: Option<Signals>,
    seen: Seen,
    buf: Vec<u8>,
    last: Instant,
    in_a_row: u32,
}

impl Along {
    fn start(
        command: &mut Command,
        mut ways: Vec<Way>,
        terminal: Option<Terminal>,
        testing: bool,
    ) -> Result<Along> {
        let keeper = if terminal.is_some() || testing {
            Keeper::start(command, &mut ways, terminal.as_ref(), testing)?
        } else {
            Keeper::thread(command.spawn()?)?
        };
        // Or its ends stay open here.
        command.stdin(Stdio::null()).stdout(Stdio::null()).stderr(Stdio::null());
        let signals = terminal.as_ref().map(|t| Signals::catch(t, keeper.command));
        let seen =
            Seen { open: ways.iter().map(|_| Lines::default()).collect(), ..Seen::default() };
        Ok(Along {
            ways,
            terminal,
            keeper,
            signals,
            seen,
            buf: vec![],
            last: Instant::now(),
            in_a_row: 0,
        })
    }

    fn run(mut self, mut watch: Option<Watch<'_>>) -> Result<(ExitStatus, Vec<String>)> {
        const INTERVAL: Duration = Duration::from_millis(200);
        let mut next = Instant::now();
        let mut cancelled = None;
        let status = loop {
            let mut patience = self.terminal.as_ref().map(Terminal::patience);
            if let Some(check) = &mut watch {
                if Instant::now() >= next {
                    if let Err(e) = check() {
                        self.keeper.cancel();
                        cancelled = Some(e);
                        watch = None;
                    }
                    next = Instant::now() + INTERVAL;
                }
                let left = next.saturating_duration_since(Instant::now());
                patience = Some(patience.map_or(left, |p| p.min(left)));
            }
            if self.copy(patience) {
                match self.keeper.event()? {
                    Event::Ended(status) => break status,
                    Event::Stopped(signal) => self.stop(signal),
                }
            }
            if let Some(t) = &mut self.terminal {
                if t.front_changed() || terminal::caught(libc::SIGCONT) {
                    t.take_again();
                    self.keeper.set_front(t.is_front());
                }
                t.keep_up();
                if t.wants_keys() {
                    self.copy_ready(Some(Duration::ZERO));
                    self.terminal.as_mut().expect("it is there").pass_keys();
                }
            }
        };
        // All that it wrote can be read now.
        while self.copy_ready(Some(Duration::ZERO)) {}
        if let Some(t) = &mut self.terminal {
            t.close();
        }
        let end = Instant::now() + REST;
        while self.ways.iter().any(Way::is_open) && Instant::now() < end {
            if !self.copy_ready(Some(QUIET)) {
                break;
            }
        }
        self.keeper.leave(&mut self.ways);
        drop(self.signals);
        // Whoever stops a check doesn't want to go on with what comes after it, whatever the
        // command made of that.
        for signal in [libc::SIGINT, libc::SIGQUIT, libc::SIGTERM] {
            if self.terminal.is_some() && terminal::caught(signal) {
                terminal::raise(signal);
            }
        }
        if let Some(e) = cancelled {
            return Err(e);
        }
        Ok((status, self.seen.lines()))
    }

    /// Waits for something to copy and copies it. Returns whether there is news of the command.
    fn copy(&mut self, time: Option<Duration>) -> bool {
        let keys = self.terminal.as_ref().and_then(Terminal::keys);
        self.wait([Some(self.keeper.as_raw_fd()), keys], time).1
    }

    fn copy_ready(&mut self, time: Option<Duration>) -> bool {
        self.wait([None, None], time).0
    }

    /// Returns whether something was copied, and whether there is something in the first of the
    /// others.
    fn wait(&mut self, others: [Option<RawFd>; 2], time: Option<Duration>) -> (bool, bool) {
        let wait = |fd: RawFd| libc::pollfd { fd, events: libc::POLLIN, revents: 0 };
        let mut fds = others.map(|fd| wait(fd.unwrap_or(-1))).to_vec();
        fds.extend(self.ways.iter().map(|w| w.both()[0]));
        match self.terminal.as_mut().filter(|t| t.is_flooded()) {
            Some(_) if poll(&mut fds, Some(PAUSE)) => {}
            Some(t) => {
                t.flood(false);
                poll(&mut fds, time);
            }
            None => _ = poll(&mut fds, time),
        }
        if fds[2..].iter().any(|f| f.revents != 0) {
            self.in_a_row = if self.last.elapsed() < GATHER { self.in_a_row + 1 } else { 0 };
            if self.in_a_row >= MANY {
                std::thread::sleep(GATHER);
            }
        }
        let mut copied = false;
        for (n, ready) in fds[2..].iter().enumerate() {
            if ready.revents != 0 {
                copied = true;
                self.copy_way(n);
                self.last = Instant::now();
            }
        }
        (copied, fds[0].revents != 0)
    }

    fn copy_way(&mut self, n: usize) {
        let way = &mut self.ways[n];
        self.buf.clear();
        let got = way.read(&mut self.buf);
        let mut later = false;
        if let Some(t) = self.terminal.as_mut().filter(|_| way.packets) {
            if got.discard {
                t.discard();
            }
            t.without_echo(&mut self.buf);
            later = t.keep_up_before();
            if self.in_a_row >= MANY {
                t.flood(true);
            }
        }
        let written = way.write(&mut self.buf);
        if let Some(t) = self.terminal.as_mut().filter(|_| later) {
            t.keep_up();
        }
        self.seen.add(n, &self.buf);
        if !written {
            // Whoever reads it has gone. Then the command is to notice, as it would have.
            self.keeper.close(n);
        }
        if !written || got.end {
            way.close();
        }
    }

    /// The command was stopped, so this process stops as well, and goes on with it.
    fn stop(&mut self, signal: i32) {
        // A program that uses the whole screen clears it first, maybe after its parent stopped.
        let end = Instant::now() + REST;
        while Instant::now() < end && self.copy_ready(Some(terminal::TICK)) {}
        let Some(t) = &mut self.terminal else { return };
        t.give_back();
        let stopped = terminal::stop(signal);
        t.take_again();
        self.keeper.set_front(t.is_front());
        match signal {
            _ if stopped => self.keeper.go_on(),
            // Nobody can continue it.
            libc::SIGTSTP => self.keeper.go_on(),
            libc::SIGTTIN | libc::SIGTTOU if t.is_front() => self.keeper.go_on(),
            libc::SIGTTIN | libc::SIGTTOU => self.keeper.hang_up(),
            _ => {}
        }
    }
}

// ---- lines ----

/// The end of what was written. Lines are only made of it when there is too much of it or when
/// they are asked for: most of a long output is thrown away again.
#[derive(Default)]
struct Seen {
    raw: VecDeque<Piece>,
    size: usize,
    breaks: usize,
    /// What was too much, and the line that each way is in there.
    lines: VecDeque<Vec<u8>>,
    open: Vec<Lines>,
}

struct Piece {
    way: usize,
    bytes: Vec<u8>,
    /// How many lines end in it at least.
    breaks: usize,
}

impl Seen {
    fn add(&mut self, way: usize, bytes: &[u8]) {
        let breaks = memchr::memchr_iter(b'\n', bytes).count();
        match self.raw.back_mut() {
            Some(last) if last.way == way && last.bytes.len() < PIECE => {
                last.bytes.extend_from_slice(bytes);
                last.breaks += breaks;
            }
            _ => self.raw.push_back(Piece { way, bytes: bytes.to_vec(), breaks }),
        }
        self.size += bytes.len();
        self.breaks += breaks;
        while let Some(first) = self.raw.front() {
            let is_old = self.breaks - first.breaks > LINES;
            if !is_old && self.size <= RAW {
                break;
            }
            self.size -= first.bytes.len();
            self.breaks -= first.breaks;
            let first = self.raw.pop_front().expect("not empty");
            if is_old {
                self.lines.clear();
                self.open.iter_mut().for_each(|l| *l = Lines::default());
            } else {
                self.open[first.way].add(&first.bytes, &mut self.lines);
            }
        }
    }

    fn lines(mut self) -> Vec<String> {
        for piece in self.raw {
            self.open[piece.way].add(&piece.bytes, &mut self.lines);
        }
        self.open.iter_mut().for_each(|l| l.end(&mut self.lines));
        self.lines.iter().flat_map(|l| on_screen(l)).collect()
    }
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
    fn a_line_is_ended_once() {
        let once = |text: &str| {
            let mut bytes = text.as_bytes().to_vec();
            super::once(&mut bytes);
            String::from_utf8(bytes).unwrap()
        };
        assert_eq!(once("a\r\nb\r\n\r\nc"), "a\nb\n\nc");
        // The command wrote "\r\n" itself.
        assert_eq!(once("1%\r2%\r\r\n\n\r"), "1%\r2%\r\n\n\r");
        assert_eq!(once(""), "");
    }

    #[test]
    fn the_end_of_a_long_output() {
        let seen = |ways: usize| Seen {
            open: (0..ways).map(|_| Lines::default()).collect(),
            ..Seen::default()
        };
        let mut all = seen(2);
        for n in 0..LINES * 3 {
            all.add(0, format!("{n}\r").as_bytes());
            all.add(0, b"\n");
        }
        // Each in its own line, wherever they were cut.
        all.add(1, b"err");
        all.add(0, b"out");
        all.add(1, b"or\n");
        let lines = all.lines();
        assert_eq!(lines.len(), LINES);
        assert_eq!(lines[LINES - 3..], [&(LINES * 3 - 1).to_string(), "error", "out"]);
        // Nor is much kept if there are no lines in it.
        let mut all = seen(1);
        all.add(0, b"first\n");
        (0..200).for_each(|_| all.add(0, &[b'x'; PIECE]));
        assert!(all.size <= RAW && all.raw.len() <= RAW / PIECE + 1);
        all.add(0, b"\nlast");
        assert_eq!(all.lines(), ["first", "last"]);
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
