//! The grammar and output of `latticedb-cli` as a library — so the textual
//! grammar can be golden-tested (SPEC-02 §12.16; BACKLOG SQ-55: code-owned,
//! one implementation).
//!
//! - [`syntax`] — words of a script line.
//! - [`args`] — flags of one command.
//! - [`output`] — aligned text and JSON Lines.

pub mod args;
pub mod output;
pub mod syntax;
