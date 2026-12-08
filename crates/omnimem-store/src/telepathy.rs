//! Telepathy's side of the store: what changed here since it was last sent,
//! when each field last changed, what was forgotten, and which batches from
//! other machines have been applied (`docs/telepathy-spec.md`).
//!
//! Nothing here runs until the store is told it has joined
//! ([`Store::telepathy_join`], which writes the clock into `store_meta`).
//! Before that a write costs one small read of `store_meta` and records
//! nothing, so a machine that never joins pays nothing else for it.
//!
//! - **The outbox** (`telepathy_outbox`) is a set of dirty keys and topics,
//!   not operations. Each row carries the clock of its latest change, so a
//!   push clears only the rows that haven't changed again since it read them.
//! - **Stamps** (`telepathy_stamps`): the clock at which each synced field of
//!   each memory last changed here, or arrived from elsewhere. A suppressed
//!   topic is stamped under [`TOPICS_KEY`], one field a topic.
//! - **Tombstones** (`telepathy_tombstones`): a forgotten key and when. A
//!   tombstone wins: anything that arrives later for that key is dropped.
//! - **Batches** (`telepathy_batches`): every batch id applied, so a batch
//!   sent twice, or replayed at another `seq`, changes nothing.
//!
//! The outbox and stamps are written by the audit recorder, in the change's
//! own transaction, from the same write paths that record themselves in the
//! audit log. A change applied from another machine runs as
//! [`Actor::Telepathy`] and is never put in the outbox, so nothing echoes.

use std::collections::{BTreeMap, BTreeSet};

use rusqlite::{Connection, OptionalExtension, TransactionBehavior, params};
use serde_json::{Map, Value, json};

use crate::audit::{Actor, Recorder, SUPPRESSED_TOPICS, enter};
use crate::store::{Fields, load_fields, memory_namespace, validate_key, vector_generation};
use crate::time::now;
use crate::{Result, Store, StoreError};
use omnimem_core::{Namespace, TextEmbedder, content_hash};

/// The key topic stamps are kept under: the suppressed-topics set.
pub const TOPICS_KEY: &str = SUPPRESSED_TOPICS;

/// The memory fields that never travel in phase 1. Each belongs to this
/// machine, or to a later phase with conflict rules of its own:
///
/// - trust and what goes with it (`trust`, `trust_prior`, `retired_at`):
///   a person's call on each machine until phase 3;
/// - contradiction links and resolutions (`contradictions`, and the
///   `superseded_by` and `supersedes` a resolution writes): phase 3;
/// - recall bookkeeping (`recall_count`, `last_recalled`, `access_count`,
///   `last_accessed`);
/// - what the store derives itself (`content_hash`, from the content) and
///   the vector, which never travels: each machine embeds what it receives.
pub const NOT_SYNCED: [&str; 13] = [
    "trust",
    "trust_prior",
    "retired_at",
    "contradictions",
    "superseded_by",
    "supersedes",
    "recall_count",
    "last_recalled",
    "access_count",
    "last_accessed",
    "content_hash",
    "vector",
    // Accepted skills are phase 3; a skill's pending draft never travels.
    "proposal",
];

/// Whether a field of a memory travels.
pub fn field_syncs(name: &str) -> bool {
    !NOT_SYNCED.contains(&name)
}

/// The namespaces whose memories travel in phase 1. Skills wait for phase 3,
/// where an accepted body has rules of its own.
pub fn key_syncs(key: &str) -> bool {
    matches!(
        memory_namespace(key),
        Ok(Namespace::Episodic | Namespace::Project | Namespace::Knowledge | Namespace::Preference)
    )
}

/// The longest value a record may carry for one field. Generous (a memory's
/// content is capped at 50 KB), and a limit all the same: a record from
/// elsewhere is read with the suspicion a restore gets.
const MAX_VALUE_BYTES: usize = 512 * 1024;
const MAX_FIELDS: usize = 256;

// -- clocks ----------------------------------------------------------------

/// A hybrid logical clock: wall milliseconds, a counter and the instance id,
/// written `<13 digits>-<4 digits>-<instance id>` so that two compared as
/// strings compare as clocks.
#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord)]
pub struct Hlc {
    pub wall: u64,
    pub counter: u32,
    pub node: String,
}

const MAX_WALL: u64 = 9_999_999_999_999;
const MAX_COUNTER: u32 = 9_999;

/// An instance id as clocks carry it: letters, digits and `_`, 1 to 64.
pub fn is_node(text: &str) -> bool {
    (1..=64).contains(&text.len()) && text.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'_')
}

impl Hlc {
    pub fn parse(text: &str) -> Option<Self> {
        let (wall, rest) = text.split_once('-')?;
        let (counter, node) = rest.split_once('-')?;
        let digits = |s: &str, n: usize| s.len() == n && s.bytes().all(|b| b.is_ascii_digit());
        if !digits(wall, 13) || !digits(counter, 4) || !is_node(node) {
            return None;
        }
        Some(Self {
            wall: wall.parse().ok()?,
            counter: counter.parse().ok()?,
            node: node.to_owned(),
        })
    }

    /// The next clock after `last` on `node`, at wall time `now_ms`: later
    /// than anything this machine has made or seen.
    pub fn next(last: Option<&Self>, now_ms: u64, node: &str) -> Self {
        let (mut wall, mut counter) = match last {
            Some(last) if last.wall >= now_ms => (last.wall, last.counter + 1),
            _ => (now_ms, 0),
        };
        if counter > MAX_COUNTER {
            wall += 1;
            counter = 0;
        }
        Self {
            wall: wall.min(MAX_WALL),
            counter,
            node: node.to_owned(),
        }
    }
}

impl std::fmt::Display for Hlc {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "{:013}-{:04}-{}", self.wall, self.counter, self.node)
    }
}

