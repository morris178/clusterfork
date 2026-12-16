//! Clusterfork's engine: base files plus an append-only log of edits, and everything computed
//! from them. Pure: no disk, clock, randomness or threads.
//!
//! The rules are written down, with examples, in `docs/engine-semantics.md`.

mod audit;
mod engine;
mod event;
mod look;
mod text;
mod weave;

pub use audit::AuditIssue;
pub use engine::{Clash, Engine, Error, Reader, Status, Why, Written, valid_path};
pub use event::*;
