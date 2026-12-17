//! The durable log: SQLite in `.git/cfork/log.db`.
//!
//! `events` holds the engine's log, one row per event with a checksum chained to the row before,
//! `blobs` the raw bytes of every write. An event is committed and synced before anything it
//! causes reaches the working tree. `state.db` holds what may be lost: sessions, what each agent
//! has read, undelivered notes and a checkpoint of the working tree for process restarts.

use crate::measure::Measure;
use crate::relay::CFORK;
use crate::util;
use anyhow::{Context, Result, bail};
use cfork_core::{Event, Id};
use rusqlite::{Connection, OptionalExtension, params};
use serde::{Deserialize, Serialize, de::DeserializeOwned};
use std::path::Path;

/// Raised when the engine would compute something else from the same log.
const RULES: i64 = cfork_core::RULES_VERSION as i64;
const FORMAT: i64 = 1;

/// How an event came about; everything the engine does not need to know.
#[derive(Clone, Debug, Default, Serialize, Deserialize)]
pub struct Meta {
    pub time: i64,
    /// edit, write, mcp, shell, recovered, disk, git, cli; in the relay build request and run.
    pub how: String,
    /// The shell command, for `shell` and `run`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub detail: Option<String>,
    /// The harness's id of the tool call.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub call: Option<String>,
    /// First event of several tool calls inferred from one combined file.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub chain: Option<Id>,
    /// Hash of the bytes as written.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub raw: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub exec: Option<bool>,
    /// The author is inferred from circumstances.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub guess: bool,
    /// For an unattributed edit, names of the agents whose commands may have made it.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub may: Vec<String>,
}

/// What happened besides edits.
#[derive(Clone, Debug, Serialize, Deserialize)]
pub enum Entry {
    /// These edits are now part of `commit`.
    Landed {
        edits: Vec<Id>,
        commit: String,
        by: String,
    },
    /// These edits are the work of another branch from here on.
    Given {
        edits: Vec<Id>,
        to: String,
        by: String,
    },
    Head {
        commit: Option<String>,
    },
    Exec {
        file: u32,
        exec: bool,
        by: String,
    },
    Tell {
        from: String,
        to: String,
        text: String,
    },
}

pub struct BaseFile {
    pub path: String,
    pub oid: Option<String>,
    /// Set where the checked-out bytes differ from the Git object, because of filters.
    pub blob: Option<String>,
    pub exec: bool,
}

pub struct Epoch {
    /// Events count on from here, so that "e12" means one edit for good.
    pub first: Id,
    pub commit: Option<String>,
    /// Whether the log was written under the engine's current rules.
    pub current: bool,
    pub base: Vec<BaseFile>,
}

pub struct Store {
    log: Connection,
    soft: Connection,
    epoch: i64,
    last: String,
}

fn open(path: &Path, sync: &str) -> Result<Connection> {
    let c = Connection::open(path).with_context(|| path.display().to_string())?;
    c.busy_timeout(std::time::Duration::from_secs(5))?;
    c.query_row("PRAGMA journal_mode=WAL", [], |_| Ok(()))?;
    c.pragma_update(None, "synchronous", sync)?;
    Ok(c)
}

impl Store {
    pub fn open(dir: &Path) -> Result<Store> {
        let log = open(&dir.join("log.db"), "FULL")?;
        log.execute_batch(
            "CREATE TABLE IF NOT EXISTS meta(key TEXT PRIMARY KEY, value) WITHOUT ROWID;
             CREATE TABLE IF NOT EXISTS epochs(number INTEGER PRIMARY KEY, first INTEGER NOT NULL,
                 git TEXT, rules INTEGER NOT NULL, time INTEGER NOT NULL);
             CREATE TABLE IF NOT EXISTS base(epoch INTEGER NOT NULL, path TEXT NOT NULL, oid TEXT,
                 blob TEXT, exec INTEGER NOT NULL, PRIMARY KEY(epoch, path)) WITHOUT ROWID;
             CREATE TABLE IF NOT EXISTS events(epoch INTEGER NOT NULL, pos INTEGER NOT NULL,
                 event BLOB NOT NULL, meta BLOB NOT NULL, sum TEXT NOT NULL,
                 PRIMARY KEY(epoch, pos)) WITHOUT ROWID;
             CREATE TABLE IF NOT EXISTS journal(id INTEGER PRIMARY KEY, epoch INTEGER NOT NULL,
                 after INTEGER NOT NULL, time INTEGER NOT NULL, entry BLOB NOT NULL);
             CREATE TABLE IF NOT EXISTS blobs(hash TEXT PRIMARY KEY, bytes BLOB NOT NULL);",
        )?;
        let soft = open(&dir.join("state.db"), "NORMAL")?;
        soft.execute_batch(
            "CREATE TABLE IF NOT EXISTS state(key TEXT PRIMARY KEY, value BLOB NOT NULL) WITHOUT ROWID;
             CREATE TABLE IF NOT EXISTS measures(id INTEGER PRIMARY KEY, time INTEGER NOT NULL,
                 kind TEXT NOT NULL, agent TEXT NOT NULL, tool TEXT NOT NULL, path TEXT NOT NULL,
                 micros INTEGER NOT NULL, size INTEGER NOT NULL, detail TEXT NOT NULL);
             CREATE TABLE IF NOT EXISTS disk(path TEXT PRIMARY KEY, hash TEXT NOT NULL,
                 exec INTEGER NOT NULL) WITHOUT ROWID;",
        )?;
        let format: Option<i64> = log
            .query_row("SELECT value FROM meta WHERE key='format'", [], |r| r.get(0))
            .optional()?;
        match format {
            None => {
                log.execute("INSERT INTO meta VALUES('format', ?1)", [FORMAT])?;
            }
            Some(FORMAT) => {}
            Some(other) => bail!("this log has format {other}; this cfork reads format {FORMAT}"),
        }
        Ok(Store { log, soft, epoch: 0, last: String::new() })
    }

