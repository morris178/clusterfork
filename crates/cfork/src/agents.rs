//! Who is working: sessions of a harness, their branches, and what each has in front of it.

use crate::util;
use cfork_core::{At, Id};
use serde::{Deserialize, Serialize};
use std::collections::{BTreeMap, BTreeSet};

/// A version of a file that an agent has read or written.
#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct Copy {
    pub at: At,
    pub text: String,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct Know {
    /// What the agent believes the file is: the last version it read or was told of, with its
    /// own edits since.
    pub mind: Copy,
    /// Versions before that. A model sometimes works from these.
    pub older: Vec<Copy>,
    /// Which other branches it was told are in this file, and when. That is said once.
    #[serde(default)]
    pub told: BTreeMap<String, i64>,
    /// It has not read the file. Something it uses changed there, and it is about to hear of it.
    #[serde(default)]
    pub unread: bool,
}

impl Know {
    pub fn new(mind: Copy) -> Know {
        Know { mind, older: vec![], told: BTreeMap::new(), unread: false }
    }

    pub fn update(&mut self, mind: Copy) {
        let old = std::mem::replace(&mut self.mind, mind);
        self.older.retain(|c| c.text != old.text);
        if old.text != self.mind.text {
            self.older.insert(0, old);
            self.older.truncate(3);
        }
    }

    pub fn copies(&self) -> impl Iterator<Item = &Copy> {
        std::iter::once(&self.mind).chain(&self.older)
    }

    /// The versions that writing this whole text can have started from. Whoever writes exactly an
    /// older one puts it back on purpose, and did not start from there.
    pub fn bases(&self, text: &[u8]) -> impl Iterator<Item = &Copy> {
        self.copies()
            .enumerate()
            .filter(move |(i, c)| *i == 0 || c.text.as_bytes() != text)
            .map(|c| c.1)
    }
}

#[derive(Clone, Debug, Serialize, Deserialize, PartialEq)]
pub enum Item {
    /// A clash in which this agent's branch is a side. Skipped if settled before delivery.
    Clash { loser: Id, lost: bool },
    Tell {
        from: String,
        text: String,
        /// The subagent it was meant for, if that has finished and somebody else gets it.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        to: Option<String>,
    },
    /// Somebody else is at work in a file it changes.
    Presence { branch: String, path: String },
    /// A new file that several others use already. Skipped if the agent has found it by itself
    /// before delivery.
    Helper { path: String, by: String },
    /// Something that happened to the agent's branch. Nothing to do about it.
    News(String),
    /// The same, but the agent has to act on it.
    Todo(String),
    /// A subagent that has finished, with work on its branch that is not committed.
    Left(String),
    /// A problem in `Core::issues`. Skipped if it is over before delivery.
    Issue(String),
}

/// Something broken that lasts until somebody fixes it.
#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct Issue {
    pub text: String,
    /// Names of those who can fix it.
    pub to: BTreeSet<String>,
    /// Keys of the agents who have read it.
    pub read: BTreeSet<String>,
    pub since: i64,
    /// The process that found it and will say when it is over.
    #[serde(default)]
    pub server: Option<i32>,
}

impl Issue {
    /// For somebody who hears of it now, perhaps long after a server saw it.
    pub fn told(&self) -> String {
        let (first, rest) = self.text.split_at(self.text.find('\n').unwrap_or(self.text.len()));
        match first.strip_suffix(')') {
            Some(text) if text.contains("seen on ") => {
                format!("{text}, {}){rest}", util::ago(self.since))
            }
            _ => self.text.clone(),
        }
    }
}

