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
//! - **Registers** (`telepathy_registers`, phase 3): a memory's trust and a
//!   skill, kept with what each change had seen, so two made apart become a
//!   question for a person ([`Store::telepathy_conflicts`]) rather than
//!   one quietly winning (`telepathy_merge.rs`).
//!
//! The outbox and stamps are written by the audit recorder, in the change's
//! own transaction, from the same write paths that record themselves in the
//! audit log. A change applied from another machine runs as
//! [`Actor::Telepathy`] and is never put in the outbox, so nothing echoes.

use std::collections::{BTreeMap, BTreeSet};

use rusqlite::{Connection, OptionalExtension, TransactionBehavior, params};
use serde_json::{Map, Value, json};

use crate::audit::{Actor, AuditLevel, Recorder, SUPPRESSED_TOPICS, enter};
use crate::store::{Fields, load_fields, memory_namespace, validate_key, vector_generation};
use crate::telepathy_merge::{
    self as merge, MACHINE_STATES, SKILL, Side, TRUST, TRUST_FIELDS, UNION_FIELDS, drop_registers,
    register_of, registers_of, save_register,
};
use crate::time::now;
use crate::{Result, Store, StoreError};
use omnimem_core::{Namespace, TextEmbedder, content_hash};

/// The key topic stamps are kept under: the suppressed-topics set.
pub const TOPICS_KEY: &str = SUPPRESSED_TOPICS;

/// The memory fields that never travel. Each belongs to this machine:
///
/// - recall bookkeeping (`recall_count`, `last_recalled`, `access_count`,
///   `last_accessed`);
/// - what the store derives itself (`content_hash`, from the content) and
///   the vector, which never travels: each machine embeds what it receives;
/// - a skill's pending draft (`proposal`), which waits for this machine's
///   person.
///
/// Phase 3 took trust, contradiction links and resolutions off this list.
/// Trust travels in a register of its own ([`TRUST_FIELDS`]), links and
/// abandoned approaches as unions ([`UNION_FIELDS`]), and the supersession a
/// resolution writes (`superseded_by`, `supersedes`) as ordinary fields.
pub const NOT_SYNCED: [&str; 7] = [
    "recall_count",
    "last_recalled",
    "access_count",
    "last_accessed",
    "content_hash",
    "vector",
    "proposal",
];

/// Whether a field of a memory travels at all, in a record's fields or in
/// its trust register.
pub fn field_travels(name: &str) -> bool {
    !NOT_SYNCED.contains(&name)
}

/// Whether a field of a memory travels as a stamped field of the record
/// (latest change wins, or a union for [`UNION_FIELDS`]). Trust travels in
/// its register instead.
pub fn field_syncs(name: &str) -> bool {
    field_travels(name) && !TRUST_FIELDS.contains(&name)
}

/// The namespaces whose memories travel: all of them. A skill travels as
/// one register, the accepted body and everything with it
/// ([`crate::telepathy_merge::SKILL`]).
pub fn key_syncs(key: &str) -> bool {
    memory_namespace(key).is_ok()
}

fn is_skill(key: &str) -> bool {
    matches!(memory_namespace(key), Ok(Namespace::Skill))
}

/// The format of a batch's and a snapshot's plaintext (`"v"`) this version
/// writes. Version 2 is phase 3: memory records carry `registers`, and
/// links, resolutions, supersession and skills. A phase 1 or 2 machine
/// reads only version 1, so it stops at a version 2 batch and says to
/// update, rather than drop what it can't merge.
///
/// Version 3 is phase 4: the reading list (`feed`) and which machines fetch
/// it (`fetcher`), and a project's state kept per machine
/// ([`crate::telepathy_merge::MACHINE_STATES`]), which a phase 3 machine
/// would merge as one field and so lose a machine's.
pub const RECORD_VERSION: u64 = 3;

/// The plaintext versions this version reads.
pub fn reads_version(v: u64) -> bool {
    (1..=3).contains(&v)
}

/// A feed's URL as a record carries it: what the reading list takes, and
/// no longer than a URL needs to be.
pub fn is_feed_url(url: &str) -> bool {
    let lower = url.get(..8).unwrap_or(url).to_ascii_lowercase();
    (8..=2048).contains(&url.len())
        && (lower.starts_with("https://") || lower.starts_with("http://"))
        && !url.chars().any(|c| c.is_control() || c.is_whitespace())
}

