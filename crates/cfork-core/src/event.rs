//! What the log holds. Everything here is plain data and serialisable.

use serde::{Deserialize, Serialize};
use std::{collections::BTreeSet, sync::Arc};

/// Persist alongside a stream of events. Different rules require an explicit migration.
pub const RULES_VERSION: u32 = 3;

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct VersionedLog {
    pub rules_version: u32,
    pub events: Vec<Event>,
}

/// A position in the log, which is also the id of the event written there.
/// Events count from 1; 0 stands for the base.
pub type Id = u64;

/// One line without its newline, or a whole binary file.
pub type Line = Arc<[u8]>;

/// Base files in path order, then created files in log order. Survives renames.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
pub struct FileId(pub u32);

/// A line, named by the edit that inserted it (0 for base) and its place among the lines that
/// edit inserted. A file's path counts as line 0 of the base or of the edit that set it.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
pub struct LineRef {
    pub edit: Id,
    pub index: u32,
}

/// Clash precedence, lowest first.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
pub enum Role {
    Agent,
    Upstream,
    Human,
}

/// Who writes, and for which branch.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Actor {
    pub author: String,
    pub role: Role,
    pub branch: String,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub enum View {
    /// Every edit that is neither hidden nor built on a hidden edit.
    Merged,
    /// One branch's edits and what they depend on, hidden or not.
    Branch(String),
    /// Exactly these edits, less those whose dependencies are missing.
    Set(BTreeSet<Id>),
}

/// A view at a log position: what a reader had in front of them.
///
/// `plus` holds edits that are included whatever the view says, and that win there. A writer who
/// has not re-read a file holds the copy they read plus their own writes since, which no view and
/// position describe.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct At {
    pub view: View,
    pub pos: Id,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub plus: Vec<Id>,
}

impl At {
    pub fn new(view: View, pos: Id) -> Self {
        At { view, pos, plus: Vec::new() }
    }
    pub fn merged(pos: Id) -> Self {
        Self::new(View::Merged, pos)
    }
    pub fn branch(name: &str, pos: Id) -> Self {
        Self::new(View::Branch(name.into()), pos)
    }
    pub fn set(edits: impl IntoIterator<Item = Id>, pos: Id) -> Self {
        Self::new(View::Set(edits.into_iter().collect()), pos)
    }
    pub fn plus(mut self, edit: Id) -> Self {
        self.plus.push(edit);
        self
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub enum Kind {
    /// Line edits to the content.
    Text,
    /// The whole content replaced, because the old or the new content is binary.
    Binary,
    /// Two ops: the path, then the content.
    Create,
    /// One op, deleting the path line.
    Delete,
    /// One op, replacing the path line.
    Rename,
}

/// The insertion at `offset` reuses this line and undoes exactly these witnessed cuts.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Restore {
    pub offset: u32,
    pub line: LineRef,
    pub cuts: Vec<Id>,
}

pub type OpRef = (Id, u32);

/// Facts from the actual read which a smaller log cannot reconstruct.
/// A missing witness reopens the dispute, it never makes the writer
/// retrospectively see a different winning op.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct Context {
    /// Overlapping ops and providers of shared lines actually present in the copy.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub saw: Vec<OpRef>,
    /// Earlier edits missing from this copy when ordering concurrent inserts.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub concurrent: Vec<Id>,
    /// Losses decided here and the winners the author read.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub decisions: Vec<(OpRef, Id)>,
    /// Tombstones strictly between the endpoints of a larger cut.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub covered: Vec<LineRef>,
    /// Partial matches to a deleted block. These bytes have new identities.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub repeated: Vec<LineRef>,
    /// These observations preserve precedence but do not close the loss.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub unconfirmed: Vec<OpRef>,
    /// The move paired with this overwrite deletion, if any.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub paired: Option<Id>,
    /// Legacy read evidence, superseded by replaying path claims in order.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub vacated: Vec<(FileId, LineRef, Id)>,
    /// This branch's path losses to the file being edited, with their winners.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub path_losses: Vec<(OpRef, Id)>,
}

/// One contiguous change. Wins, loses and is withdrawn as a whole.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct Op {
    pub delete: Vec<LineRef>,
    pub insert: Vec<Line>,
    /// Only for an op that deletes nothing: the line above, or `None` at the top of the file.
    pub after: Option<LineRef>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub restores: Vec<Restore>,
    /// First newly inserted line of an identical concurrent change, skipping any restores.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub same: Option<LineRef>,
    #[serde(default)]
    pub context: Option<Context>,
}

impl Op {
    pub(crate) fn is_binary(&self) -> bool {
        self.insert.iter().any(|l| crate::text::is_binary(l))
    }
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Edit {
    pub by: Actor,
    pub file: FileId,
    pub kind: Kind,
    pub seen: At,
    /// The author had not read the file; `seen` is the version that was current.
    pub blind: bool,
    pub ops: Vec<Op>,
}

#[derive(Clone, Debug, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
pub enum Target {
    /// All of a branch's edits, including those written while it is hidden.
    Branch(String),
    Edit(Id),
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub enum Event {
    Edit(Edit),
    Hide {
        by: String,
        target: Target,
    },
    Unhide {
        by: String,
        target: Target,
    },
    /// Settles the clash that `loser` lost by withdrawing these ops: (edit, index of the op).
    Yield {
        by: String,
        loser: Id,
        /// Actual opponents per op, in the same order as `ops`.
        #[serde(default)]
        winners: Vec<Vec<Id>>,
        ops: Vec<(Id, u32)>,
    },
}