#[derive(Clone, Copy, Debug, Default, Serialize, Deserialize)]
pub enum Hooks {
    #[default]
    Unknown,
    FirstCommand(u32),
    Missing,
    Seen,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct Codex {
    pub program: String,
    /// Where it keeps its sessions, if not in the usual place.
    pub home: Option<String>,
}

/// The program an agent runs in, as far as it makes a difference here.
#[derive(Clone, Copy, Debug, Default, PartialEq, Serialize, Deserialize)]
pub enum Harness {
    #[default]
    Claude,
    Codex,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct Agent {
    pub key: String,
    #[serde(default)]
    pub harness: Harness,
    pub session: String,
    /// The harness's id of a subagent.
    pub sub: Option<String>,
    /// The author name on edits; the branch for a main agent.
    pub name: String,
    pub branch: String,
    /// True once the name says something.
    pub named: bool,
    /// The name is the person's, or comes from the thread's title.
    #[serde(default)]
    pub titled: bool,
    /// Names the branch had before, which others may have been told.
    #[serde(default)]
    pub was: BTreeSet<String>,
    pub doing: String,
    /// Names for the sentences of its first prompt.
    #[serde(default)]
    pub said: BTreeSet<String>,
    /// T3 Code's thread and its command line tool.
    pub thread: Option<String>,
    pub t3: Option<String>,
    /// For what `codex queue` needs.
    #[serde(default)]
    pub codex: Option<Codex>,
    pub last: i64,
    /// When a subagent was started, or started again. 0 for others.
    #[serde(default)]
    pub since: i64,
    /// Finished its turn and waits for a prompt.
    pub idle: bool,
    pub ended: bool,
    pub inbox: Vec<Item>,
    /// Files with changes it should hear about.
    pub watch: BTreeSet<String>,
    /// Clashes it was told about, by losing edit. It may settle those even if it is on neither
    /// side.
    #[serde(default)]
    pub shown: BTreeSet<Id>,
    /// Branches and files it was told its own edits build on.
    #[serde(default)]
    pub leans: BTreeSet<(String, String)>,
    /// New shared helpers it was told of. Each of them once.
    #[serde(default)]
    pub helpers: BTreeSet<String>,
    #[serde(default)]
    pub hooks: Hooks,
    /// It has used a tool. Those that an older cfork knew all count.
    #[serde(default = "yes")]
    pub acted: bool,
    pub introduced: bool,
    /// Repeating the same request after a crash still needs its introduction.
    #[serde(default)]
    pub first_prompt: Option<String>,
    /// Calls since the last batch event; more than one means this harness has no such event.
    #[serde(default)]
    pub unbatched: u32,
    /// The last of a subagent's edits that were uncommitted when it finished, of which the agent
    /// that started it has heard.
    #[serde(default)]
    pub left: Id,
    /// What its commands start knows whose it is, by `CFORK_AGENT`. Not so in a session that began
    /// before there was our hook.
    #[serde(default)]
    pub passed_on: bool,
    /// What another hook does to commands of the whole session. Only a main agent has any.
    #[serde(default)]
    pub rewrites: Rewrites,
    #[serde(skip)]
    pub knows: BTreeMap<String, Know>,
}

fn yes() -> bool {
    true
}

impl Agent {
    /// Whether to speak of it as an agent. Programs also start sessions only to have a text
    /// written, and those never use a tool.
    pub fn counts(&self) -> bool {
        self.acted || self.thread.is_some() || self.sub.is_some()
    }

    /// A relay request from Codex should follow at least one hook, even for
    /// ephemeral sessions. Don't use liveness (only a display heuristic) as permission.
    pub fn missing_codex_hooks(&self) -> Option<String> {
        (crate::relay::ON && self.harness == Harness::Codex && !matches!(self.hooks, Hooks::Seen))
            .then(|| format!(
                "Warning for {}: no hook events from this session. Clusterfork refuses changes. \
                 Ask the person to check `cfork-relay doctor`, trust the folder and hooks with \
                 `cfork-relay trust --folder` if appropriate, then restart Codex.",
                self.name
            ))
    }

    pub fn hook_warning(&self) -> Option<String> {
        if !self.live() || self.sub.is_some() || !matches!(self.hooks, Hooks::Missing) {
            return None;
        }
        if crate::relay::ON && self.harness == Harness::Codex {
            return self.missing_codex_hooks();
        }
        Some(format!(
            "Warning for {}: no hook events from this session. Shell edits may be credited to the person. {}",
            self.name,
            match self.harness {
                Harness::Claude => "Restart the agent in this project with cfork hooks enabled.",
                Harness::Codex =>
                    "`cfork trust` lets Codex run them, or start it with `cfork codex`.",
            }
        ))
    }

    pub fn live(&self) -> bool {
        !self.ended && util::now_ms() - self.last < 6 * 3600 * 1000
    }

    /// Recent enough that its edits are probably unfinished.
    pub fn busy(&self) -> bool {
        !self.ended && !self.idle && util::now_ms() - self.last < 15 * 60 * 1000
    }

    pub fn push(&mut self, item: Item) {
        if !self.inbox.contains(&item) {
            self.inbox.push(item);
        }
    }
}

/// What another hook of the person's makes of commands. Of two hooks that change the same one,
/// Claude Code listens to the last to answer only.
#[derive(Clone, Debug, Default, Serialize, Deserialize)]
pub struct Rewrites {
    /// The programs of those commands. We leave them to that hook from then on.
    pub programs: BTreeSet<String>,
    /// What that hook puts before and after a command.
    pub around: BTreeSet<(String, String)>,
}

/// An edit a harness tool is about to make, so that the file watcher does not take it for
/// somebody else's.
#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct Pending {
    pub agent: String,
    pub call: String,
    pub tool: String,
    pub input: serde_json::Value,
    pub since: i64,
    /// Log position when the tool started.
    pub pos: Id,
}
