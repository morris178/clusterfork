//! Whether a command that an agent left running still runs.
//!
//! Claude Code tells the agent when a background command is done or was stopped, but in the
//! middle of a turn it tells no hook, and what was started with `&` it does not follow at all.
//! So this looks at the processes. Claude Code gives each shell a session of its own, which stays
//! the session of what it started when the shell is gone, and its background shells write to a
//! file named after the task.

use crate::system::like_macos;
use serde::{Deserialize, Serialize};
use std::collections::BTreeSet;
use std::process::Command;

/// After so long without a sign of life nobody knows whether it still ran when a file changed:
/// the daemon was away, or the processes cannot be seen.
const SURE_FOR: i64 = 5000;

/// A process, and not a later one with its number.
#[derive(Clone, Copy, Debug, PartialEq, Serialize, Deserialize)]
pub struct Process {
    pub pid: i32,
    /// In hundredths of a second since the machine started. 0 where that cannot be found out.
    pub start: i64,
    /// Number of its session.
    pub session: i32,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct Running {
    /// Where its output goes: the path, or at least the end of it.
    output: Option<String>,
    /// Some part of it goes on when the shell is gone.
    detached: bool,
    processes: Vec<Process>,
    /// When it was last known to run.
    seen: i64,
}

impl Running {
    pub fn new(output: Option<String>, detached: bool, now: i64) -> Running {
        Running { output, detached, processes: vec![], seen: now }
    }

    pub fn is_sure(&self, now: i64) -> bool {
        now - self.seen <= SURE_FOR
    }

    /// The sessions it has processes in.
    pub fn sessions(&self) -> impl Iterator<Item = i32> {
        self.processes.iter().map(|p| p.session)
    }

    /// Whether it still runs, if that can be found out. `agent` is the session of the agent,
    /// `taken` are those that belong to its other commands.
    pub fn look(
        &mut self,
        agent: &str,
        since: i64,
        taken: &BTreeSet<i32>,
        now: i64,
    ) -> Option<bool> {
        // All of them are looked for only when those that are known have ended.
        if !self.processes.iter().any(Process::is_there) {
            self.processes =
                if like_macos() { self.ask_lsof()? } else { self.find(agent, since, taken, now) };
        }
        let runs = !self.processes.is_empty();
        if runs {
            self.seen = now;
        }
        Some(runs)
    }

    fn find(&self, agent: &str, since: i64, taken: &BTreeSet<i32>, now: i64) -> Vec<Process> {
        let Ok(all) = std::fs::read_dir("/proc") else { return vec![] };
        let numbers = all.flatten().filter_map(|e| e.file_name().to_str()?.parse::<i32>().ok());
        let boot = now - uptime();
        let mine = format!("CLAUDE_CODE_SESSION_ID={agent}");
        let ours = std::process::id() as i32;
        let known: BTreeSet<i32> = self.sessions().collect();
        let mut found = Vec::new();
        for pid in numbers.filter(|p| *p != ours) {
            // Only those of the same user can be read.
            let Some(variables) = variables(pid) else { continue };
            let mut variables = variables.split(|b| *b == 0);
            let Some((process, _)) = stat(pid) else { continue };
            if !variables.clone().any(|v| v == mine.as_bytes()) {
                continue;
            }
            let claude = variables
                .find_map(|v| std::str::from_utf8(v).ok()?.strip_prefix("CLAUDE_PID="))
                .and_then(|p| p.parse::<i32>().ok());
            // Claude Code reads the file, but not as its own output.
            let writes = |end: &String| {
                [1, 2].iter().any(|fd| {
                    let to = std::fs::read_link(format!("/proc/{pid}/fd/{fd}"));
                    to.is_ok_and(|to| to.to_string_lossy().ends_with(end.as_str()))
                })
            };
            let is_task = claude != Some(pid) && self.output.as_ref().is_some_and(writes);
            // What outlived its shell, or has left it. Servers of tools are in the session of
            // Claude Code, and commands that it runs in one whose first process is its child.
            let left = || {
                let started = boot + process.start * 10;
                let first = stat(process.session);
                self.detached
                    && started >= since - 1000
                    && !taken.contains(&process.session)
                    && claude != Some(process.session)
                    && !first.is_some_and(|(_, parent)| claude == Some(parent))
            };
            if is_task || known.contains(&process.session) || left() {
                found.push(process);
            }
        }
        found
    }