fn now_ms() -> u64 {
    (now() * 1000.0) as u64
}

/// What `store_meta` holds once the store has joined: this instance's id
/// and the clock's last reading.
#[derive(Debug, Clone)]
struct Clock {
    origin: String,
    last: Option<Hlc>,
}

const CLOCK: &str = "telepathy";

fn clock(conn: &Connection) -> Result<Option<Clock>> {
    let raw: Option<String> = conn
        .prepare_cached("SELECT value FROM store_meta WHERE name = ?1")?
        .query_row([CLOCK], |r| r.get(0))
        .optional()?;
    Ok(raw.and_then(|raw| {
        let value: Value = serde_json::from_str(&raw).ok()?;
        let origin = value["origin"].as_str().filter(|o| is_node(o))?.to_owned();
        let last = value["last"].as_str().and_then(Hlc::parse);
        Some(Clock { origin, last })
    }))
}

fn save_clock(conn: &Connection, clock: &Clock) -> Result<()> {
    let value = json!({
        "origin": clock.origin,
        "last": clock.last.as_ref().map(ToString::to_string),
    });
    conn.prepare_cached(
        "INSERT INTO store_meta (name, value) VALUES (?1, ?2)
         ON CONFLICT (name) DO UPDATE SET value = excluded.value",
    )?
    .execute(params![CLOCK, value.to_string()])?;
    Ok(())
}

/// A fresh reading of this machine's clock, kept, or `None` when the store
/// hasn't joined.
fn tick(conn: &Connection) -> Result<Option<String>> {
    let Some(mut clock) = clock(conn)? else {
        return Ok(None);
    };
    let next = Hlc::next(clock.last.as_ref(), now_ms(), &clock.origin);
    let text = next.to_string();
    clock.last = Some(next);
    save_clock(conn, &clock)?;
    Ok(Some(text))
}

/// Take in a clock read from another machine, so that every change made
/// here afterwards is later than it, however this machine's clock is set.
fn observe(clock: &mut Clock, seen: &Hlc) {
    let behind = clock
        .last
        .as_ref()
        .is_none_or(|last| (seen.wall, seen.counter) > (last.wall, last.counter));
    if behind {
        clock.last = Some(Hlc {
            wall: seen.wall,
            counter: seen.counter,
            node: clock.origin.clone(),
        });
    }
}

// -- recording local changes ------------------------------------------------

/// The recorder's view of telepathy for one store call: not looked at yet,
/// off (not joined, or the change came from another machine), or on with
/// the clock reading every change in the call is stamped with.
#[derive(Debug, Clone, Default)]
pub(crate) enum Sync {
    #[default]
    Unknown,
    Off,
    On(String),
}

impl Recorder {
    /// Whether this call's changes go in the outbox, reading the clock (once
    /// a call) when they do.
    pub(crate) fn syncing(&mut self, conn: &Connection) -> Result<bool> {
        if matches!(self.sync, Sync::Unknown) {
            self.sync = if self.actor_now == Actor::Telepathy {
                Sync::Off
            } else {
                match tick(conn)? {
                    Some(hlc) => Sync::On(hlc),
                    None => Sync::Off,
                }
            };
        }
        Ok(matches!(self.sync, Sync::On(_)))
    }

    /// A memory went from `old` to `new` here: stamp the synced fields that
    /// changed, or tombstone a forget, and mark the key dirty.
    pub(crate) fn sync_memory(
        &mut self,
        conn: &Connection,
        key: &str,
        old: Option<&Fields>,
        new: Option<&Fields>,
    ) -> Result<()> {
        if !key_syncs(key) || !self.syncing(conn)? {
            return Ok(());
        }
        let Sync::On(hlc) = &self.sync else {
            return Ok(());
        };
        let hlc = hlc.clone();
        match new {
            None => {
                if old.is_none() {
                    return Ok(());
                }
                tombstone(conn, key, &hlc)?;
            }
            Some(new) => {
                let empty = Fields::new();
                let old = old.unwrap_or(&empty);
                let names: BTreeSet<&String> = old.keys().chain(new.keys()).collect();
                let mut changed = false;
                for name in names {
                    if !field_syncs(name) || old.get(name) == new.get(name) {
                        continue;
                    }
                    stamp(conn, key, name, &hlc)?;
                    changed = true;
                }
                if !changed {
                    return Ok(());
                }
            }
        }
        dirty(conn, "memory", key, &hlc)
    }

    /// Topics suppressed or unsuppressed here.
    pub(crate) fn sync_topics(
        &mut self,
        conn: &Connection,
        key: &str,
        added: &[String],
        removed: &[String],
    ) -> Result<()> {
        if key != SUPPRESSED_TOPICS || (added.is_empty() && removed.is_empty()) {
            return Ok(());
        }
        if !self.syncing(conn)? {
            return Ok(());
        }
        let Sync::On(hlc) = &self.sync else {
            return Ok(());
        };
        let hlc = hlc.clone();
        for topic in added.iter().chain(removed) {
            stamp(conn, TOPICS_KEY, topic, &hlc)?;
            dirty(conn, "topic", topic, &hlc)?;
        }
        Ok(())
    }
}

fn stamp(conn: &Connection, key: &str, field: &str, hlc: &str) -> Result<()> {
    conn.prepare_cached(
        "INSERT INTO telepathy_stamps (key, field, hlc) VALUES (?1, ?2, ?3)
         ON CONFLICT (key, field) DO UPDATE SET hlc = excluded.hlc",
    )?
    .execute(params![key, field, hlc])?;
    Ok(())
}

fn dirty(conn: &Connection, kind: &str, key: &str, hlc: &str) -> Result<()> {
    conn.prepare_cached(
        "INSERT INTO telepathy_outbox (kind, key, hlc) VALUES (?1, ?2, ?3)
         ON CONFLICT (kind, key) DO UPDATE SET hlc = excluded.hlc",
    )?
    .execute(params![kind, key, hlc])?;
    Ok(())
}

