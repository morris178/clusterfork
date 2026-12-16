//! Whether a command that an agent left running still runs.
//!
//! Claude Code tells the agent when a background command is done or was stopped, but in the
//! middle of a turn it tells no hook, and what was started with `&` it does not follow at all.
//! So this looks at the processes. Claude Code gives each shell a session of its own, which stays
//! the session of what it started when the shell is gone, and its background shells write to a
//! file named after the task.

use serde::{Deserialize, Serialize};
use std::collections::BTreeSet;
use std::path::Path;
use std::process::Command;

/// After so long without a sign of life nobody knows whether it still ran when a file changed:
/// the daemon was away, or the processes cannot be seen.
const SURE_FOR: i64 = 5000;

/// A process, and not a later one with its number.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
struct Process {
    pid: i32,
    /// In hundredths of a second since the machine started. 0 where that cannot be found out.
    start: i64,
    /// Number of its session.
    session: i32,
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
            self.processes = if Path::new("/proc/self/stat").exists() {
                self.find(agent, since, taken, now)
            } else {
                self.ask_lsof()?
            };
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
        let uptime = std::fs::read_to_string("/proc/uptime").unwrap_or_default();
        let uptime = uptime.split(' ').next().and_then(|t| t.parse::<f64>().ok()).unwrap_or(0.0);
        let mine = format!("CLAUDE_CODE_SESSION_ID={agent}");
        let ours = std::process::id() as i32;
        let known: BTreeSet<i32> = self.sessions().collect();
        let mut found = Vec::new();
        for pid in numbers.filter(|p| *p != ours) {
            // Only those of the same user can be read.
            let Ok(variables) = std::fs::read(format!("/proc/{pid}/environ")) else { continue };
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
                let started = now - (uptime * 1000.0) as i64 + process.start * 10;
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
        let out =
            Command::new("lsof").args(["-t", "-a", "-d", "1,2", "--", output]).output().ok()?;
        let numbers = String::from_utf8_lossy(&out.stdout).into_owned();
        let numbers = numbers.lines().filter_map(|l| l.trim().parse().ok());
        Some(numbers.map(|pid| Process { pid, start: 0, session: 0 }).collect())
    }
}

impl Process {
    fn is_there(&self) -> bool {
        if self.start == 0 {
            return rustix::process::Pid::from_raw(self.pid)
                .is_some_and(|p| rustix::process::test_kill_process(p).is_ok());
        }
        stat(self.pid).is_some_and(|(now, _)| now.start == self.start)
    }
}

/// The command lines of the processes that started this one, nearest first, and whether they go
/// all the way to the harness. They don't if one of them has ended: then the next one is the
/// first process of the machine, or of the person.
pub fn started_by(harness: Option<i32>) -> (Vec<String>, bool) {
    let mut next = rustix::process::getppid().map(|p| p.as_raw_nonzero().get());
    let mut out = Vec::new();
    // Make in make in a script of a package: that can be many, but not endless.
    while let Some(pid) = next.filter(|p| *p > 0 && Some(*p) != harness && out.len() < 200) {
        let found = match stat(pid) {
            Some((_, parent)) => {
                let line = std::fs::read(format!("/proc/{pid}/cmdline")).unwrap_or_default();
                let words = line.split(|b| *b == 0).map(String::from_utf8_lossy);
                Some((parent, words.collect::<Vec<_>>().join(" ")))
            }
            None => ask_ps(pid),
        };
        let Some((parent, line)) = found else { break };
        out.push(line);
        next = Some(parent);
    }
    (out, harness.is_some() && next == harness)
}

/// Where there is no /proc.
fn ask_ps(pid: i32) -> Option<(i32, String)> {
    let pid = pid.to_string();
    let out = Command::new("ps").args(["-ww", "-o", "ppid=", "-o", "args=", "-p", &pid]).output();
    let text = String::from_utf8_lossy(&out.ok()?.stdout).into_owned();
    let (parent, line) = text.trim().split_once(' ')?;
    // macOS shows the end of a line like this.
    Some((parent.parse().ok()?, line.replace("\\012", "\n")))
}

/// A process that has not ended, and its parent.
fn stat(pid: i32) -> Option<(Process, i32)> {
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
        if !Path::new("/proc/self/stat").exists() {
            return;
        }
        let (me, _) = stat(std::process::id() as i32).unwrap();
        assert!(me.is_there());
        assert!(!Process { start: me.start - 1, ..me }.is_there());
    }

    #[test]
    fn both_ways_find_the_parent() {
        let (lines, whole) = started_by(None);
        let [line, ..] = &lines[..] else { panic!("no parent") };
        assert!(!whole);
        let parent = rustix::process::getppid().unwrap().as_raw_nonzero().get();
        assert_eq!(started_by(Some(parent)), (vec![], true));
        if Command::new("ps").arg("-V").output().is_ok() {
            let words = |l: &str| l.split_whitespace().map(String::from).collect::<Vec<_>>();
            assert_eq!(words(&ask_ps(parent).unwrap().1), words(line));
        }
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
