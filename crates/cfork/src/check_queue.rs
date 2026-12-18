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

/// Published while holding the queue lock. Only the participants already
/// registered at publication can collect this result.
#[derive(Clone, Copy, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Delivery {
    Ran,
    Reused,
    Interrupted,
}

/// Immutable identity of a running validator. No environment or command
/// contents are written to the queue.
#[derive(Clone, PartialEq, Serialize, Deserialize)]
pub struct Running {
    pub tree: String,
    pub log: String,
    pub pos: u64,
    owner: Process,
}

pub struct Turn {
    pub round: u64,
    pub overlap: bool,
    pub delivery: Option<Delivery>,
    pub follow_up: bool,
}

#[derive(Clone, Serialize, Deserialize)]
pub struct Job {
    owner: Process,
    pub by: String,
    pub view: String,
    requested: i64,
    pub started: Option<i64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    delivery: Option<Delivery>,
    /// Even rounds start a batch, odd rounds are its single follow-up.
    /// Two adjacent rounds use separate build directories and receipts.
    #[serde(default)]
    round: u64,
    #[serde(default)]
    follow_up: bool,
    #[serde(default)]
    overlap: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    running: Option<Running>,
    /// The early follow-up may finish before a subscriber consumes the first.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    early: Option<Delivery>,
    /// A subscriber to one live validator. Never promoted to a worker.
    #[serde(default)]
    join_only: bool,
    /// Filled by active() for status only.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    joining: Option<String>,
}

impl Job {
    fn shared_worker(&self) -> bool {
        self.view == "shared" && self.started.is_some()
    }

    fn quick(&self) -> bool {
        self.view.starts_with("quick-")
    }

    pub fn describe(&self) -> String {
        let state = if self.delivery.is_some() {
            "collecting"
        } else if self.started.is_some() && self.overlap {
            if self.follow_up { "running early follow-up for" } else { "running next batch for" }
        } else if self.started.is_some() {
            "running"
        } else if self.joining.is_some() {
            "joining"
        } else {
            "waiting"
        };
        let since = self.started.unwrap_or(self.requested);
        let worker = self.joining.as_ref().map(|name| format!(" by {name}")).unwrap_or_default();
        format!(
            "{} {state} {}{worker} for {}s",
            self.by,
            self.view,
            (util::now_ms() - since).max(0) / 1000
        )
    }
}

/// Prefer the unrepresented kind when a slot opens. Either kind may borrow
/// spare slots. FIFO within each kind, skipping views that already have a user.
fn next(jobs: &[Job], limit: usize) -> Option<usize> {
    let running = || jobs.iter().filter(|j| j.started.is_some());
    if running().count() >= limit {
        return None;
    }
    // Readers need the published receipt until they have opened its log
    // and decided whether to participate in the single follow-up. They use
    // no build slot, so other checks and landings can proceed meanwhile.
    let collecting = jobs.iter().any(|j| j.delivery.is_some());
    let eligible = jobs.iter().enumerate().filter(|(_, job)| {
        job.started.is_none()
            && !job.join_only
            && !(job.view == "shared" && collecting)
            && !running().any(|r| r.view == job.view)
    });
    eligible.min_by_key(|(_, job)| running().any(|r| r.quick() == job.quick())).map(|(i, _)| i)
}

pub fn command(repo: &Repo) -> Option<String> {
    repo.text(&["config", "--local", "cfork.sharedCheck"]).ok().filter(|s| !s.is_empty())
}