fn tombstone(conn: &Connection, key: &str, hlc: &str) -> Result<()> {
    conn.prepare_cached(
        "INSERT INTO telepathy_tombstones (key, hlc) VALUES (?1, ?2)
         ON CONFLICT (key) DO UPDATE SET hlc = max(hlc, excluded.hlc)",
    )?
    .execute(params![key, hlc])?;
    conn.prepare_cached("DELETE FROM telepathy_stamps WHERE key = ?1")?
        .execute([key])?;
    Ok(())
}

fn tombstone_of(conn: &Connection, key: &str) -> Result<Option<String>> {
    Ok(conn
        .prepare_cached("SELECT hlc FROM telepathy_tombstones WHERE key = ?1")?
        .query_row([key], |r| r.get(0))
        .optional()?)
}

fn stamps_of(conn: &Connection, key: &str) -> Result<BTreeMap<String, String>> {
    let mut stmt = conn.prepare_cached("SELECT field, hlc FROM telepathy_stamps WHERE key = ?1")?;
    let rows = stmt.query_map([key], |r| Ok((r.get(0)?, r.get(1)?)))?;
    Ok(rows.collect::<rusqlite::Result<_>>()?)
}

fn stamp_of(conn: &Connection, key: &str, field: &str) -> Result<Option<String>> {
    Ok(conn
        .prepare_cached("SELECT hlc FROM telepathy_stamps WHERE key = ?1 AND field = ?2")?
        .query_row([key, field], |r| r.get(0))
        .optional()?)
}

// -- records ----------------------------------------------------------------

/// One record as the wire carries it: what one key looks like now.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum SyncRecord {
    Memory {
        key: String,
        stamps: BTreeMap<String, String>,
        fields: Fields,
    },
    Forget {
        key: String,
        hlc: String,
    },
    Suppress {
        topic: String,
        on: bool,
        hlc: String,
    },
}

/// A field's stored text as a record carries it: a tag list is the array it
/// spells, anything else the text.
fn wire_value(name: &str, raw: &str) -> Value {
    // Only when it reads back as the same text, so what arrives is stored
    // byte for byte as it was sent.
    if name == "tags"
        && let Ok(parsed @ Value::Array(_)) = serde_json::from_str::<Value>(raw)
        && stored_value(&parsed).as_deref() == Some(raw)
    {
        return parsed;
    }
    Value::String(raw.to_owned())
}

/// And back: an array (tags) is stored as its JSON text.
fn stored_value(value: &Value) -> Option<String> {
    match value {
        Value::String(s) => Some(s.clone()),
        Value::Array(items) if items.iter().all(Value::is_string) => Some(value.to_string()),
        _ => None,
    }
}

fn is_field_name(name: &str) -> bool {
    (1..=64).contains(&name.len())
        && name
            .bytes()
            .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'_')
}

fn hlc_text(value: &Value) -> std::result::Result<String, String> {
    value
        .as_str()
        .filter(|s| Hlc::parse(s).is_some())
        .map(str::to_owned)
        .ok_or_else(|| "a record's clock isn't one".to_owned())
}

impl SyncRecord {
    /// The record as JSON, as a batch's plaintext carries it.
    pub fn to_value(&self) -> Value {
        match self {
            Self::Memory {
                key,
                stamps,
                fields,
            } => {
                let fields: Map<String, Value> = fields
                    .iter()
                    .map(|(name, raw)| (name.clone(), wire_value(name, raw)))
                    .collect();
                json!({"kind": "memory", "key": key, "stamps": stamps, "fields": fields})
            }
            Self::Forget { key, hlc } => json!({"kind": "forget", "key": key, "hlc": hlc}),
            Self::Suppress { topic, on, hlc } => {
                json!({"kind": "suppress", "topic": topic, "on": on, "hlc": hlc})
            }
        }
    }

    /// A record read from another machine, checked as a restore checks a
    /// backup's rows. What it can't make sense of (a kind it doesn't know, a
    /// field it can't store, a key that isn't one) is an error, which stops
    /// the pull at that batch rather than skipping it.
    pub fn from_value(value: &Value) -> std::result::Result<Self, String> {
        let object = value.as_object().ok_or("a record isn't an object")?;
        let text = |name: &str| object.get(name).and_then(Value::as_str);
        match text("kind") {
            Some("memory") => {
                let key = text("key").ok_or("a memory record has no key")?;
                if validate_key(key).is_err() || !key_syncs(key) {
                    return Err("a memory record's key isn't one this version takes".into());
                }
                let stamps_in = object
                    .get("stamps")
                    .and_then(Value::as_object)
                    .ok_or("a memory record has no stamps")?;
                let fields_in = object
                    .get("fields")
                    .and_then(Value::as_object)
                    .ok_or("a memory record has no fields")?;
                if stamps_in.len() > MAX_FIELDS || fields_in.len() > MAX_FIELDS {
                    return Err("a memory record has too many fields".into());
                }
                let mut stamps = BTreeMap::new();
                for (name, hlc) in stamps_in {
                    if !is_field_name(name) {
                        return Err("a memory record names a field that can't be one".into());
                    }
                    stamps.insert(name.clone(), hlc_text(hlc)?);
                }
                let mut fields = Fields::new();
                for (name, value) in fields_in {
                    if !stamps.contains_key(name) {
                        return Err("a memory record has a field with no stamp".into());
                    }
                    let stored = stored_value(value)
                        .ok_or("a memory record has a field this version can't store")?;
                    if stored.len() > MAX_VALUE_BYTES {
                        return Err("a memory record has a field larger than one can be".into());
                    }
                    fields.insert(name.clone(), stored);
                }
                Ok(Self::Memory {
                    key: key.to_owned(),
                    stamps,
                    fields,
                })
            }
            Some("forget") => {
                let key = text("key").ok_or("a forget record has no key")?;
                if validate_key(key).is_err() || !key_syncs(key) {
                    return Err("a forget record's key isn't one this version takes".into());
                }
                Ok(Self::Forget {
                    key: key.to_owned(),
                    hlc: hlc_text(object.get("hlc").unwrap_or(&Value::Null))?,
                })
            }
            Some("suppress") => {
                let topic = text("topic").ok_or("a suppress record has no topic")?;
                if topic.is_empty() || topic.len() > 1024 || topic.chars().any(char::is_control) {
                    return Err("a suppress record's topic isn't one".into());
                }
                let on = object
                    .get("on")
                    .and_then(Value::as_bool)
                    .ok_or("a suppress record doesn't say on or off")?;
                Ok(Self::Suppress {
                    topic: topic.to_owned(),
                    on,
                    hlc: hlc_text(object.get("hlc").unwrap_or(&Value::Null))?,
                })
            }
            Some(other) => Err(format!(
                "a record of kind {:?}, which this version doesn't know",
                other.chars().take(32).collect::<String>()
            )),
            None => Err("a record has no kind".into()),
        }
    }

