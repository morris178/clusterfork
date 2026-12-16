//! A closer look at code than cfork takes: with types, what a call and a definition have to have
//! in common, and what macros write. It is no compiler either, and too large and slow to have in
//! cfork itself. But it sees more, so where the two differ is a place to look at.

pub mod arms;
pub mod built;
pub mod changed;
pub mod code;
pub mod defs;
pub mod fits;
pub mod follow;
pub mod found;
pub mod imports;
pub mod known;
pub mod macros;
pub mod outline;
pub mod types;
pub mod uses;