/// The most one feed may say: a feed is a URL, a name, topics, a licence, a
/// note and a few skills.
const MAX_FEED_BYTES: usize = 64 * 1024;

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
                let mut changed = false;
                if is_skill(key) {
                    // A skill travels whole, as the body a person accepted.
                    let value = travelling(new);
                    if self.settles_now || value != travelling(old) {
                        self.set_register(conn, key, SKILL, value, &hlc)?;
                        changed = true;
                    }
                } else {
                    let names: BTreeSet<&String> = old.keys().chain(new.keys()).collect();
                    for name in names {
                        if !field_syncs(name) || old.get(name) == new.get(name) {
                            continue;
                        }
                        stamp(conn, key, name, &hlc)?;
                        changed = true;
                    }
                    let trust = trust_fields(new);
                    if self.settles_now || trust != trust_fields(old) {
                        self.set_register(conn, key, TRUST, trust, &hlc)?;
                        changed = true;
                    }
                }
                if !changed {
                    return Ok(());
                }
            }
        }
        dirty(conn, "memory", key, &hlc)
    }

    /// This machine changed a register: its new side follows every side it
    /// held, so it replaces them everywhere it arrives.
    fn set_register(
        &self,
        conn: &Connection,
        key: &str,
        name: &str,
        value: Fields,
        hlc: &str,
    ) -> Result<()> {
        let Some(me) = Hlc::parse(hlc).map(|h| h.node) else {
            return Ok(());
        };
        let held = register_of(conn, key, name)?;
        let side = merge::local_side(&held, value, &me, hlc, self.person_now);
        save_register(conn, key, name, &[side])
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

/// The fields of a memory that travel.
fn travelling(fields: &Fields) -> Fields {
    fields
        .iter()
        .filter(|(name, _)| field_travels(name))
        .map(|(k, v)| (k.clone(), v.clone()))
        .collect()
}

/// A memory's trust fields, as it holds them.
fn trust_fields(fields: &Fields) -> Fields {
    TRUST_FIELDS
        .iter()
        .filter_map(|name| fields.get(*name).map(|v| ((*name).to_owned(), v.clone())))
        .collect()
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
    drop_registers(conn, key)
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
        /// The memory's trust, or a skill's accepted body, as registers
        /// (`telepathy_merge.rs`): empty in a version 1 record.
        registers: BTreeMap<String, Vec<Side>>,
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
    /// A feed on the reading list, by its URL: the feed as the list keeps
    /// it, or `None` once it was taken off (phase 4, format 3).
    Feed {
        url: String,
        feed: Option<Value>,
        hlc: String,
    },
    /// Whether a machine fetches the reading list for the group
    /// (`TELEPATHY_FEEDS` there), which only that machine says.
    Fetcher {
        machine: String,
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

pub(crate) fn is_field_name(name: &str) -> bool {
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
                registers,
            } => {
                let fields: Map<String, Value> = fields
                    .iter()
                    .map(|(name, raw)| (name.clone(), wire_value(name, raw)))
                    .collect();
                let mut out =
                    json!({"kind": "memory", "key": key, "stamps": stamps, "fields": fields});
                if !registers.is_empty() {
                    out["registers"] = Value::Object(
                        registers
                            .iter()
                            .map(|(name, sides)| (name.clone(), merge::sides_to_value(sides)))
                            .collect(),
                    );
                }
                out
            }
            Self::Forget { key, hlc } => json!({"kind": "forget", "key": key, "hlc": hlc}),
            Self::Suppress { topic, on, hlc } => {
                json!({"kind": "suppress", "topic": topic, "on": on, "hlc": hlc})
            }
            Self::Feed { url, feed, hlc } => {
                json!({"kind": "feed", "url": url, "feed": feed, "hlc": hlc})
            }
            Self::Fetcher { machine, on, hlc } => {
                json!({"kind": "fetcher", "machine": machine, "on": on, "hlc": hlc})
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
                let mut registers = BTreeMap::new();
                if let Some(raw) = object.get("registers") {
                    let raw = raw
                        .as_object()
                        .ok_or("a memory record's registers aren't")?;
                    for (name, sides) in raw {
                        let fits = match name.as_str() {
                            TRUST => !is_skill(key),
                            SKILL => is_skill(key),
                            _ => false,
                        };
                        if !fits {
                            return Err(format!(
                                "a memory record has a register {:?} this version doesn't merge there",
                                name.chars().take(32).collect::<String>()
                            ));
                        }
                        registers.insert(name.clone(), merge::sides_from_value(sides)?);
                    }
                }
                if is_skill(key) && !fields.is_empty() {
                    return Err(
                        "a skill's record carries fields, where this version merges a skill whole"
                            .into(),
                    );
                }
                Ok(Self::Memory {
                    key: key.to_owned(),
                    stamps,
                    fields,
                    registers,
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
            Some("feed") => {
                let url = text("url").ok_or("a feed record has no URL")?;
                if !is_feed_url(url) {
                    return Err("a feed record's URL isn't one".into());
                }
                let feed = match object.get("feed") {
                    None | Some(Value::Null) => None,
                    Some(feed @ Value::Object(map)) => {
                        if map.get("url").and_then(Value::as_str) != Some(url) {
                            return Err("a feed record's feed has another URL".into());
                        }
                        if feed.to_string().len() > MAX_FEED_BYTES {
                            return Err("a feed record is larger than a feed can be".into());
                        }
                        Some(feed.clone())
                    }
                    Some(_) => return Err("a feed record's feed isn't a mapping".into()),
                };
                Ok(Self::Feed {
                    url: url.to_owned(),
                    feed,
                    hlc: hlc_text(object.get("hlc").unwrap_or(&Value::Null))?,
                })
            }
            Some("fetcher") => {
                let machine = text("machine").ok_or("a fetcher record names no machine")?;
                if !is_node(machine) {
                    return Err("a fetcher record's machine isn't one".into());
                }
                let on = object
                    .get("on")
                    .and_then(Value::as_bool)
                    .ok_or("a fetcher record doesn't say on or off")?;
                Ok(Self::Fetcher {
                    machine: machine.to_owned(),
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
            Self::Memory {
                stamps, registers, ..
            } => stamps
                .values()
                .chain(registers.values().flatten().flat_map(|s| s.vv.values()))
                .map(String::as_str)
                .collect(),
            Self::Forget { hlc, .. }
            | Self::Suppress { hlc, .. }
            | Self::Feed { hlc, .. }
            | Self::Fetcher { hlc, .. } => vec![hlc.as_str()],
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
    /// Feeds on the reading list, and machines' fetching, that changed here.
    pub entries: usize,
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
            let mut stmt = tx.prepare("SELECT key, fields FROM memories ORDER BY key")?;
            stmt.query_map([], |r| Ok((r.get(0)?, r.get(1)?)))?
                .collect::<rusqlite::Result<_>>()?
        };
        for (key, raw) in rows {
            if !key_syncs(&key) {
                continue;
            }
            let fields = crate::store::parse_fields(&key, &raw)?;
            // What is already here was decided before this machine joined,
            // so nobody can say a person made it: elsewhere it raises no
            // trust and writes no skill without a person there.
            if is_skill(&key) {
                let held = register_of(&tx, &key, SKILL)?;
                let side = merge::local_side(&held, travelling(&fields), origin, &hlc, false);
                save_register(&tx, &key, SKILL, &[side])?;
            } else {
                for name in fields.keys().filter(|n| field_syncs(n)) {
                    stamp(&tx, &key, name, &hlc)?;
                }
                let trust = trust_fields(&fields);
                if !trust.is_empty() {
                    let held = register_of(&tx, &key, TRUST)?;
                    let side = merge::local_side(&held, trust, origin, &hlc, false);
                    save_register(&tx, &key, TRUST, &[side])?;
                }
            }
            dirty(&tx, "memory", &key, &hlc)?;
            seeded += 1;
        }
        for topic in crate::kv::set_members_of(&tx, SUPPRESSED_TOPICS)? {
            stamp(&tx, TOPICS_KEY, &topic, &hlc)?;
            dirty(&tx, "topic", &topic, &hlc)?;
            seeded += 1;
        }
        // Feeds keep the clock of their last change: joining again sends
        // them as they are, and the reading list itself is read by the app.
        for (kind, id, _, _) in entries(&tx)? {
            dirty(&tx, &kind, &id, &hlc)?;
        }
        tx.commit()?;
        Ok(seeded)
    }

    /// Which machine set the trust a memory has now, as its register holds
    /// it: none when this store hasn't joined, the memory has no register,
    /// or two machines' trusts are in dispute.
    pub fn telepathy_trust_origin(&self, key: &str) -> Result<Option<TrustOrigin>> {
        if is_skill(key) {
            return Ok(None);
        }
        let conn = self.conn();
        let Some(local) = load_fields(&conn, key)? else {
            return Ok(None);
        };
        let sides = register_of(&conn, key, TRUST)?;
        if merge::effective_trust(&local, &sides).1 {
            return Ok(None);
        }
        Ok(merge::latest(&sides).map(|side| TrustOrigin {
            machine: side.machine.clone(),
            at: Hlc::parse(&side.at).map(|h| h.wall as f64 / 1000.0),
            person: side.person,
        }))
    }

    /// Give each memory the trust its register says another machine set,
    /// where this store held it back. Before 7.3 was released an incoming
    /// change could raise trust only when a person made it, so a memory
    /// confirmed on one machine (or confirmed there before it joined)
    /// arrived elsewhere as a candidate even though its register held the
    /// confirmation. Now that trust is taken as sent, this applies what is
    /// already held, once a store (`meta:telepathy:trust-taken`), audited
    /// as telepathy's with the machine that set it. Nothing goes in the
    /// outbox: every machine works this out from the registers it holds.
    /// Returns how many memories changed.
    pub fn telepathy_take_held_trust(&self) -> Result<usize> {
        if self.string_get(TRUST_TAKEN_KEY)?.is_some() {
            return Ok(0);
        }
        let Some(me) = self.telepathy_origin()? else {
            return Ok(0);
        };
        let labels = self.telepathy_labels()?;
        let _as = enter(Actor::Telepathy, "");
        let mut changed = 0;
        {
            let mut conn = self.conn();
            let tx = conn.transaction_with_behavior(TransactionBehavior::Immediate)?;
            let keys: Vec<String> = {
                let mut stmt =
                    tx.prepare("SELECT key FROM telepathy_registers WHERE name = ?1 ORDER BY key")?;
                stmt.query_map([TRUST], |r| r.get(0))?
                    .collect::<rusqlite::Result<_>>()?
            };
            let mut audit = self.recorder();
            for key in keys {
                if is_skill(&key) {
                    continue;
                }
                let Some(local) = load_fields(&tx, &key)? else {
                    continue;
                };
                let sides = register_of(&tx, &key, TRUST)?;
                let (effective, disputed) = merge::effective_trust(&local, &sides);
                let Some(side) = merge::latest(&sides) else {
                    continue;
                };
                if disputed || side.machine == me {
                    continue;
                }
                let mut merged = local.clone();
                for name in TRUST_FIELDS {
                    merged.remove(name);
                }
                merged.extend(effective);
                if trust_fields(&merged) == trust_fields(&local) {
                    continue;
                }
                let namespace = memory_namespace(&key)?;
                let json =
                    serde_json::to_string(&merged).map_err(|source| StoreError::CorruptRecord {
                        key: key.clone(),
                        source,
                    })?;
                tx.prepare_cached(
                    "INSERT INTO memories (key, namespace, fields) VALUES (?1, ?2, ?3)
                     ON CONFLICT (key) DO UPDATE SET fields = excluded.fields",
                )?
                .execute(params![key, namespace.as_str(), json])?;
                if crate::store::trust_of(&local) != crate::store::trust_of(&merged) {
                    audit.trust_from = Some(origin_detail(side, &labels));
                }
                audit.memory(&tx, &key, Some(&local), Some(&merged))?;
                changed += 1;
            }
            tx.commit()?;
        }
        self.string_set(TRUST_TAKEN_KEY, "1", None)?;
        Ok(changed)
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
        tx.execute("DELETE FROM telepathy_registers", [])?;
        tx.execute("DELETE FROM telepathy_entries", [])?;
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
            } else if kind == FEED || kind == FETCHER {
                entry_of(&conn, &kind, &key)?
                    .and_then(|(value, hlc)| entry_record(&kind, &key, value, hlc))
            } else if let Some(fields) = load_fields(&conn, &key)? {
                Some(memory_record(&conn, &key, fields)?)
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
            let mut stmt = tx.prepare("SELECT key, fields FROM memories ORDER BY key")?;
            stmt.query_map([], |r| Ok((r.get(0)?, r.get(1)?)))?
                .collect::<rusqlite::Result<_>>()?
        };
        for (key, raw) in rows {
            if !key_syncs(&key) {
                continue;
            }
            let fields = crate::store::parse_fields(&key, &raw)?;
            let record = memory_record(&tx, &key, fields)?;
            if matches!(&record, SyncRecord::Memory { stamps, registers, .. }
                if stamps.is_empty() && registers.is_empty())
            {
                continue;
            }
            records.push(record);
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
        // Every feed, a removed one too (a URL and a clock), so a machine
        // away for any length of time still learns it went.
        for (kind, id, value, hlc) in entries(&tx)? {
            records.extend(entry_record(&kind, &id, value, hlc));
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
        let labels = self.telepathy_labels()?;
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
                        registers,
                    } => apply_memory(
                        &tx,
                        &mut audit,
                        Incoming {
                            key,
                            stamps,
                            fields,
                            registers,
                        },
                        &self.origin_id,
                        &labels,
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
                    SyncRecord::Feed { url, feed, hlc } => {
                        let value = feed.as_ref().map(merge::canonical);
                        apply_entry(&tx, FEED, url, value.as_deref(), hlc)?
                    }
                    SyncRecord::Fetcher { machine, on, hlc } => {
                        apply_entry(&tx, FETCHER, machine, Some(&on.to_string()), hlc)?
                    }
                };
                match (changed, record) {
                    (false, _) => applied.unchanged += 1,
                    (true, SyncRecord::Memory { .. }) => applied.memories += 1,
                    (true, SyncRecord::Forget { .. }) => applied.forgets += 1,
                    (true, SyncRecord::Suppress { .. }) => applied.topics += 1,
                    (true, SyncRecord::Feed { .. } | SyncRecord::Fetcher { .. }) => {
                        applied.entries += 1;
                    }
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
            SyncRecord::Suppress { .. } | SyncRecord::Feed { .. } | SyncRecord::Fetcher { .. } => {
                None
            }
        })
        .collect();
    let keys: Vec<String> = {
        let mut stmt = conn.prepare("SELECT key FROM memories ORDER BY key")?;
        stmt.query_map([], |r| r.get(0))?
            .collect::<rusqlite::Result<_>>()?
    };
    let mut gone = Vec::new();
    for key in keys {
        if !key_syncs(&key) || mentioned.contains(key.as_str()) || catch_up.keep.contains(&key) {
            continue;
        }
        let stamps = stamps_of(conn, &key)?;
        let registers = registers_of(conn, &key)?;
        let Some(first) = stamps
            .values()
            .chain(registers.values().flatten().map(|s| &s.at))
            .min()
        else {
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

/// One memory record, as [`apply_memory`] takes it.
struct Incoming<'a> {
    key: &'a str,
    stamps: &'a BTreeMap<String, String>,
    fields: &'a Fields,
    registers: &'a BTreeMap<String, Vec<Side>>,
}

/// The record a memory sends as it is now: every stamped field that travels
/// with its stamp, and its registers.
fn memory_record(conn: &Connection, key: &str, fields: Fields) -> Result<SyncRecord> {
    let stamps: BTreeMap<String, String> = stamps_of(conn, key)?
        .into_iter()
        .filter(|(name, _)| field_syncs(name) && !is_skill(key))
        .collect();
    let fields = fields
        .into_iter()
        .filter(|(name, _)| stamps.contains_key(name))
        .collect();
    Ok(SyncRecord::Memory {
        key: key.to_owned(),
        stamps,
        fields,
        registers: registers_of(conn, key)?,
    })
}

/// Merge one memory record into the store. Returns whether anything here
/// changed.
///
/// - A stamped field takes whichever side changed it later, except a list
///   that is only added to ([`UNION_FIELDS`]), which takes the union.
/// - Trust merges as a register. A change made after seeing this machine's
///   applies, whoever made it, so what one machine confirmed is confirmed
///   on all of them; two made apart put the memory in dispute. The audit
///   row says which machine set the trust ([`origin_detail`]).
/// - A skill merges as a register too, and its body is written only when it
///   is the body already here or a person accepted it: otherwise it waits
///   here for a person ([`Store::telepathy_conflicts`]).
fn apply_memory(
    conn: &Connection,
    audit: &mut Recorder,
    record: Incoming<'_>,
    origin_id: &str,
    labels: &BTreeMap<String, String>,
    to_embed: &mut Vec<String>,
) -> Result<bool> {
    let mut trust_origin: Option<Map<String, Value>> = None;
    let Incoming {
        key,
        stamps,
        fields,
        registers,
    } = record;
    // A forget wins over everything for its key.
    if tombstone_of(conn, key)?.is_some() {
        return Ok(false);
    }
    let namespace = memory_namespace(key)?;
    let local = load_fields(conn, key)?;
    let local_stamps = stamps_of(conn, key)?;
    let mut merged = local.clone().unwrap_or_default();
    let mut moved = false;
    for (name, stamp) in stamps {
        if !field_syncs(name) || is_skill(key) {
            continue;
        }
        let newer = local_stamps
            .get(name)
            .is_none_or(|here| stamp.as_str() > here.as_str());
        let per_machine = name == MACHINE_STATES;
        if per_machine || UNION_FIELDS.contains(&name.as_str()) {
            let (here, theirs) = (
                merged.get(name).map(String::as_str),
                fields.get(name).map(String::as_str),
            );
            let union = if per_machine {
                merge::merge_per_machine(here, theirs)
            } else {
                merge::merge_list(name, here, theirs)
            };
            if let Some(text) = union {
                merged.insert(name.clone(), text);
                moved = true;
            }
            if newer {
                self::stamp(conn, key, name, stamp)?;
                moved = true;
            }
            continue;
        }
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
        self::stamp(conn, key, name, stamp)?;
        moved = true;
    }
    if let Some(incoming) = registers.get(TRUST).filter(|_| !is_skill(key)) {
        let held = register_of(conn, key, TRUST)?;
        let sides = merge::merge_sides(&held, incoming);
        if sides != held {
            save_register(conn, key, TRUST, &sides)?;
            moved = true;
            let (effective, disputed) = merge::effective_trust(&merged, &sides);
            for name in TRUST_FIELDS {
                merged.remove(name);
            }
            merged.extend(effective);
            // The trust the originating machine holds is taken as it is,
            // raised or lowered, so a memory confirmed on one machine needn't
            // be confirmed again on each of the others. Which machine set it
            // goes in the audit row.
            if !disputed && let Some(side) = merge::latest(&sides).filter(|s| !held.contains(s)) {
                trust_origin = Some(origin_detail(side, labels));
            }
        }
    }
    if let Some(incoming) = registers.get(SKILL).filter(|_| is_skill(key)) {
        let held = register_of(conn, key, SKILL)?;
        let sides = merge::merge_sides(&held, incoming);
        if sides != held {
            save_register(conn, key, SKILL, &sides)?;
            moved = true;
            if let Some(pick) = merge::latest(&sides) {
                let body = |f: &Fields| f.get("body").cloned().unwrap_or_default();
                let same_body = local.as_ref().is_some_and(|l| body(l) == body(&pick.value));
                let by_person = sides
                    .iter()
                    .any(|s| s.person && !held.contains(s) && body(&s.value) == body(&pick.value));
                // Nothing writes a skill's body here without a person: one
                // nobody accepted waits for this machine's person.
                if same_body || by_person {
                    merged.retain(|name, _| !field_travels(name));
                    merged.extend(pick.value.clone());
                }
            }
        }
    }
    if !moved || local.as_ref() == Some(&merged) {
        return Ok(false);
    }
    let created = local.is_none();
    if created {
        if merged.is_empty() {
            return Ok(false);
        }
        // A record from a phase 1 or 2 machine carries no trust, so a memory
        // new here takes what a restore would give it: a fact extracted
        // elsewhere is a candidate (trust_of reads that from
        // `enriched_from`), and so is something daydream suggested, which
        // only a person makes more. A version 2 record carries daydream's
        // `candidate` in its trust register, so this is only for the older.
        if !registers.contains_key(TRUST) && merged.get("origin").is_some_and(|o| o == "daydream") {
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
    let trust_moved = local
        .as_ref()
        .is_none_or(|l| crate::store::trust_of(l) != crate::store::trust_of(&merged));
    audit.trust_from = trust_origin.filter(|_| trust_moved);
    audit.memory(conn, key, local.as_ref(), Some(&merged))?;
    if created || content_moved || is_skill(key) {
        to_embed.push(key.to_owned());
    }
    Ok(true)
}

/// What the audit row of a trust telepathy brought records about where it
/// came from: the machine that set it (`trusted_on`, its instance id, which
/// never changes, and the label OmniMem Cloud gave it then), when, and
/// whether a person set it there. A side from before that machine joined
/// has no person to name, and says so with `false`.
fn origin_detail(side: &Side, labels: &BTreeMap<String, String>) -> Map<String, Value> {
    let mut out = Map::new();
    out.insert("trusted_on".into(), side.machine.clone().into());
    if let Some(label) = labels.get(&side.machine) {
        out.insert("trusted_on_label".into(), label.clone().into());
    }
    if let Some(at) = Hlc::parse(&side.at) {
        out.insert(
            "trusted_at".into(),
            crate::time::iso8601_utc(at.wall as f64 / 1000.0).into(),
        );
    }
    out.insert("trusted_by_person".into(), side.person.into());
    out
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

// -- the reading list and its fetchers (phase 4) -------------------------------

/// The kinds of entry: a feed by its URL, and a machine's fetching by its
/// instance id.
const FEED: &str = "feed";
const FETCHER: &str = "fetcher";

fn entry_of(conn: &Connection, kind: &str, id: &str) -> Result<Option<(Option<String>, String)>> {
    Ok(conn
        .prepare_cached("SELECT value, hlc FROM telepathy_entries WHERE kind = ?1 AND id = ?2")?
        .query_row([kind, id], |r| Ok((r.get(0)?, r.get(1)?)))
        .optional()?)
}

type EntryRow = (String, String, Option<String>, String);

fn entries(conn: &Connection) -> Result<Vec<EntryRow>> {
    let mut stmt = conn
        .prepare_cached("SELECT kind, id, value, hlc FROM telepathy_entries ORDER BY kind, id")?;
    let rows = stmt.query_map([], |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?)))?;
    Ok(rows.collect::<rusqlite::Result<_>>()?)
}

fn put_entry(
    conn: &Connection,
    kind: &str,
    id: &str,
    value: Option<&str>,
    hlc: &str,
) -> Result<()> {
    conn.prepare_cached(
        "INSERT INTO telepathy_entries (kind, id, value, hlc) VALUES (?1, ?2, ?3, ?4)
         ON CONFLICT (kind, id) DO UPDATE SET value = excluded.value, hlc = excluded.hlc",
    )?
    .execute(params![kind, id, value, hlc])?;
    Ok(())
}

/// An entry as a record carries it, or `None` for one this can't read.
fn entry_record(kind: &str, id: &str, value: Option<String>, hlc: String) -> Option<SyncRecord> {
    match kind {
        FEED => Some(SyncRecord::Feed {
            url: id.to_owned(),
            feed: match value {
                None => None,
                Some(text) => Some(serde_json::from_str(&text).ok()?),
            },
            hlc,
        }),
        FETCHER => Some(SyncRecord::Fetcher {
            machine: id.to_owned(),
            on: value.as_deref() == Some("true"),
            hlc,
        }),
        _ => None,
    }
}

/// Take an entry from elsewhere if it changed later than the one here.
/// Returns whether what it says here changed.
fn apply_entry(
    conn: &Connection,
    kind: &str,
    id: &str,
    value: Option<&str>,
    hlc: &str,
) -> Result<bool> {
    let here = entry_of(conn, kind, id)?;
    if here.as_ref().is_some_and(|(_, at)| at.as_str() >= hlc) {
        return Ok(false);
    }
    put_entry(conn, kind, id, value, hlc)?;
    Ok(here.is_none_or(|(was, _)| was.as_deref() != value))
}

impl Store {
    /// Feeds changed on this machine's reading list (`changed`, by URL, each
    /// as the list keeps it) and taken off it (`removed`), recorded as
    /// changes made now and put in the outbox. One that says what is held
    /// already changes nothing. Nothing before joining. Returns how many
    /// changed.
    pub fn telepathy_note_feeds(
        &self,
        changed: &BTreeMap<String, Value>,
        removed: &[String],
    ) -> Result<usize> {
        let mut conn = self.conn();
        let tx = conn.transaction_with_behavior(TransactionBehavior::Immediate)?;
        if clock(&tx)?.is_none() {
            return Ok(0);
        }
        let held: BTreeMap<String, Option<String>> = entries(&tx)?
            .into_iter()
            .filter(|(kind, ..)| kind == FEED)
            .map(|(_, id, value, _)| (id, value))
            .collect();
        let mut changes: Vec<(String, Option<String>)> = Vec::new();
        for (url, feed) in changed {
            if !is_feed_url(url) {
                continue;
            }
            let text = merge::canonical(feed);
            if held
                .get(url)
                .is_none_or(|here| here.as_deref() != Some(text.as_str()))
            {
                changes.push((url.clone(), Some(text)));
            }
        }
        for url in removed {
            if held.get(url).is_some_and(Option::is_some) && !changed.contains_key(url) {
                changes.push((url.clone(), None));
            }
        }
        if changes.is_empty() {
            return Ok(0);
        }
        let hlc = tick(&tx)?.expect("joined");
        for (url, value) in &changes {
            put_entry(&tx, FEED, url, value.as_deref(), &hlc)?;
            dirty(&tx, FEED, url, &hlc)?;
        }
        tx.commit()?;
        Ok(changes.len())
    }

    /// The reading list as telepathy holds it: every feed not taken off, by
    /// URL.
    pub fn telepathy_feeds(&self) -> Result<BTreeMap<String, Value>> {
        let conn = self.conn();
        Ok(entries(&conn)?
            .into_iter()
            .filter(|(kind, ..)| kind == FEED)
            .filter_map(|(_, url, value, _)| {
                Some((url, serde_json::from_str(value.as_deref()?).ok()?))
            })
            .collect())
    }

    /// Say whether this machine fetches the reading list for the group, if
    /// that isn't what it last said. Nothing before joining. Returns
    /// whether it said anything.
    pub fn telepathy_note_fetcher(&self, on: bool) -> Result<bool> {
        let mut conn = self.conn();
        let tx = conn.transaction_with_behavior(TransactionBehavior::Immediate)?;
        let Some(me) = clock(&tx)?.map(|c| c.origin) else {
            return Ok(false);
        };
        let value = on.to_string();
        let held = entry_of(&tx, FETCHER, &me)?;
        // A machine that never fetched has nothing to say until it does.
        if held
            .as_ref()
            .map_or(!on, |(v, _)| v.as_deref() == Some(value.as_str()))
        {
            return Ok(false);
        }
        let hlc = tick(&tx)?.expect("joined");
        put_entry(&tx, FETCHER, &me, Some(&value), &hlc)?;
        dirty(&tx, FETCHER, &me, &hlc)?;
        tx.commit()?;
        Ok(true)
    }

    /// Whether each machine that has said so fetches the reading list, by
    /// instance id.
    pub fn telepathy_fetchers(&self) -> Result<BTreeMap<String, bool>> {
        let conn = self.conn();
        Ok(entries(&conn)?
            .into_iter()
            .filter(|(kind, ..)| kind == FETCHER)
            .map(|(_, id, value, _)| (id, value.as_deref() == Some("true")))
            .collect())
    }

    /// `updates` to the project context `key`, and this machine's own entry
    /// in its state per machine ([`MACHINE_STATES`]), stamped with a fresh
    /// reading of the clock, read and written in one transaction so an entry
    /// that arrives meanwhile is kept. `false`, writing nothing, when the
    /// store hasn't joined telepathy.
    pub fn telepathy_project_state(
        &self,
        key: &str,
        updates: &Fields,
        mut entry: Map<String, Value>,
    ) -> Result<bool> {
        validate_key(key)?;
        let namespace = memory_namespace(key)?;
        let mut conn = self.conn();
        let tx = conn.transaction_with_behavior(TransactionBehavior::Immediate)?;
        let Some(me) = clock(&tx)?.map(|c| c.origin) else {
            return Ok(false);
        };
        let at = tick(&tx)?.expect("joined");
        let existing = load_fields(&tx, key)?;
        let mut states = merge::per_machine(
            existing
                .as_ref()
                .and_then(|f| f.get(MACHINE_STATES))
                .map(String::as_str),
        );
        entry.insert("at".to_owned(), Value::String(at));
        states.insert(me, Value::Object(entry));
        let mut all = updates.clone();
        all.insert(MACHINE_STATES.to_owned(), merge::per_machine_text(&states));
        let mut audit = self.recorder();
        crate::store::merge_audited_into(
            &tx,
            &mut audit,
            key,
            namespace,
            existing,
            &all,
            &self.origin_id,
        )?;
        audit.finish(&tx)?;
        tx.commit()?;
        Ok(true)
    }
}

// -- conflicts ----------------------------------------------------------------

/// Where the group's machine labels are kept, from the relay's answer to an
/// ask: instance id to label.
const LABELS_KEY: &str = "meta:telepathy:machines";

/// Set once [`Store::telepathy_take_held_trust`] has run on this store.
const TRUST_TAKEN_KEY: &str = "meta:telepathy:trust-taken";

/// What a conflict is about.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ConflictKind {
    /// Two machines changed a memory's trust without seeing each other.
    Trust,
    /// Two machines accepted different bodies of one skill, or one arrived
    /// that nobody here has accepted.
    Skill,
    /// Two machines resolved one contradiction without seeing each other.
    Resolution,
}

impl ConflictKind {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Trust => "trust",
            Self::Skill => "skill",
            Self::Resolution => "resolution",
        }
    }

    pub fn parse(raw: &str) -> Option<Self> {
        match raw {
            "trust" => Some(Self::Trust),
            "skill" => Some(Self::Skill),
            "resolution" => Some(Self::Resolution),
            _ => None,
        }
    }
}

/// One side of a conflict: what one machine said.
#[derive(Debug, Clone, PartialEq)]
pub struct ConflictSide {
    /// The instance id of the machine that said it (empty for a resolution
    /// made before this machine joined).
    pub machine: String,
    /// For trust, `{"trust": …, "fields": {…}}`, what it reads as and the
    /// fields it sets; for a skill, its fields; for a
    /// resolution, the resolution (without its history).
    pub value: Value,
    /// A person made it.
    pub person: bool,
    /// This is what the memory holds here now.
    pub current: bool,
}

/// Where a memory's trust was set ([`Store::telepathy_trust_origin`]).
#[derive(Debug, Clone, PartialEq)]
pub struct TrustOrigin {
    /// The instance id of the machine that set it.
    pub machine: String,
    /// When, in Unix seconds.
    pub at: Option<f64>,
    /// Whether a person set it there (the panel, the CLI, an approval). A
    /// trust held before that machine joined says `false`.
    pub person: bool,
}

/// A question telepathy leaves for a person: the sides, and nothing chosen.
#[derive(Debug, Clone, PartialEq)]
pub struct Conflict {
    pub kind: ConflictKind,
    pub key: String,
    /// The other memory of a contradiction's pair.
    pub other: Option<String>,
    pub sides: Vec<ConflictSide>,
}

/// What telepathy's audit rows are filed under.
pub const AUDIT_KEY: &str = "telepathy";

impl Store {
    /// A person's act on telepathy itself (joining, pairing, leaving) in the
    /// audit log, as whoever the thread says is acting (`enter`). `detail`
    /// is switches and counts only, never a code or a key.
    pub fn telepathy_audit(&self, action: &str, detail: Map<String, Value>) -> Result<()> {
        let mut conn = self.conn();
        let tx = conn.transaction()?;
        self.recorder()
            .event(&tx, action, AuditLevel::Lifecycle, AUDIT_KEY, detail)?;
        tx.commit()?;
        Ok(())
    }

    /// This machine's instance id, once it has joined telepathy.
    pub fn telepathy_origin(&self) -> Result<Option<String>> {
        Ok(clock(&self.conn())?.map(|c| c.origin))
    }

    /// The group's machines by instance id, with the label each has in
    /// OmniMem Cloud, as the relay last said.
    pub fn telepathy_labels(&self) -> Result<BTreeMap<String, String>> {
        Ok(self
            .string_get(LABELS_KEY)?
            .and_then(|text| serde_json::from_str(&text).ok())
            .unwrap_or_default())
    }

    /// Keep the group's machine labels, for the panel to say which machine
    /// said what.
    pub fn telepathy_keep_labels(&self, labels: &BTreeMap<String, String>) -> Result<()> {
        let text = serde_json::to_string(labels).map_err(|source| StoreError::CorruptRecord {
            key: LABELS_KEY.to_owned(),
            source,
        })?;
        self.string_set(LABELS_KEY, &text, None)
    }

    /// Every conflict waiting for a person here, by kind and key. The same on
    /// every machine once they are in step, since each is worked out from
    /// what travels, except a skill that arrived without a person's
    /// acceptance, which waits only where it was refused.
    pub fn telepathy_conflicts(&self) -> Result<Vec<Conflict>> {
        let conn = self.conn();
        let mut out = Vec::new();
        let rows: Vec<(String, String, String)> = {
            let mut stmt = conn
                .prepare("SELECT key, name, sides FROM telepathy_registers ORDER BY key, name")?;
            stmt.query_map([], |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)))?
                .collect::<rusqlite::Result<_>>()?
        };
        let here = clock(&conn)?.map(|c| c.origin).unwrap_or_default();
        for (key, name, raw) in rows {
            let Some(row) = load_fields(&conn, &key)? else {
                continue;
            };
            let Ok(sides) = serde_json::from_str::<Value>(&raw)
                .map_err(|e| e.to_string())
                .and_then(|v| merge::sides_from_value(&v))
            else {
                continue;
            };
            if name == TRUST {
                let trusts: BTreeSet<String> = sides
                    .iter()
                    .map(|s| merge::trust_value(&row, &s.value))
                    .collect();
                if trusts.len() < 2 {
                    continue;
                }
                out.push(Conflict {
                    kind: ConflictKind::Trust,
                    key,
                    other: None,
                    sides: sides
                        .iter()
                        .map(|s| ConflictSide {
                            machine: s.machine.clone(),
                            value: json!({
                                "trust": merge::trust_value(&row, &s.value),
                                "fields": s.value,
                            }),
                            person: s.person,
                            current: false,
                        })
                        .collect(),
                });
            } else {
                let body = |f: &Fields| f.get("body").cloned().unwrap_or_default();
                let bodies: BTreeSet<String> = sides.iter().map(|s| body(&s.value)).collect();
                let latest = merge::latest(&sides).map(|s| body(&s.value));
                let waiting = latest.as_ref().is_some_and(|b| *b != body(&row));
                if bodies.len() < 2 && !waiting {
                    continue;
                }
                let fields = |f: &Fields| {
                    Value::Object(
                        f.iter()
                            .map(|(k, v)| (k.clone(), Value::String(v.clone())))
                            .collect(),
                    )
                };
                let mut listed: Vec<ConflictSide> = Vec::new();
                if waiting {
                    listed.push(ConflictSide {
                        machine: here.clone(),
                        value: fields(&travelling(&row)),
                        person: true,
                        current: true,
                    });
                }
                for side in &sides {
                    if listed.iter().any(|l| l.value["body"] == body(&side.value)) {
                        continue;
                    }
                    listed.push(ConflictSide {
                        machine: side.machine.clone(),
                        value: fields(&side.value),
                        person: side.person,
                        current: body(&side.value) == body(&row),
                    });
                }
                out.push(Conflict {
                    kind: ConflictKind::Skill,
                    key,
                    other: None,
                    sides: listed,
                });
            }
        }
        // Resolutions made apart, kept on the link side by side.
        let linked: Vec<(String, String)> = {
            let mut stmt = conn.prepare(&format!(
                "SELECT key, fields FROM memories WHERE {} ORDER BY key",
                crate::schema::LINKED_CONDITION
            ))?;
            stmt.query_map([], |r| Ok((r.get(0)?, r.get(1)?)))?
                .collect::<rusqlite::Result<_>>()?
        };
        for (key, raw) in linked {
            let row = crate::store::parse_fields(&key, &raw)?;
            let links: Vec<Value> = row
                .get("contradictions")
                .and_then(|l| serde_json::from_str(l).ok())
                .unwrap_or_default();
            for link in links {
                let Some(other) = link.get("key").and_then(Value::as_str) else {
                    continue;
                };
                let Some(resolution) = link.get("resolution") else {
                    continue;
                };
                let beside = resolution
                    .get("concurrent")
                    .and_then(Value::as_array)
                    .cloned()
                    .unwrap_or_default();
                // Each pair once, from its lower key.
                if beside.is_empty() || other <= key.as_str() {
                    continue;
                }
                let strip = |r: &Value| {
                    let mut r = r.clone();
                    if let Some(map) = r.as_object_mut() {
                        map.remove("history");
                        map.remove("concurrent");
                    }
                    r
                };
                let side = |r: &Value, current: bool| ConflictSide {
                    machine: r
                        .get("machine")
                        .and_then(Value::as_str)
                        .unwrap_or_default()
                        .to_owned(),
                    value: strip(r),
                    person: r.get("resolved_by").and_then(Value::as_str) != Some("mcp"),
                    current,
                };
                let mut sides = vec![side(resolution, true)];
                sides.extend(beside.iter().map(|r| side(r, false)));
                out.push(Conflict {
                    kind: ConflictKind::Resolution,
                    key: key.clone(),
                    other: Some(other.to_owned()),
                    sides,
                });
            }
        }
        Ok(out)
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
            "contradictions",
            "superseded_by",
            "supersedes",
        ] {
            assert!(field_syncs(travels), "{travels}");
        }
        for in_its_register in TRUST_FIELDS {
            assert!(field_travels(in_its_register) && !field_syncs(in_its_register));
        }
        assert!(key_syncs("mem:episodic:01A"));
        assert!(key_syncs("mem:knowledge:01A"));
        assert!(key_syncs("mem:skill:gen:rust"));
        assert!(!key_syncs("meta:telepathy:position"));
        assert!(reads_version(1) && reads_version(2) && reads_version(3) && !reads_version(4));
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
            registers: BTreeMap::new(),
        };
        let value = record.to_value();
        assert_eq!(value["fields"]["tags"], json!(["a", "b"]));
        assert_eq!(SyncRecord::from_value(&value).unwrap(), record);
        for bad in [
            json!({"kind": "trust", "key": "mem:episodic:01A"}),
            json!({"kind": "memory", "key": "mem:skill:x", "stamps": {"body": "1796000000000-0000-inst_a"}, "fields": {"body": "x"}}),
            json!({"kind": "memory", "key": "mem:episodic:01A", "stamps": {}, "fields": {}, "registers": {"skill": []}}),
            json!({"kind": "memory", "key": "mem:episodic:01A", "stamps": {}, "fields": {}, "registers": {"trust": [{"value": {"trust": "accepted"}, "vv": {"inst_b": "1796000000000-0000-inst_b"}, "machine": "inst_a", "at": "1796000000000-0000-inst_b", "person": true}]}}),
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
