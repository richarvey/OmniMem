//! Session logs from AI clients, read into one model and handed to the scrub
//! gate.
//!
//! Each client keeps its sessions its own way: JSON Lines, a SQLite file, a
//! zip from an account export. An [`Adapter`] reads one client's format into
//! [`RawSession`]s, whose text is `RawText` and can't be printed, logged or
//! stored. [`scrub`] runs a session through the gate and gives back a
//! [`Session`], whose text is `CleanText`, with the gate's findings report.
//! Nothing downstream ever sees a transcript any other way.
//!
//! This crate handles raw text, so like `omnimem-scrub` it may not print or
//! log anything (`clippy.toml`), and its errors describe a file's shape
//! without quoting it.

#![deny(clippy::disallowed_macros)]

mod adapter;
mod classify;
mod claude_code;
mod codex;
mod copilot;
mod cursor;
mod cursor_store;
mod hermes;
mod jsonl;
mod kiro;
mod model;
mod open_design;
mod opencode;
mod outcome;
mod patch;
mod report;
mod scrub;
mod sqlite;
mod text;
mod vibe;

pub use adapter::{Adapter, Confidence, Env, Input, ParseError, Parsed, files_under, sha256_hex};
pub use classify::{GUARD_MARKERS, error_class};
pub use claude_code::ClaudeCode;
pub use codex::Codex;
pub use copilot::Copilot;
pub use cursor::{Cursor, STORE_SETTING as CURSOR_STORE_SETTING};
pub use hermes::Hermes;
pub use kiro::Kiro;
pub use model::{
    CiOutcome, Client, ErrorClass, FileChange, RawFileChange, RawSession, RawToolCall, RawTurn,
    Role, Session, SourceRef, ToolCall, ToolKind, ToolStatus, Turn,
};
pub use open_design::OpenDesign;
pub use opencode::OpenCode;
pub use outcome::{Goal, goal_of};
pub use report::{MAX_REPORTED_TURNS, from_report, kind_from_name};
pub use scrub::{INPUT_SUMMARY_CHARS, OUTPUT_EXCERPT_CHARS, scrub};
pub use vibe::Vibe;

/// Ways in for the fuzzer, to the parts of an adapter that read a database
/// row's JSON: it can't make a database, and these are where the parsing is.
#[doc(hidden)]
pub mod fuzzing {
    pub use crate::cursor_store::from_lines as cursor_store_bubbles;
    pub use crate::hermes::rows_from_lines as hermes_rows;
    pub use crate::opencode::rows_from_lines as opencode_rows;
    pub use crate::vibe::unified_from_bytes as vibe_unified;
}

/// Every adapter there is, in the order they are asked about a file.
pub fn adapters() -> Vec<&'static dyn Adapter> {
    vec![
        &ClaudeCode,
        &Codex,
        &OpenCode,
        &Vibe,
        &Copilot,
        &Cursor,
        &Kiro,
        &Hermes,
        &OpenDesign,
    ]
}

/// The adapter for a client, when it has one that reads files.
pub fn adapter_for(client: Client) -> Option<&'static dyn Adapter> {
    adapters().into_iter().find(|a| a.client() == client)
}

/// Below this an adapter's guess isn't taken.
pub const MIN_CONFIDENCE: Confidence = 50;

/// The adapter whose format `input` is, from its content: the most confident
/// one, if any is confident enough. A tie goes to the earlier adapter.
pub fn detect(input: &Input<'_>) -> Option<&'static dyn Adapter> {
    let mut best: Option<(&'static dyn Adapter, Confidence)> = None;
    for adapter in adapters() {
        let confidence = adapter.detect(input);
        if confidence >= MIN_CONFIDENCE && best.is_none_or(|(_, c)| confidence > c) {
            best = Some((adapter, confidence));
        }
    }
    best.map(|(adapter, _)| adapter)
}
