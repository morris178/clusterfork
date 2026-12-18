//! A project-wide budget for test processes. Get a place before taking a
//! build directory. Never wait with the daemon or the build allocator locked.
use crate::repo::Repo;
use crate::running::{self, Process};
use crate::util;
use anyhow::{Context, Result, ensure};
use serde::{Deserialize, Serialize};
use std::fs::{self, File};
use std::path::{Path, PathBuf};
use std::time::Duration;

#[derive(Clone, Serialize, Deserialize)]
pub struct Job {
    owner: Process,
    pub by: String,
    pub view: String,
    requested: i64,
    pub started: Option<i64>,
}

impl Job {
    fn quick(&self) -> bool {
        self.view.starts_with("quick-")
    }

    pub fn describe(&self) -> String {
        let state = if self.started.is_some() { "running" } else { "waiting" };
        let since = self.started.unwrap_or(self.requested);
        format!("{} {state} {} for {}s", self.by, self.view, (util::now_ms() - since).max(0) / 1000)
    }
}

/// Prefer the unrepresented kind when a slot opens. Either kind may borrow
/// spare slots. FIFO within each kind, skipping views that already have a user.
fn next(jobs: &[Job], limit: usize) -> Option<usize> {
    let running = || jobs.iter().filter(|j| j.started.is_some());
    if running().count() >= limit {
        return None;
    }
    let eligible = jobs
        .iter()
        .enumerate()
        .filter(|(_, job)| job.started.is_none() && !running().any(|r| r.view == job.view));
    eligible.min_by_key(|(_, job)| running().any(|r| r.quick() == job.quick())).map(|(i, _)| i)
}

pub fn command(repo: &Repo) -> Option<String> {
    repo.text(&["config", "--local", "cfork.sharedCheck"]).ok().filter(|s| !s.is_empty())
}

fn budget(repo: &Repo) -> Result<Option<usize>> {
    let Ok(value) = repo.text(&["config", "--local", "cfork.checkJobs"]) else {
        return Ok(command(repo).map(|_| 2));
    };
    let n: usize = value.parse().context("cfork.checkJobs must be a positive number")?;
    ensure!(n > 0, "cfork.checkJobs must be a positive number");
    Ok(Some(n))
}

fn directory(repo: &Repo) -> PathBuf {
    repo.views().join(".checks")
}

/// Serialize only the short read/modify/write, not a check. A crashed process
/// cannot keep a slot. The start time distinguishes reused process IDs.
fn queue(dir: &Path) -> Result<(File, Vec<Job>)> {
    let lock = File::options().create(true).truncate(false).write(true).open(dir.join("lock"))?;
    lock.lock()?;
    let mut jobs: Vec<Job> = match fs::read(dir.join("jobs")) {
        Ok(bytes) => serde_json::from_slice(&bytes)?,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Vec::new(),
        Err(e) => return Err(e.into()),
    };
    jobs.retain(|j| j.owner.is_there());
    Ok((lock, jobs))
}

fn save(dir: &Path, jobs: &[Job]) -> Result<()> {
    let file = tempfile::NamedTempFile::new_in(dir)?;
    serde_json::to_writer(&file, jobs)?;
    file.persist(dir.join("jobs"))?;
    Ok(())
}

pub fn active(repo: &Repo) -> Result<Vec<Job>> {
    let dir = directory(repo);
    if !dir.is_dir() {
        return Ok(vec![]);
    }
    Ok(queue(&dir)?.1)
}

/// Called while the build allocator is locked. No new validator can
/// claim a build directory between checking the queue and clearing its log.
pub fn clear_receipt(repo: &Repo) -> Result<()> {
    let dir = directory(repo);
    if !dir.is_dir() {
        return Ok(());
    }
    let (_lock, jobs) = queue(&dir)?;
    if !jobs.iter().any(|j| j.view == "shared") {
        for name in ["result.json", "shared.log"] {
            match fs::remove_file(dir.join(name)) {
                Err(e) if e.kind() != std::io::ErrorKind::NotFound => return Err(e.into()),
                _ => {}
            }
        }
    }
    Ok(())
}

pub struct Permit {
    dir: PathBuf,
    owner: Process,
}

impl Permit {
    pub fn take(
        repo: &Repo,
        view: &str,
        who: &str,
        watch: crate::output::Watch<'_>,
    ) -> Result<Option<Self>> {
        let Some(limit) = budget(repo)? else { return Ok(None) };
        let nested = std::env::var_os("CFORK_COPY")
            .is_some_and(|p| crate::builds::is_kept(repo, Path::new(&p)));
        ensure!(
            !nested,
            "a nested check could wait for its own slot. Run the command directly in this copy"
        );
        let dir = directory(repo);
        fs::create_dir_all(&dir)?;
        let pid = std::process::id() as i32;
        let owner =
            running::stat(pid).map(|p| p.0).unwrap_or(Process { pid, start: 0, session: 0 });
        let permit = Self { dir, owner };
        let by = who.split_once(", who runs").map_or("landing", |(name, _)| name);
        let mut told = String::new();
        loop {
            let (_lock, mut jobs) = queue(&permit.dir)?;
            let mut changed = false;
            if !jobs.iter().any(|j| j.owner == owner) {
                jobs.push(Job {
                    owner,
                    by: by.into(),
                    view: view.into(),
                    requested: util::now_ms(),
                    started: None,
                });
                changed = true;
            }
            // Admit in order, even if a newer caller polls first.
            while let Some(i) = next(&jobs, limit) {
                jobs[i].started = Some(util::now_ms());
                changed = true;
            }
            if changed {
                save(&permit.dir, &jobs)?;
            }
            if jobs.iter().any(|j| j.owner == owner && j.started.is_some()) {
                return Ok(Some(permit));
            }
            let busy = jobs
                .iter()
                .filter(|j| j.started.is_some())
                .map(|j| format!("{} ({})", j.by, j.view))
                .collect::<Vec<_>>()
                .join(", ");
            drop(_lock);
            if told != busy {
                eprintln!("cfork: waiting for {busy}");
                told = busy;
            }
            std::thread::sleep(Duration::from_millis(100));
            watch()?;
        }
    }
}

impl Drop for Permit {
    fn drop(&mut self) {
        if let Ok((_lock, mut jobs)) = queue(&self.dir) {
            jobs.retain(|j| j.owner != self.owner);
            if let Err(e) = save(&self.dir, &jobs) {
                eprintln!("cfork: releasing check slot: {e}");
            }
        }
    }
}