    // ---- the log ----

    /// Which log this is. Positions in one mean nothing in another.
    pub fn number(&self) -> i64 {
        self.epoch
    }

    pub fn begin_epoch(
        &mut self,
        first: Id,
        commit: Option<&str>,
        base: &[(BaseFile, Option<Vec<u8>>)],
    ) -> Result<()> {
        let tx = self.log.transaction()?;
        let number = self.epoch + 1;
        tx.execute(
            "INSERT INTO epochs VALUES(?1, ?2, ?3, ?4, ?5)",
            params![number, first as i64, commit, RULES, util::now_ms()],
        )?;
        {
            let mut add = tx.prepare("INSERT INTO base VALUES(?1, ?2, ?3, ?4, ?5)")?;
            let mut blob = tx.prepare("INSERT OR IGNORE INTO blobs VALUES(?1, ?2)")?;
            for (f, bytes) in base {
                add.execute(params![number, f.path, f.oid, f.blob, f.exec])?;
                if let (Some(hash), Some(bytes)) = (&f.blob, bytes) {
                    blob.execute(params![hash, bytes])?;
                }
            }
        }
        tx.commit()?;
        (self.epoch, self.last) = (number, String::new());
        Ok(())
    }

    pub fn epoch(&mut self) -> Result<Option<Epoch>> {
        let row = self.log.query_row(
            "SELECT number, first, git, rules FROM epochs ORDER BY number DESC LIMIT 1",
            [],
            |r| Ok((r.get(0)?, r.get::<_, i64>(1)? as Id, r.get(2)?, r.get::<_, i64>(3)?)),
        );
        let Some((number, first, commit, rules)) = row.optional()? else { return Ok(None) };
        self.epoch = number;
        let base = self.epoch_files()?;
        Ok(Some(Epoch { first, commit, current: rules == RULES, base }))
    }

    /// The current rules give the same files for this log as those it was written under.
    pub fn accept_rules(&self) -> Result<()> {
        self.log
            .execute("UPDATE epochs SET rules=?1 WHERE number=?2", params![RULES, self.epoch])?;
        Ok(())
    }

    /// Forgets what was written to the folder, so that whatever is in it counts as new.
    pub fn forget_disk(&self) -> Result<()> {
        self.soft.execute("DELETE FROM disk", [])?;
        self.forget("disk_position")?;
        Ok(())
    }

    /// What the current log starts from, in path order.
    pub fn epoch_files(&self) -> Result<Vec<BaseFile>> {
        let mut q = self
            .log
            .prepare("SELECT path, oid, blob, exec FROM base WHERE epoch=?1 ORDER BY path")?;
        let base = q.query_map([self.epoch], |r| {
            Ok(BaseFile { path: r.get(0)?, oid: r.get(1)?, blob: r.get(2)?, exec: r.get(3)? })
        })?;
        Ok(base.collect::<Result<_, _>>()?)
    }