    /// Every clock the record carries.
    fn clocks(&self) -> Vec<&str> {
        match self {
            Self::Memory { stamps, .. } => stamps.values().map(String::as_str).collect(),
            Self::Forget { hlc, .. } | Self::Suppress { hlc, .. } => vec![hlc.as_str()],
        }
    }
}

/// A dirty key or topic waiting to be sent, and its record as it is now.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Pending {
    pub kind: String,
    pub key: String,
    /// The outbox row's clock when it was read: the push clears the row only
    /// if it still says this.
    pub hlc: String,
    pub record: Option<SyncRecord>,
}

/// Where this store stands with telepathy.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TelepathyState {
    /// The instance id it joined as.
    pub origin: String,
    /// Keys and topics waiting to be sent.
    pub outbox: usize,
    /// Batches from other machines applied.
    pub applied: usize,
}

/// How long a snapshot carries a tombstone: 30 days, in milliseconds. A
/// machine away for longer forgets by another rule ([`CatchUp`]).
pub const TOMBSTONE_MS: u64 = 30 * 24 * 3600 * 1000;

/// What catching up from a snapshot needs besides its records: the clock
/// reading at which this machine was last fully in step (a pull reached the
/// head with nothing waiting to go), and the keys that never left this
/// machine (refused by the relay as too large).
///
/// A memory the snapshot doesn't mention, stamped no later than `synced`,
/// was in the group's log at or below the snapshot's `seq` (it had been sent
/// or received when this machine was in step), so only a forget can have
/// taken it out of the snapshot: it is forgotten here too. One made later is
/// this machine's own, still to be sent, and stays.
#[derive(Debug, Clone, Copy)]
pub struct CatchUp<'a> {
    pub synced: &'a str,
    pub keep: &'a BTreeSet<String>,
}

/// What applying one batch did.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Applied {
    /// The batch had been applied before, so nothing was done.
    pub seen_before: bool,
    pub memories: usize,
    pub forgets: usize,
    pub topics: usize,
    /// Records that changed nothing here (older than what is here, or for
    /// a forgotten key).
    pub unchanged: usize,
    /// New or changed memories given a vector.
    pub embedded: usize,
    /// Memories forgotten while this machine was away, whose tombstones the
    /// snapshot no longer carried ([`CatchUp`]).
    pub dropped: usize,
}

impl Store {
    /// Start recording changes for telepathy, as instance `origin`, and put
    /// every memory and suppressed topic that travels in the outbox, stamped
    /// now, so what this machine already holds reaches the others. Joining
    /// again re-seeds. Returns how many keys and topics were put there.
    pub fn telepathy_join(&self, origin: &str) -> Result<usize> {
        if !is_node(origin) {
            return Err(StoreError::Telepathy(format!(
                "{origin:?} isn't an instance id"
            )));
        }
        let mut conn = self.conn();
        let tx = conn.transaction_with_behavior(TransactionBehavior::Immediate)?;
        let last = clock(&tx)?
            .filter(|c| c.origin == origin)
            .and_then(|c| c.last);
        save_clock(
            &tx,
            &Clock {
                origin: origin.to_owned(),
                last,
            },
        )?;
        let hlc = tick(&tx)?.expect("joined just now");
        let mut seeded = 0;
        let rows: Vec<(String, String)> = {
            let mut stmt = tx.prepare(
                "SELECT key, fields FROM memories
                 WHERE namespace IN ('episodic', 'project', 'knowledge', 'preference')
                 ORDER BY key",
            )?;
            stmt.query_map([], |r| Ok((r.get(0)?, r.get(1)?)))?
                .collect::<rusqlite::Result<_>>()?
        };
        for (key, raw) in rows {
            if !key_syncs(&key) {
                continue;
            }
            let fields = crate::store::parse_fields(&key, &raw)?;
            for name in fields.keys().filter(|n| field_syncs(n)) {
                stamp(&tx, &key, name, &hlc)?;
            }
            dirty(&tx, "memory", &key, &hlc)?;
            seeded += 1;
        }
        for topic in crate::kv::set_members_of(&tx, SUPPRESSED_TOPICS)? {
            stamp(&tx, TOPICS_KEY, &topic, &hlc)?;
            dirty(&tx, "topic", &topic, &hlc)?;
            seeded += 1;
        }
        tx.commit()?;
        Ok(seeded)
    }