    /// Where there is no /proc. It takes a while, but not often.
    fn ask_lsof(&self) -> Option<Vec<Process>> {
        let output = self.output.as_ref().filter(|o| o.starts_with('/'))?;
        let out = Command::new("lsof")
            .args(["-w", "-t", "-a", "-d", "1,2", "--", output])
            .output()
            .ok()?;
        let numbers = String::from_utf8_lossy(&out.stdout).into_owned();
        let numbers = numbers.lines().filter_map(|l| l.trim().parse().ok());
        Some(numbers.map(|pid| Process { pid, start: 0, session: 0 }).collect())
    }
}

/// Milliseconds since the machine started.
fn uptime() -> i64 {
    let text = std::fs::read_to_string("/proc/uptime").unwrap_or_default();
    let seconds = text.split(' ').next().and_then(|t| t.parse::<f64>().ok());
    (seconds.unwrap_or(0.0) * 1000.0) as i64
}

/// What a process had in its environment when it started, if it is the same user's. While it
/// becomes another program there is nothing for a moment. One that still runs must not count as
/// ended for that.
pub fn variables(pid: i32) -> Option<Vec<u8>> {
    let read = || std::fs::read(format!("/proc/{pid}/environ")).ok();
    let mut found = read()?;
    for _ in 0..3 {
        if !found.is_empty() {
            break;
        }
        std::thread::sleep(std::time::Duration::from_micros(200));
        found = read()?;
    }
    Some(found)
}

impl Process {
    /// When it began, as `now` counts. `None` where that cannot be found out.
    pub fn since(&self, now: i64) -> Option<i64> {
        (self.start > 0).then(|| now - uptime() + self.start * 10)
    }

    pub fn is_there(&self) -> bool {
        if self.start == 0 {
            return rustix::process::Pid::from_raw(self.pid)
                .is_some_and(|p| rustix::process::test_kill_process(p).is_ok());
        }
        stat(self.pid).is_some_and(|(now, _)| now.start == self.start)
    }
}

/// What is around a call of `cfork`, as far as it tells who made it.
#[derive(Clone, Debug, Default, Serialize, Deserialize)]
pub struct Around {
    /// The command lines of the processes that started this one, nearest first.
    pub lines: Vec<String>,
    /// Whether those go all the way to the harness. They don't if one of them has ended: then the
    /// next one is the first process of the machine, or of the person.
    pub whole: bool,
    /// This process and those.
    pub inside: Vec<Process>,
    /// The other shells that the harness has started and that run now, of any session.
    pub others: Vec<Given>,
}

/// A shell of the harness, with what it was given to run.
#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct Given {
    pub process: Process,
    pub line: String,
    /// Claude Code's, which changes with `/clear`. `None` where that cannot be found out.
    pub session: Option<String>,
}

impl Given {
    /// Claude Code has each command run by `eval`, which its hooks and servers do without.
    pub fn is_shell(&self) -> bool {
        self.line.contains("eval ")
    }
}

impl Around {
    pub fn look(harness: Option<i32>) -> Around {
        let table = if like_macos() { ask_ps() } else { vec![] };
        let find = |pid: i32| -> Option<(Process, i32, String)> {
            if like_macos() {
                return table.iter().find(|p| p.0.pid == pid).cloned();
            }
            let (process, parent) = stat(pid)?;
            Some((process, parent, line(pid)))
        };
        let mut out = Around::default();
        out.inside.extend(find(std::process::id() as i32).map(|p| p.0));
        let mut next = rustix::process::getppid().map(|p| p.as_raw_nonzero().get());
        // Make in make in a script of a package: that can be many, but not endless.
        while let Some(pid) =
            next.filter(|p| *p > 0 && Some(*p) != harness && out.lines.len() < 200)
        {
            let Some((process, parent, line)) = find(pid) else { break };
            out.lines.push(line);
            out.inside.push(process);
            next = Some(parent);
        }
        out.whole = harness.is_some() && next == harness;
        // Started by the harness itself: then none of its shells matters.
        let Some(harness) = harness.filter(|_| !(out.whole && out.lines.is_empty())) else {
            return out;
        };
        let all: Vec<Given> = if like_macos() {
            let of = table.into_iter().filter(|p| p.1 == harness);
            of.map(|(process, _, line)| Given { process, line, session: None }).collect()
        } else {
            children(harness).into_iter().filter_map(given).collect()
        };
        let other = |g: &Given| g.is_shell() && !out.inside.iter().any(|p| p.pid == g.process.pid);
        out.others = all.into_iter().filter(other).collect();
        out
    }
}

/// All processes with their parents and command lines, where there is no /proc. That takes a
/// while, so it is asked once for all of them.
fn ask_ps() -> Vec<(Process, i32, String)> {
    // One `-o` each: on macOS all that comes after the first `=` is a title.
    let out =
        Command::new("ps").args(["-axww", "-o", "pid=", "-o", "ppid=", "-o", "args="]).output();
    let text = out.map(|o| o.stdout).unwrap_or_default();
    let read = |line: &[u8]| {
        let line = String::from_utf8_lossy(&unescaped(line)).into_owned();
        let (pid, rest) = line.trim_start().split_once(' ')?;
        let (parent, args) = rest.trim_start().split_once(' ')?;
        let process = Process { pid: pid.parse().ok()?, start: 0, session: 0 };
        Some((process, parent.parse().ok()?, args.trim_start().to_string()))
    };
    text.split(|b| *b == b'\n').filter_map(read).collect()
}