pub(crate) fn budget(repo: &Repo) -> Result<Option<usize>> {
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
    let mut lost_worker = false;
    jobs.retain(|j| {
        let alive = j.owner.is_there();
        lost_worker |= !alive && j.shared_worker();
        alive
    });
    if lost_worker {
        // Keep a finished early result pinned if the original worker
        // dies before publishing. Or reattach stranded subscribers to
        // the survivor, before admitting any replacement worker.
        let survivor =
            jobs.iter().find(|j| j.shared_worker()).map(|j| (j.round, j.overlap, j.follow_up));
        for job in jobs
            .iter_mut()
            .filter(|j| j.view == "shared" && j.started.is_none() && j.delivery.is_none())
        {
            if job.join_only {
                if survivor.is_none_or(|(round, _, _)| round != job.round) {
                    job.delivery = Some(Delivery::Interrupted);
                }
            } else if let Some(early) = job.early.take() {
                job.delivery = Some(early);
                job.round += 1;
                job.follow_up = true;
                job.overlap = true;
            } else if let Some((round, overlap, follow_up)) = survivor {
                // A failed new batch must not take the older batch's result.
                if job.round <= round || !follow_up {
                    job.round = round;
                    job.overlap = overlap;
                    job.follow_up |= follow_up;
                }
            }
        }
    }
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
    let (_, mut jobs) = queue(&dir)?;
    let workers: Vec<_> = jobs
        .iter()
        .filter(|j| j.shared_worker())
        .map(|j| (j.round, j.by.clone(), j.follow_up))
        .collect();
    for job in jobs
        .iter_mut()
        .filter(|j| j.view == "shared" && j.started.is_none() && j.delivery.is_none())
    {
        if let Some((_, name, follow_up)) = workers.iter().find(|w| w.0 == job.round) {
            job.joining = Some(name.clone());
            job.follow_up |= follow_up;
        }
    }
    Ok(jobs)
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
        for name in ["result.json", "shared.log", "overlap/result.json", "overlap/shared.log"] {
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
    limit: usize,
    missed: Option<Running>,
}

impl Permit {
    pub fn take(
        repo: &Repo,
        view: &str,
        who: &str,
        watch: crate::output::Watch<'_>,
    ) -> Result<Option<Self>> {
        let Some(limit) = budget(repo)? else { return Ok(None) };
        let by = who.split_once(", who runs").map_or("landing", |(name, _)| name);
        let permit = Self::register(repo, view, by, limit, None)?;
        permit.wait(watch)?;
        Ok(Some(permit))
    }

    pub fn shared(repo: &Repo, by: &str, only: Option<(&str, &str)>) -> Result<Self> {
        let limit = budget(repo)?.context("cfork.sharedCheck changed")?;
        Self::register(repo, "shared", by, limit, only)
    }

    fn register(
        repo: &Repo,
        view: &str,
        by: &str,
        limit: usize,
        only: Option<(&str, &str)>,
    ) -> Result<Self> {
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
        let (_lock, mut jobs) = queue(&dir)?;
        // Join the primary of the newest batch when two workers coexist.
        // A late caller can only open a new batch after proving a miss.
        let worker = jobs
            .iter()
            .filter(|j| view == "shared" && j.shared_worker())
            .filter(|j| {
                only.is_none_or(|(tree, log)| {
                    j.running.as_ref().is_some_and(|r| r.tree == tree && r.log == log)
                })
            })
            .max_by_key(|j| (j.round / 2, j.round.is_multiple_of(2)));
        ensure!(
            only.is_none() || worker.is_some(),
            "no shared check is running on the current tree. No check started. After a failure in other work, a plain landing tests your commit."
        );
        let round = worker.map_or(0, |j| j.round);
        let overlap = worker.is_some_and(|j| j.overlap);
        let exhausted = worker.is_some_and(|j| j.early.is_some());
        jobs.push(Job {
            owner,
            by: by.into(),
            view: view.into(),
            requested: util::now_ms(),
            started: None,
            delivery: None,
            round,
            follow_up: exhausted,
            overlap,
            running: None,
            early: None,
            join_only: only.is_some(),
            joining: None,
        });
        save(&dir, &jobs)?;
        Ok(Self { dir, owner, limit, missed: None })
    }

    pub fn running(&self) -> Result<Option<Running>> {
        if self.limit < 2 {
            return Ok(None);
        }
        let (_, jobs) = queue(&self.dir)?;
        let round = jobs.iter().find(|j| j.owner == self.owner).context("check left queue")?.round;
        Ok(jobs
            .into_iter()
            .find(|j| j.shared_worker() && j.round == round && j.early.is_none())
            .and_then(|j| j.running))
    }

    pub fn testing(&self, tree: &str, log: &str, pos: u64) -> Result<()> {
        let (_lock, mut jobs) = queue(&self.dir)?;
        let me = jobs.iter_mut().find(|j| j.owner == self.owner).context("check left queue")?;
        me.running = Some(Running { tree: tree.into(), log: log.into(), pos, owner: self.owner });
        save(&self.dir, &jobs)
    }

    pub fn missed(&mut self, running: Running) {
        self.missed = Some(running);
    }

    /// The caller has proved that its edits are absent from this particular
    /// worker's tree. Never get in front of an eligible quick check or landing.
    fn try_overlap(&self, jobs: &mut [Job]) -> bool {
        let Some(missed) = &self.missed else { return false };
        let Some(worker) = jobs
            .iter()
            .find(|j| j.shared_worker() && j.running.as_ref() == Some(missed) && j.early.is_none())
        else {
            return false;
        };
        let round = worker.round;
        let next = round + 1;
        let join = jobs.iter().any(|j| j.shared_worker() && j.round == next);
        // A pending caller may be waiting for this same next round.
        // Never displace a reader or take a third shared slot.
        let free = jobs.iter().filter(|j| j.started.is_some()).count() < self.limit
            && !jobs.iter().any(|j| {
                j.view == "shared" && j.round != round && (j.round != next || j.delivery.is_some())
            });
        let defer = !join && !free;
        // A primary will offer the usual follow-up if it ends first. A
        // follow-up cannot, so enqueue proven new work for the next batch
        // even if another check is using the slot when this worker ends.
        if defer && !worker.follow_up {
            return false;
        }
        let Some(me) = jobs.iter_mut().find(|j| {
            j.owner == self.owner
                && (j.round == round || (!defer && j.round == next && !j.overlap))
                && j.started.is_none()
                && j.delivery.is_none()
                && !j.follow_up
                && j.early.is_none()
        }) else {
            return false;
        };
        me.round = next;
        me.overlap = !defer;
        me.follow_up = !next.is_multiple_of(2);
        if !join && !defer {
            me.started = Some(util::now_ms());
        }
        true
    }

    pub fn wait(&self, watch: crate::output::Watch<'_>) -> Result<Turn> {
        let mut told = String::new();
        loop {
            let (_lock, mut jobs) = queue(&self.dir)?;
            let mut changed = false;
            // Admit in order, even if a newer caller polls first.
            while let Some(i) = next(&jobs, self.limit) {
                if jobs[i].view == "shared" {
                    // No worker or reader remains. Batch any new requests
                    // with the subscribers waiting for their follow-up.
                    let round =
                        jobs.iter().filter(|j| j.follow_up).map(|j| j.round | 1).max().unwrap_or(0);
                    for job in jobs.iter_mut().filter(|j| j.view == "shared") {
                        job.round = round;
                        job.overlap = false;
                        job.follow_up = round != 0;
                    }
                }
                jobs[i].started = Some(util::now_ms());
                changed = true;
            }
            changed |= self.try_overlap(&mut jobs);
            if changed {
                save(&self.dir, &jobs)?;
            }
            let me = jobs.iter().find(|j| j.owner == self.owner).context("check left queue")?;
            ensure!(
                !me.join_only
                    || me.delivery.is_some()
                    || jobs.iter().any(|j| j.shared_worker() && j.round == me.round),
                "the shared validation ended without a result"
            );
            if me.started.is_some() || me.delivery.is_some() {
                return Ok(Turn {
                    round: me.round,
                    delivery: me.delivery,
                    follow_up: me.follow_up,
                    overlap: me.overlap,
                });
            }
            let busy = if me.view == "shared"
                && let Some(worker) = jobs.iter().find(|j| j.shared_worker() && j.round == me.round)
            {
                format!("joining shared validation by {}", worker.by)
            } else {
                let names = jobs
                    .iter()
                    .filter(|j| j.started.is_some())
                    .map(|j| format!("{} ({})", j.by, j.view))
                    .collect::<Vec<_>>()
                    .join(", ");
                if names.is_empty() { String::new() } else { format!("waiting for {names}") }
            };
            drop(_lock);
            if told != busy && !busy.is_empty() {
                eprintln!("cfork: {busy}");
                told = busy;
            }
            std::thread::sleep(Duration::from_millis(100));
            watch()?;
        }
    }

    /// Finish one generation atomically. A caller arriving after this point
    /// cannot take a stale result. A dead worker leaves no published result.
    pub fn publish(&self, delivery: Delivery) -> Result<()> {
        let (_lock, mut jobs) = queue(&self.dir)?;
        let worker = jobs
            .iter()
            .find(|j| j.owner == self.owner && j.started.is_some() && j.view == "shared")
            .context("lost shared check slot")?;
        let round = worker.round;
        let worker_overlap = worker.overlap;
        let follow_up = worker.follow_up;
        for job in jobs.iter_mut().filter(|j| j.view == "shared") {
            if job.round == round {
                job.overlap = worker_overlap;
                job.started = None;
                job.running = None;
                job.delivery = Some(delivery);
                job.follow_up |= follow_up;
            } else if follow_up && job.round + 1 == round {
                // Pin only for the preceding primary, never the next batch.
                job.early = Some(delivery);
            }
        }
        save(&self.dir, &jobs)
    }

    pub fn follow_up(&self) -> Result<()> {
        let (_lock, mut jobs) = queue(&self.dir)?;
        let running = jobs.iter().find(|j| j.shared_worker()).map(|j| j.round);
        let me = jobs.iter_mut().find(|j| j.owner == self.owner).context("check left queue")?;
        ensure!(me.delivery.is_some() && !me.follow_up, "shared follow-up exhausted");
        me.delivery = me.early.take();
        me.round += 1;
        me.overlap = running == Some(me.round) || me.delivery.is_some();
        me.follow_up = true;
        save(&self.dir, &jobs)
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