    /// Stop recording, and empty the outbox and the stamps. Every memory
    /// stays; tombstones and the batches applied stay too, so joining again
    /// still drops what was forgotten and still skips what was applied.
    pub fn telepathy_leave(&self) -> Result<bool> {
        let mut conn = self.conn();
        let tx = conn.transaction_with_behavior(TransactionBehavior::Immediate)?;
        let was = tx.execute("DELETE FROM store_meta WHERE name = ?1", [CLOCK])? > 0;
        tx.execute("DELETE FROM telepathy_outbox", [])?;
        tx.execute("DELETE FROM telepathy_stamps", [])?;
        tx.commit()?;
        Ok(was)
    }

    /// Where telepathy stands here, or `None` when the store hasn't joined.
    pub fn telepathy_state(&self) -> Result<Option<TelepathyState>> {
        let conn = self.conn();
        let Some(clock) = clock(&conn)? else {
            return Ok(None);
        };
        let count = |table: &str| -> Result<usize> {
            let n: i64 =
                conn.query_row(&format!("SELECT COUNT(*) FROM {table}"), [], |r| r.get(0))?;
            Ok(usize::try_from(n).unwrap_or(0))
        };
        Ok(Some(TelepathyState {
            origin: clock.origin,
            outbox: count("telepathy_outbox")?,
            applied: count("telepathy_batches")?,
        }))
    }

    /// Up to `limit` dirty keys and topics, oldest change first, each with
    /// its record as it is now (`None` when there is nothing left to say:
    /// a key that went without a tombstone).
    pub fn telepathy_pending(&self, limit: usize) -> Result<Vec<Pending>> {
        let conn = self.conn();
        let rows: Vec<(String, String, String)> = {
            let mut stmt = conn.prepare_cached(
                "SELECT kind, key, hlc FROM telepathy_outbox ORDER BY hlc, kind, key LIMIT ?1",
            )?;
            stmt.query_map([i64::try_from(limit).unwrap_or(i64::MAX)], |r| {
                Ok((r.get(0)?, r.get(1)?, r.get(2)?))
            })?
            .collect::<rusqlite::Result<_>>()?
        };
        let suppressed: BTreeSet<String> = crate::kv::set_members_of(&conn, SUPPRESSED_TOPICS)?
            .into_iter()
            .collect();
        let mut out = Vec::with_capacity(rows.len());
        for (kind, key, hlc) in rows {
            let record = if kind == "topic" {
                stamp_of(&conn, TOPICS_KEY, &key)?.map(|stamp| SyncRecord::Suppress {
                    on: suppressed.contains(&key),
                    topic: key.clone(),
                    hlc: stamp,
                })
            } else if let Some(fields) = load_fields(&conn, &key)? {
                let stamps = stamps_of(&conn, &key)?;
                let fields = fields
                    .into_iter()
                    .filter(|(name, _)| field_syncs(name) && stamps.contains_key(name))
                    .collect();
                Some(SyncRecord::Memory {
                    key: key.clone(),
                    stamps: stamps
                        .into_iter()
                        .filter(|(name, _)| field_syncs(name))
                        .collect(),
                    fields,
                })
            } else {
                tombstone_of(&conn, &key)?.map(|hlc| SyncRecord::Forget {
                    key: key.clone(),
                    hlc,
                })
            };
            out.push(Pending {
                kind,
                key,
                hlc,
                record,
            });
        }
        Ok(out)
    }

    /// The relay has these: clear each from the outbox, unless it changed
    /// again after it was read. Returns how many were cleared.
    pub fn telepathy_sent(&self, sent: &[Pending]) -> Result<usize> {
        let mut conn = self.conn();
        let tx = conn.transaction()?;
        let mut cleared = 0;
        for pending in sent {
            cleared += tx
                .prepare_cached(
                    "DELETE FROM telepathy_outbox WHERE kind = ?1 AND key = ?2 AND hlc = ?3",
                )?
                .execute(params![pending.kind, pending.key, pending.hlc])?;
        }
        tx.commit()?;
        Ok(cleared)
    }

    /// Whether a batch has been applied here.
    pub fn telepathy_batch_seen(&self, batch_id: &str) -> Result<bool> {
        Ok(self
            .conn()
            .prepare_cached("SELECT 1 FROM telepathy_batches WHERE batch_id = ?1")?
            .exists([batch_id])?)
    }

    /// Apply a batch another machine sent, as that machine (`from`, its
    /// label or id, which the audit log names). Each memory takes, field by
    /// field, whichever side changed it later; a forget wins over anything
    /// for its key and runs the real delete, so the audit log is scrubbed
    /// here too; a topic takes its latest change. Nothing applied here goes
    /// back in the outbox. A batch applied before changes nothing.
    ///
    /// A memory new here (or whose content changed) is embedded afterwards
    /// with `embedder`; without one it waits without a vector, as a restore
    /// with embedding off leaves it, until something embeds it.
    pub fn telepathy_apply(
        &self,
        batch_id: &str,
        from: &str,
        records: &[SyncRecord],
        embedder: Option<&dyn TextEmbedder>,
    ) -> Result<Applied> {
        self.apply_records(batch_id, from, records, None, embedder)
    }

    /// Apply a snapshot: its records as a batch's (so applying one twice, or
    /// over newer changes, comes out the same), and, when this machine had
    /// been in step before, forget what the snapshot no longer has
    /// ([`CatchUp`]). Applied once, by the snapshot's id.
    pub fn telepathy_apply_snapshot(
        &self,
        snapshot_id: &str,
        from: &str,
        records: &[SyncRecord],
        catch_up: Option<CatchUp<'_>>,
        embedder: Option<&dyn TextEmbedder>,
    ) -> Result<Applied> {
        self.apply_records(snapshot_id, from, records, catch_up, embedder)
    }