/// macOS shows the end of a line as `\012`, and whatever is not ASCII in the same way.
fn unescaped(text: &[u8]) -> Vec<u8> {
    let mut out = Vec::with_capacity(text.len());
    let mut rest = text;
    while let Some((&first, after)) = rest.split_first() {
        let digits = after.get(..3).filter(|d| first == b'\\' && d[0] < b'4');
        let digits = digits.filter(|d| d.iter().all(|b| (b'0'..b'8').contains(b)));
        rest = match digits {
            Some(d) => {
                out.push(d.iter().fold(0u8, |n, b| n.wrapping_mul(8).wrapping_add(b - b'0')));
                &after[3..]
            }
            None => {
                out.push(first);
                after
            }
        };
    }
    out
}

/// What a process was started with. Empty for a moment while it becomes another program.
pub fn line(pid: i32) -> String {
    let line = std::fs::read(format!("/proc/{pid}/cmdline")).unwrap_or_default();
    let words = line.split(|b| *b == 0).map(String::from_utf8_lossy);
    words.collect::<Vec<_>>().join(" ")
}

pub fn given(pid: i32) -> Option<Given> {
    // Whoever reads this just when the process becomes another program gets the beginning of one
    // line and the end of the other.
    let mut before = line(pid);
    for _ in 0..4 {
        let given = Given { process: stat(pid)?.0, session: session_of(pid), line: line(pid) };
        if given.line == before {
            return Some(given);
        }
        before = given.line;
    }
    None
}

/// Claude Code's session that a process belongs to.
pub fn session_of(pid: i32) -> Option<String> {
    let all = variables(pid)?;
    let mut all = all.split(|b| *b == 0).filter_map(|v| std::str::from_utf8(v).ok());
    all.find_map(|v| v.strip_prefix("CLAUDE_CODE_SESSION_ID=")).map(String::from)
}

pub fn processes() -> Vec<Process> {
    let Ok(all) = std::fs::read_dir("/proc") else { return vec![] };
    let numbers = all.flatten().filter_map(|e| e.file_name().to_str()?.parse::<i32>().ok());
    numbers.filter_map(|pid| Some(stat(pid)?.0)).collect()
}

/// The processes that this one has started. Each of its threads has its own.
pub fn children(pid: i32) -> Vec<i32> {
    let Ok(threads) = std::fs::read_dir(format!("/proc/{pid}/task")) else { return vec![] };
    let of = |t: std::fs::DirEntry| std::fs::read_to_string(t.path().join("children")).ok();
    let all: Vec<String> = threads.flatten().filter_map(of).collect();
    all.iter().flat_map(|l| l.split_whitespace()).filter_map(|p| p.parse().ok()).collect()
}

/// A process that has not ended, and its parent.
pub fn stat(pid: i32) -> Option<(Process, i32)> {
    let line = std::fs::read_to_string(format!("/proc/{pid}/stat")).ok()?;
    // The name before this may have anything in it.
    let rest: Vec<&str> = line.rsplit_once(") ")?.1.split(' ').collect();
    let number = |i: usize| rest.get(i)?.parse::<i64>().ok();
    if matches!(*rest.first()?, "Z" | "X") {
        return None;
    }
    let process = Process { pid, start: number(19)?, session: number(3)? as i32 };
    Some((process, number(1)? as i32))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_process_is_not_a_later_one_with_its_number() {
        if like_macos() {
            return;
        }
        let (me, _) = stat(std::process::id() as i32).unwrap();
        assert!(me.is_there());
        assert!(!Process { start: me.start - 1, ..me }.is_there());
    }

    #[test]
    fn both_ways_find_the_parent() {
        let around = Around::look(None);
        let [line, ..] = &around.lines[..] else { panic!("no parent") };
        assert!(!around.whole);
        let parent = rustix::process::getppid().unwrap().as_raw_nonzero().get();
        let near = Around::look(Some(parent));
        assert!(near.whole && near.lines.is_empty() && near.others.is_empty());
        let words = |l: &str| l.split_whitespace().map(String::from).collect::<Vec<_>>();
        let found = ask_ps().into_iter().find(|p| p.0.pid == parent);
        if let Some((_, _, other)) = found {
            assert_eq!(words(&other), words(line));
        }
    }

    #[test]
    fn what_ps_makes_of_a_line() {
        let plain = |t: &str| String::from_utf8(unescaped(t.as_bytes())).unwrap();
        assert_eq!(plain("./a.sh\\012# cfork agent x"), "./a.sh\n# cfork agent x");
        assert_eq!(plain("gr\\303\\274n \\9 \\01"), "gr\u{fc}n \\9 \\01");
        assert_eq!(plain("a\\"), "a\\");
    }

    #[test]
    fn lsof_tells_who_writes_to_a_file() {
        if Command::new("lsof").arg("-v").output().is_err() {
            return;
        }
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().canonicalize().unwrap().join("task.output");
        let file = std::fs::File::create(&path).unwrap();
        let mut child = Command::new("sleep").arg("60").stdout(file).spawn().unwrap();
        let running = Running::new(Some(path.display().to_string()), false, 0);
        let pids = || running.ask_lsof().unwrap().iter().map(|p| p.pid).collect::<Vec<_>>();
        assert_eq!(pids(), [child.id() as i32]);
        child.kill().unwrap();
        child.wait().unwrap();
        assert!(pids().is_empty());
    }
}