    /// Adds events in one transaction. When this returns, they are on disk.
    pub fn append(
        &mut self,
        pos: Id,
        events: &[(&Event, &Meta)],
        blobs: &[(String, &[u8])],
    ) -> Result<()> {
        // A savepoint commits like a transaction on its own. Inside one patch it
        // leaves all files pending until the last one has also been accepted.
        #[cfg(feature = "relay")]
        let tx = self.log.savepoint()?;
        #[cfg(not(feature = "relay"))]
        let tx = self.log.transaction()?;
        let mut last = self.last.clone();
        {
            let mut blob = tx.prepare_cached("INSERT OR IGNORE INTO blobs VALUES(?1, ?2)")?;
            for (hash, bytes) in blobs {
                blob.execute(params![hash, bytes])?;
            }
            let mut add = tx.prepare_cached("INSERT INTO events VALUES(?1, ?2, ?3, ?4, ?5)")?;
            for (i, (event, meta)) in events.iter().enumerate() {
                let pos = pos + i as Id;
                let (event, meta) =
                    (rmp_serde::to_vec_named(event)?, rmp_serde::to_vec_named(meta)?);
                last = checksum(&last, pos, &event, &meta);
                add.execute(params![self.epoch, pos as i64, event, meta, last])?;
            }
        }
        tx.commit()?;
        self.last = last;
        Ok(())
    }

    /// A patch and its receipt must survive a restart together, also for a no-op
    /// and after landing starts a new epoch.
    #[cfg(feature = "relay")]
    pub fn patched(&self, id: &str) -> Result<bool> {
        Ok(self
            .log
            .query_row("SELECT EXISTS(SELECT 1 FROM meta WHERE key=?1)", [id], |r| r.get(0))?)
    }

    #[cfg(feature = "relay")]
    pub fn begin_patch(&self) -> Result<()> {
        Ok(self.log.execute_batch("BEGIN IMMEDIATE")?)
    }

    #[cfg(feature = "relay")]
    pub fn commit_patch(&self, id: &str) -> Result<()> {
        self.log.execute("INSERT INTO meta VALUES(?1, 1)", [id])?;
        Ok(self.log.execute_batch("COMMIT")?)
    }

    /// The caller reloads the model (including the checksum) before using it again.
    #[cfg(feature = "relay")]
    pub fn abort_patch(&self) -> Result<()> {
        Ok(self.log.execute_batch("ROLLBACK")?)
    }

    /// All events of the current epoch, with their checksums verified.
    pub fn events(&mut self) -> Result<Vec<(Event, Meta)>> {
        let mut q = self
            .log
            .prepare("SELECT pos, event, meta, sum FROM events WHERE epoch=?1 ORDER BY pos")?;
        let mut rows = q.query([self.epoch])?;
        let (mut out, mut last) = (Vec::new(), String::new());
        while let Some(r) = rows.next()? {
            let (pos, event, meta, sum): (i64, Vec<u8>, Vec<u8>, String) =
                (r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?);
            last = checksum(&last, pos as Id, &event, &meta);
            if last != sum || pos as usize != out.len() + 1 {
                bail!(
                    "the log is damaged at event {pos} of epoch {}. The files in the project \
                     are untouched; `{CFORK} eject` keeps them and puts the log aside",
                    self.epoch
                );
            }
            out.push((rmp_serde::from_slice(&event)?, rmp_serde::from_slice(&meta)?));
        }
        self.last = last;
        Ok(out)
    }

    pub fn blob(&self, hash: &str) -> Result<Vec<u8>> {
        let mut q = self.log.prepare_cached("SELECT bytes FROM blobs WHERE hash=?1")?;
        q.query_row([hash], |r| r.get(0)).with_context(|| format!("no stored bytes {hash}"))
    }

    pub fn note(&mut self, after: Id, entry: &Entry) -> Result<()> {
        self.log
            .prepare_cached(
                "INSERT INTO journal(epoch, after, time, entry) VALUES(?1, ?2, ?3, ?4)",
            )?
            .execute(params![
                self.epoch,
                after as i64,
                util::now_ms(),
                rmp_serde::to_vec_named(entry)?
            ])?;
        Ok(())
    }

    pub fn journal(&self) -> Result<Vec<(Id, i64, Entry)>> {
        let mut q = self
            .log
            .prepare("SELECT after, time, entry FROM journal WHERE epoch=?1 ORDER BY id")?;
        let mut rows = q.query([self.epoch])?;
        let mut out = Vec::new();
        while let Some(r) = rows.next()? {
            let entry: Vec<u8> = r.get(2)?;
            out.push((r.get::<_, i64>(0)? as Id, r.get(1)?, rmp_serde::from_slice(&entry)?));
        }
        Ok(out)
    }

    // ---- what may be lost ----

    /// All or nothing of what `save` and `forget` are called with inside.
    pub fn together(&self, work: impl FnOnce() -> Result<()>) -> Result<()> {
        let tx = self.soft.unchecked_transaction()?;
        work()?;
        Ok(tx.commit()?)
    }

    pub fn save<T: Serialize>(&self, key: &str, value: &T) -> Result<()> {
        let value = serde_json::to_vec(value)?;
        self.soft
            .prepare_cached("INSERT OR REPLACE INTO state VALUES(?1, ?2)")?
            .execute(params![key, value])?;
        Ok(())
    }