    /// Every synced record this store holds, for a snapshot: every synced
    /// memory with its stamps, a forget for every tombstone stamped at or
    /// after `tombstones_since_ms`, and every stamped topic, on or off. Read
    /// in one transaction, and only when nothing is waiting in the outbox:
    /// `None` otherwise, since a snapshot must cover everything this machine
    /// has sent.
    pub fn telepathy_snapshot(&self, tombstones_since_ms: u64) -> Result<Option<Vec<SyncRecord>>> {
        let mut conn = self.conn();
        let tx = conn.transaction()?;
        if clock(&tx)?.is_none() {
            return Err(StoreError::Telepathy(
                "this store hasn't joined telepathy".into(),
            ));
        }
        let waiting: i64 =
            tx.query_row("SELECT COUNT(*) FROM telepathy_outbox", [], |r| r.get(0))?;
        if waiting > 0 {
            return Ok(None);
        }
        let mut records = Vec::new();
        let rows: Vec<(String, String)> = {
            let mut stmt = tx.prepare(
                "SELECT key, fields FROM memories
                 WHERE namespace IN ('episodic', 'project', 'knowledge', 'preference')
                 ORDER BY key",
            )?;
            stmt.query_map([], |r| Ok((r.get(0)?, r.get(1)?)))?
                .collect::<rusqlite::Result<_>>()?
        };
        for (key, raw) in rows {
            if !key_syncs(&key) {
                continue;
            }
            let stamps: BTreeMap<String, String> = stamps_of(&tx, &key)?
                .into_iter()
                .filter(|(name, _)| field_syncs(name))
                .collect();
            if stamps.is_empty() {
                continue;
            }
            let fields = crate::store::parse_fields(&key, &raw)?
                .into_iter()
                .filter(|(name, _)| stamps.contains_key(name))
                .collect();
            records.push(SyncRecord::Memory {
                key,
                stamps,
                fields,
            });
        }
        let tombstones: Vec<(String, String)> = {
            let mut stmt = tx.prepare("SELECT key, hlc FROM telepathy_tombstones ORDER BY key")?;
            stmt.query_map([], |r| Ok((r.get(0)?, r.get(1)?)))?
                .collect::<rusqlite::Result<_>>()?
        };
        for (key, hlc) in tombstones {
            let recent = Hlc::parse(&hlc).is_some_and(|h| h.wall >= tombstones_since_ms);
            if recent && key_syncs(&key) {
                records.push(SyncRecord::Forget { key, hlc });
            }
        }
        let suppressed: BTreeSet<String> = crate::kv::set_members_of(&tx, SUPPRESSED_TOPICS)?
            .into_iter()
            .collect();
        for (topic, hlc) in stamps_of(&tx, TOPICS_KEY)? {
            records.push(SyncRecord::Suppress {
                on: suppressed.contains(&topic),
                topic,
                hlc,
            });
        }
        Ok(Some(records))
    }

    /// This machine's clock reading if nothing is waiting in the outbox, read
    /// together, so no change can slip in between: the point at which it was
    /// last fully in step, kept with the pull position once a pull reaches
    /// the head. `None` while something waits, or before joining.
    pub fn telepathy_sync_point(&self) -> Result<Option<String>> {
        let mut conn = self.conn();
        let tx = conn.transaction()?;
        let Some(clock) = clock(&tx)? else {
            return Ok(None);
        };
        let waiting: i64 =
            tx.query_row("SELECT COUNT(*) FROM telepathy_outbox", [], |r| r.get(0))?;
        Ok((waiting == 0)
            .then(|| clock.last.map(|last| last.to_string()))
            .flatten())
    }

    fn apply_records(
        &self,
        batch_id: &str,
        from: &str,
        records: &[SyncRecord],
        catch_up: Option<CatchUp<'_>>,
        embedder: Option<&dyn TextEmbedder>,
    ) -> Result<Applied> {
        let _as = enter(Actor::Telepathy, from);
        let mut applied = Applied::default();
        let mut to_embed: Vec<String> = Vec::new();
        {
            let mut conn = self.conn();
            let tx = conn.transaction_with_behavior(TransactionBehavior::Immediate)?;
            let Some(mut clock) = clock(&tx)? else {
                return Err(StoreError::Telepathy(
                    "this store hasn't joined telepathy".into(),
                ));
            };
            if tx
                .prepare_cached("SELECT 1 FROM telepathy_batches WHERE batch_id = ?1")?
                .exists([batch_id])?
            {
                applied.seen_before = true;
                return Ok(applied);
            }
            let previous = vector_generation(&tx)?;
            let mut audit = self.recorder();
            let mut removed: Vec<String> = Vec::new();
            for record in records {
                for seen in record.clocks().into_iter().filter_map(Hlc::parse) {
                    observe(&mut clock, &seen);
                }
                let changed = match record {
                    SyncRecord::Memory {
                        key,
                        stamps,
                        fields,
                    } => apply_memory(
                        &tx,
                        &mut audit,
                        key,
                        stamps,
                        fields,
                        &self.origin_id,
                        &mut to_embed,
                    )?,
                    SyncRecord::Forget { key, hlc } => {
                        tombstone(&tx, key, hlc)?;
                        tx.prepare_cached(
                            "DELETE FROM telepathy_outbox WHERE kind = 'memory' AND key = ?1",
                        )?
                        .execute([key])?;
                        let gone =
                            crate::store::delete_memories_in(&tx, &mut audit, &[key.as_str()])?;
                        let any = !gone.is_empty();
                        removed.extend(gone);
                        any
                    }
                    SyncRecord::Suppress { topic, on, hlc } => {
                        apply_topic(&tx, &mut audit, topic, *on, hlc)?
                    }
                };
                match (changed, record) {
                    (false, _) => applied.unchanged += 1,
                    (true, SyncRecord::Memory { .. }) => applied.memories += 1,
                    (true, SyncRecord::Forget { .. }) => applied.forgets += 1,
                    (true, SyncRecord::Suppress { .. }) => applied.topics += 1,
                }
            }
            if let Some(catch_up) = catch_up {
                let gone = forget_what_left(&tx, &mut audit, records, catch_up)?;
                applied.dropped = gone.len();
                removed.extend(gone);
            }
            audit.finish(&tx)?;
            save_clock(&tx, &clock)?;
            tx.prepare_cached(
                "INSERT INTO telepathy_batches (batch_id, origin, applied_at) VALUES (?1, ?2, ?3)",
            )?
            .execute(params![batch_id, from, now()])?;
            to_embed.retain(|key| !removed.contains(key));
            self.commit_vectors(tx, previous, |index| {
                for key in &removed {
                    if let Ok(ns) = memory_namespace(key) {
                        index.remove(ns, key);
                    }
                }
            })?;
        }
        if let Some(embedder) = embedder
            && !to_embed.is_empty()
        {
            to_embed.sort();
            to_embed.dedup();
            applied.embedded = self.embed_memories(&to_embed, embedder, &mut |_, _| {})?.0;
        }
        Ok(applied)
    }
}

