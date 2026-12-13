//! OmniMem's store.
//!
//! One SQLite file holds every record. A memory is kept in the shape every
//! 6.x caller already expects, a map of string fields (what a Valkey hash
//! was), in a JSON column; the columns that get filtered, sorted and counted
//! are generated from that JSON inside SQLite, so they can never drift from
//! the record. Vectors are stored beside the records and loaded into one
//! matrix per namespace, where search is exact: at OmniMem's scale that is a
//! few milliseconds, and deterministic, which the v7 clustering rules need.
//!
//! What goes away with Valkey: the valkey-search tag query quirks, index
//! migrations that can silently fail, and phantom index entries. There is no
//! index to drift from the data.

mod audit;
mod backup;
mod error;
mod kv;
mod migrations;
mod oauth;
mod queue;
mod reindex;
mod rss;
mod schema;
mod store;
mod telepathy;
pub mod telepathy_merge;
mod time;
pub mod tool_metrics;
mod transcripts;
mod vectors;

pub use audit::{Actor, AuditLevel, AuditQuery, AuditRow, Op, OpGuard, ScopeGuard, enter, op};
pub use backup::{
    BACKUP_KEY_PREFIXES, BackupFile, ImportReport, TELEPATHY_KV_PREFIX, read_backup, write_backup,
};
pub use error::StoreError;
pub use migrations::MigrationReport;
pub use oauth::{OAuthStore, TokenKind, secret_hash};
pub use rss::{DigestWrite, RSS_DIGEST_COUNT, RSS_DIGEST_REVIEW};
pub use schema::{HEURISTIC_EXPLANATION, HEURISTIC_LINK_EXPLANATION};
pub use store::{
    DashboardCounts, Fields, MAX_KEY_BYTES, MemoryFilter, SearchFilter, SearchHit, StateCount,
    Store, VALID_KEY_PREFIXES, discovery_text,
};
pub use store::{
    known_at, retired_at_of, time_of, trust_at, trust_of, valid_at, valid_at_as_known,
    valid_from_of, valid_to_known_at, valid_to_of, valid_to_recorded_at,
};
pub use telepathy::{
    Applied, CatchUp, Conflict, ConflictKind, ConflictSide, Hlc, NOT_SYNCED, Pending,
    RECORD_VERSION, SyncRecord, TOMBSTONE_MS, TOPICS_KEY, TelepathyState, TrustOrigin, field_syncs,
    field_travels, is_feed_url, is_node, key_syncs, reads_version,
};
pub use transcripts::{
    DaydreamRestore, DaydreamSignal, DaydreamTallies, Detail, NewSession, NewSignal, Origin,
    Recorded, RetainedToolCall, RetainedTurn, ScrubFingerprint, ScrubRule, ScrubRuleKind,
    SessionFilter, SourceKind, SourceState, StoredToolCall, StoredTurn, TRANSCRIPT_KEY_PREFIX,
    Tally, TranscriptSession, TranscriptSource,
};

pub type Result<T, E = StoreError> = std::result::Result<T, E>;