    pub fn forget_all(&self, prefix: &str) -> Result<()> {
        self.soft.execute(
            "DELETE FROM state WHERE substr(key, 1, ?1)=?2",
            params![prefix.len(), prefix],
        )?;
        Ok(())
    }

    pub fn count_events(&self) -> Result<Id> {
        let q = "SELECT count(*) FROM events WHERE epoch=?1";
        Ok(self.log.query_row(q, [self.epoch], |r| r.get::<_, i64>(0))? as Id)
    }

    pub fn forget(&self, key: &str) -> Result<()> {
        self.soft.execute("DELETE FROM state WHERE key=?1", [key])?;
        Ok(())
    }

    pub fn load<T: DeserializeOwned>(&self, prefix: &str) -> Result<Vec<T>> {
        let mut q = self.soft.prepare("SELECT value FROM state WHERE substr(key, 1, ?1)=?2")?;
        let rows = q.query_map(params![prefix.len() as i64, prefix], |r| r.get::<_, Vec<u8>>(0))?;
        // An entry from another version that no longer parses is only a lost convenience.
        Ok(rows.filter_map(|r| serde_json::from_slice(&r.ok()?).ok()).collect())
    }

    pub fn disk(&self) -> Result<Vec<(String, String, bool)>> {
        let mut q = self.soft.prepare("SELECT path, hash, exec FROM disk")?;
        let rows = q.query_map([], |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)))?;
        Ok(rows.collect::<Result<_, _>>()?)
    }

    pub fn add_measures(&mut self, all: &[Measure]) -> Result<()> {
        if all.is_empty() {
            return Ok(());
        }
        let tx = self.soft.transaction()?;
        for m in all {
            tx.prepare_cached(
                "INSERT INTO measures(time, kind, agent, tool, path, micros, size, detail)
                 VALUES(?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8)",
            )?
            .execute(params![
                m.time, m.kind, m.agent, m.tool, m.path, m.micros, m.size, m.detail
            ])?;
        }
        tx.commit()?;
        Ok(())
    }

    pub fn measures(&self, since: i64) -> Result<Vec<Measure>> {
        let mut q = self.soft.prepare(
            "SELECT time, kind, agent, tool, path, micros, size, detail FROM measures
             WHERE time>=?1 ORDER BY id",
        )?;
        let rows = q.query_map([since], |r| {
            Ok(Measure {
                time: r.get(0)?,
                kind: r.get(1)?,
                agent: r.get(2)?,
                tool: r.get(3)?,
                path: r.get(4)?,
                micros: r.get(5)?,
                size: r.get(6)?,
                detail: r.get(7)?,
            })
        })?;
        Ok(rows.collect::<Result<_, _>>()?)
    }

    /// Events of all logs there have been here, with their ids.
    pub fn all_events(&self, since: i64) -> Result<Vec<(String, Event, Meta)>> {
        let mut q = self.log.prepare(
            "SELECT first + pos, event, meta FROM events JOIN epochs ON epoch=number
             ORDER BY epoch, pos",
        )?;
        let rows = q.query_map([], |r| {
            Ok((r.get::<_, i64>(0)?, r.get::<_, Vec<u8>>(1)?, r.get::<_, Vec<u8>>(2)?))
        })?;
        let mut out = Vec::new();
        for row in rows {
            let (id, event, meta) = row?;
            let meta: Meta = rmp_serde::from_slice(&meta)?;
            if meta.time >= since {
                out.push((format!("e{id}"), rmp_serde::from_slice(&event)?, meta));
            }
        }
        Ok(out)
    }

    /// An empty checkpoint is different from never having made one.
    pub fn disk_position(&self) -> Result<Option<Id>> {
        let saved = self.load::<(i64, Id)>("disk_position")?.pop();
        Ok(saved.filter(|(epoch, _)| *epoch == self.epoch).map(|(_, pos)| pos))
    }

    pub fn set_disk(&self, pos: Id, files: &[(String, Option<(String, bool)>)]) -> Result<()> {
        let tx = self.soft.unchecked_transaction()?;
        self.save("disk_position", &(self.epoch, pos))?;
        for (path, now) in files {
            match now {
                Some((hash, exec)) => tx
                    .prepare_cached("INSERT OR REPLACE INTO disk VALUES(?1, ?2, ?3)")?
                    .execute(params![path, hash, exec])?,
                None => tx.prepare_cached("DELETE FROM disk WHERE path=?1")?.execute([path])?,
            };
        }
        tx.commit()?;
        Ok(())
    }
}

fn checksum(last: &str, pos: Id, event: &[u8], meta: &[u8]) -> String {
    let mut h = blake3::Hasher::new();
    h.update(last.as_bytes()).update(&pos.to_le_bytes());
    h.update(&(event.len() as u64).to_le_bytes()).update(event).update(meta);
    h.finalize().to_hex()[..32].to_string()
}