/// Catching up from a snapshot: forget every synced memory here that the
/// snapshot doesn't mention and that this machine already held when it was
/// last in step ([`CatchUp`]). Returns the keys that went.
fn forget_what_left(
    conn: &Connection,
    audit: &mut Recorder,
    records: &[SyncRecord],
    catch_up: CatchUp<'_>,
) -> Result<Vec<String>> {
    let mentioned: BTreeSet<&str> = records
        .iter()
        .filter_map(|record| match record {
            SyncRecord::Memory { key, .. } | SyncRecord::Forget { key, .. } => Some(key.as_str()),
            SyncRecord::Suppress { .. } => None,
        })
        .collect();
    let keys: Vec<String> = {
        let mut stmt = conn.prepare(
            "SELECT key FROM memories
             WHERE namespace IN ('episodic', 'project', 'knowledge', 'preference')
             ORDER BY key",
        )?;
        stmt.query_map([], |r| r.get(0))?
            .collect::<rusqlite::Result<_>>()?
    };
    let mut gone = Vec::new();
    for key in keys {
        if !key_syncs(&key) || mentioned.contains(key.as_str()) || catch_up.keep.contains(&key) {
            continue;
        }
        let stamps = stamps_of(conn, &key)?;
        let Some(first) = stamps.values().min() else {
            continue;
        };
        if first.as_str() > catch_up.synced {
            // Made here since, and still to be sent.
            continue;
        }
        tombstone(conn, &key, catch_up.synced)?;
        conn.prepare_cached("DELETE FROM telepathy_outbox WHERE kind = 'memory' AND key = ?1")?
            .execute([&key])?;
        gone.extend(crate::store::delete_memories_in(
            conn,
            audit,
            &[key.as_str()],
        )?);
    }
    Ok(gone)
}

/// Merge one memory record into the store. Returns whether anything here
/// changed.
fn apply_memory(
    conn: &Connection,
    audit: &mut Recorder,
    key: &str,
    stamps: &BTreeMap<String, String>,
    fields: &Fields,
    origin_id: &str,
    to_embed: &mut Vec<String>,
) -> Result<bool> {
    // A forget wins over everything for its key.
    if tombstone_of(conn, key)?.is_some() {
        return Ok(false);
    }
    let namespace = memory_namespace(key)?;
    let local = load_fields(conn, key)?;
    let local_stamps = stamps_of(conn, key)?;
    let mut merged = local.clone().unwrap_or_default();
    let mut taken = Vec::new();
    for (name, stamp) in stamps {
        if !field_syncs(name) {
            continue;
        }
        let newer = local_stamps
            .get(name)
            .is_none_or(|here| stamp.as_str() > here.as_str());
        if !newer {
            continue;
        }
        match fields.get(name) {
            Some(value) => {
                merged.insert(name.clone(), value.clone());
            }
            None => {
                merged.remove(name);
            }
        }
        taken.push((name.as_str(), stamp.as_str()));
    }
    if taken.is_empty() {
        return Ok(false);
    }
    for (name, stamp) in &taken {
        self::stamp(conn, key, name, stamp)?;
    }
    if local.as_ref() == Some(&merged) {
        return Ok(false);
    }
    let created = local.is_none();
    if created {
        if merged.is_empty() {
            return Ok(false);
        }
        // What a restore gives a memory new here: a fact extracted elsewhere
        // is a candidate (trust_of reads that from `enriched_from`), and so
        // is something daydream suggested, which only a person makes more.
        if merged.get("origin").is_some_and(|o| o == "daydream") {
            merged.insert("trust".to_owned(), "candidate".to_owned());
        }
        merged
            .entry("origin_id".to_owned())
            .or_insert_with(|| origin_id.to_owned());
    }
    match merged.get("content").filter(|c| !c.is_empty()) {
        Some(content) => {
            let hash = content_hash(content);
            merged.insert("content_hash".to_owned(), hash);
        }
        None => {
            merged.remove("content_hash");
        }
    }
    let content_moved = local.as_ref().and_then(|l| l.get("content")) != merged.get("content");
    let json = serde_json::to_string(&merged).map_err(|source| StoreError::CorruptRecord {
        key: key.to_owned(),
        source,
    })?;
    conn.prepare_cached(
        "INSERT INTO memories (key, namespace, fields) VALUES (?1, ?2, ?3)
         ON CONFLICT (key) DO UPDATE SET fields = excluded.fields",
    )?
    .execute(params![key, namespace.as_str(), json])?;
    audit.memory(conn, key, local.as_ref(), Some(&merged))?;
    if created || content_moved {
        to_embed.push(key.to_owned());
    }
    Ok(true)
}

/// Suppress or unsuppress a topic, if the change is later than the last one
/// here. Returns whether anything here changed.
fn apply_topic(
    conn: &Connection,
    audit: &mut Recorder,
    topic: &str,
    on: bool,
    hlc: &str,
) -> Result<bool> {
    let newer = stamp_of(conn, TOPICS_KEY, topic)?.is_none_or(|here| hlc > here.as_str());
    if !newer {
        return Ok(false);
    }
    stamp(conn, TOPICS_KEY, topic, hlc)?;
    let members = crate::kv::set_members_of(conn, SUPPRESSED_TOPICS)?;
    let topic = topic.to_owned();
    match (on, members.contains(&topic)) {
        (true, false) => {
            crate::kv::set_union(conn, SUPPRESSED_TOPICS, std::slice::from_ref(&topic))?;
            audit.topics(conn, SUPPRESSED_TOPICS, &[topic], &[])?;
            Ok(true)
        }
        (false, true) => {
            crate::kv::set_remove_in(conn, SUPPRESSED_TOPICS, std::slice::from_ref(&topic))?;
            audit.topics(conn, SUPPRESSED_TOPICS, &[], &[topic])?;
            Ok(true)
        }
        _ => Ok(false),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_clock_is_written_so_strings_compare_as_clocks() {
        let a = Hlc {
            wall: 1_796_000_000_000,
            counter: 7,
            node: "inst_a".into(),
        };
        assert_eq!(a.to_string(), "1796000000000-0007-inst_a");
        assert_eq!(Hlc::parse(&a.to_string()), Some(a.clone()));
        let b = Hlc {
            wall: 1_796_000_000_000,
            counter: 10,
            node: "inst_a".into(),
        };
        let c = Hlc {
            wall: 1_796_000_000_001,
            counter: 0,
            node: "inst_0".into(),
        };
        let d = Hlc {
            wall: 1_796_000_000_001,
            counter: 0,
            node: "inst_b".into(),
        };
        for (x, y) in [(&a, &b), (&b, &c), (&c, &d)] {
            assert!(x < y);
            assert!(x.to_string() < y.to_string(), "{x} < {y}");
        }
        for bad in [
            "",
            "1796000000000-0007",
            "179600000000-0007-inst_a",
            "1796000000000-007-inst_a",
            "1796000000000-0007-inst a",
            "1796000000000-0007-inst-a",
            "x796000000000-0007-inst_a",
        ] {
            assert_eq!(Hlc::parse(bad), None, "{bad}");
        }
    }

    #[test]
    fn a_clock_moves_on_even_when_the_wall_clock_goes_back() {
        let first = Hlc::next(None, 1_000, "inst_a");
        let second = Hlc::next(Some(&first), 1_000, "inst_a");
        let third = Hlc::next(Some(&second), 900, "inst_a");
        let fourth = Hlc::next(Some(&third), 2_000, "inst_a");
        assert!(first < second && second < third && third < fourth);
        assert_eq!(third.wall, 1_000);
        assert_eq!(
            fourth,
            Hlc {
                wall: 2_000,
                counter: 0,
                node: "inst_a".into()
            }
        );
        let full = Hlc {
            wall: 5,
            counter: MAX_COUNTER,
            node: "inst_a".into(),
        };
        let next = Hlc::next(Some(&full), 1, "inst_a");
        assert_eq!((next.wall, next.counter), (6, 0));
    }

    /// The exclusions are one list, and this is it: a change to it is a
    /// change to what leaves the machine.
    #[test]
    fn what_never_travels_is_this_list() {
        assert_eq!(
            NOT_SYNCED,
            [
                "trust",
                "trust_prior",
                "retired_at",
                "contradictions",
                "superseded_by",
                "supersedes",
                "recall_count",
                "last_recalled",
                "access_count",
                "last_accessed",
                "content_hash",
                "vector",
                "proposal",
            ]
        );
        for travels in [
            "content",
            "tags",
            "project",
            "licence",
            "provenance",
            "valid_from",
            "valid_to",
            "state",
            "outcome",
            "abandoned_approaches",
            "lesson",
        ] {
            assert!(field_syncs(travels), "{travels}");
        }
        assert!(key_syncs("mem:episodic:01A"));
        assert!(key_syncs("mem:knowledge:01A"));
        assert!(!key_syncs("mem:skill:x"));
        assert!(!key_syncs("meta:telepathy:position"));
    }

    #[test]
    fn records_round_trip_and_the_unknown_is_refused() {
        let record = SyncRecord::Memory {
            key: "mem:episodic:01A".into(),
            stamps: BTreeMap::from([
                ("content".into(), "1796000000000-0000-inst_a".into()),
                ("tags".into(), "1796000000000-0000-inst_a".into()),
            ]),
            fields: Fields::from([
                ("content".into(), "hello".into()),
                ("tags".into(), r#"["a","b"]"#.into()),
            ]),
        };
        let value = record.to_value();
        assert_eq!(value["fields"]["tags"], json!(["a", "b"]));
        assert_eq!(SyncRecord::from_value(&value).unwrap(), record);
        for bad in [
            json!({"kind": "trust", "key": "mem:episodic:01A"}),
            json!({"kind": "memory", "key": "mem:skill:x", "stamps": {}, "fields": {}}),
            json!({"kind": "memory", "key": "mem:episodic:01A", "stamps": {}, "fields": {"content": "x"}}),
            json!({"kind": "memory", "key": "mem:episodic:01A", "stamps": {"content": "soon"}, "fields": {}}),
            json!({"kind": "memory", "key": "mem:episodic:01A", "stamps": {"content": "1796000000000-0000-inst_a"}, "fields": {"content": 5}}),
            json!({"kind": "forget", "key": "mem:episodic:01A"}),
            json!({"kind": "suppress", "topic": "x", "hlc": "1796000000000-0000-inst_a"}),
            json!("memory"),
        ] {
            assert!(SyncRecord::from_value(&bad).is_err(), "{bad}");
        }
    }
}
