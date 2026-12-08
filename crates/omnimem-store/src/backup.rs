//! 6.x backup files: `dump_to_file` JSON in, and out again in the same shape.
//!
//! Import follows `restore_from_file`: hashes merge, and a record already in
//! the store with an `updated_at` at least as new as the backup's is left
//! alone. Then the migrations run, and every restored memory is re-embedded,
//! because backups never carried vectors; so is any memory already in the
//! store without a vector, so a restore that was cut short can be re-run.
//!
//! A backup may also carry the audit log, as a top-level `audit` list of
//! rows (7 only, and only when asked for: it can be large, and at the `full`
//! level it holds memory text). A restore adds rows it doesn't have.
//!
//! A backup may also carry the RSS reading list, as a top-level `feeds` list
//! beside `metadata` and `data` (7 only; 6.x reads neither the key nor
//! needs it). The store keeps it as it came and never interprets it: the
//! engine, which knows where `feeds.yml` lives, checks and merges it.
//!
//! Two deliberate differences from 6.x. Recall logs keep their 30-day expiry
//! (Python restored them with none, so an old dump resurrected them forever),
//! and ones already past it are skipped. And every migration runs, not only
//! licence and provenance, because importing is how a 6.x store arrives.

use std::collections::{BTreeMap, BTreeSet};
use std::fs::{self, OpenOptions};
use std::io::Write;
use std::path::Path;
use std::sync::atomic::{AtomicU64, Ordering};

use omnimem_core::TextEmbedder;
use serde::Serialize;
use serde_json::{Map, Value, json};
use tracing::{info, warn};

use crate::kv::{hash_merge_expiring, set_union};
use crate::migrations::MigrationReport;
use crate::store::{
    discovery_text, load_fields, memory_namespace, merge_audited_into, validate_key, write_vector,
};
use crate::time::{iso8601_utc, now};
use crate::trust_of;
use crate::{Fields, Result, Store, StoreError};

/// The key families a backup carries, as `dump_all` exported them.
pub const BACKUP_KEY_PREFIXES: [&str; 4] = ["mem:", "topics:", "log:recall:", "meta:"];

/// Where telepathy keeps its pull position and the last word from the
/// relay. Backups leave it out: it belongs to the machine.
pub const TELEPATHY_KV_PREFIX: &str = "meta:telepathy:";

/// Recall logs expire after this long, as the recall pipeline sets them.
const RECALL_LOG_TTL: f64 = 30.0 * 86_400.0;

/// Texts per embedding call.
const EMBED_BATCH: usize = 32;

const NAMESPACE_COUNTS: [&str; 5] = ["episodic", "project", "knowledge", "preference", "skill"];

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct BackupFile {
    pub metadata: Value,
    pub data: Map<String, Value>,
    /// The reading list's feed mappings, when the backup was made with them.
    /// `None` is a backup without feeds, every 6.x one among them.
    pub feeds: Option<Vec<Value>>,
    /// The audit log's rows, when the backup was made with them.
    pub audit: Option<Vec<Value>>,
    /// The daydream tables (session log index, signals, scrub rules), when
    /// the store held any. `None` for every store that never read a log, and
    /// for every backup made before 7.2. [`Store::restore_backup`] leaves it
    /// alone: it is merged by [`Store::restore_daydream`], through the gate.
    pub daydream: Option<Value>,
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize)]
pub struct ImportReport {
    /// Memories written (new, or newer than what the store had).
    pub memories: usize,
    /// Non-memory hashes written: tool metrics, maintenance counters, recall logs.
    pub other_records: usize,
    pub sets: usize,
    pub skipped_older: usize,
    pub skipped_invalid: usize,
    pub skipped_expired: usize,
    /// Memories given a vector: the ones restored, plus any the store
    /// already held without one.
    pub embedded: usize,
    /// Memories that needed a vector but had no text to embed.
    pub not_embedded: usize,
    /// Memories whose backup row would have raised their trust, which a
    /// restore never does (#39): the store's trust was kept.
    pub trust_kept: usize,
    /// New extracted facts and preferences whose row said `accepted`,
    /// written as `candidate` instead.
    pub trust_capped: usize,
    pub migrations: MigrationReport,
}

/// A backup as it is written: borrowed, in the order the file has always
/// had (`metadata`, `data`, then `feeds` and `audit` when present), so the
/// bytes are what serialising the whole thing as one `Value` gave.
#[derive(Serialize)]
struct BackupOut<'a> {
    metadata: &'a Value,
    data: &'a Map<String, Value>,
    #[serde(skip_serializing_if = "Option::is_none")]
    feeds: Option<&'a Vec<Value>>,
    #[serde(skip_serializing_if = "Option::is_none")]
    audit: Option<&'a Vec<Value>>,
    #[serde(skip_serializing_if = "Option::is_none")]
    daydream: Option<&'a Value>,
}

impl<'a> From<&'a BackupFile> for BackupOut<'a> {
    fn from(backup: &'a BackupFile) -> Self {
        Self {
            metadata: &backup.metadata,
            data: &backup.data,
            feeds: backup.feeds.as_ref(),
            audit: backup.audit.as_ref(),
            daydream: backup.daydream.as_ref(),
        }
    }
}

pub fn read_backup(path: &Path) -> Result<BackupFile> {
    let raw = fs::read_to_string(path).map_err(|source| StoreError::Io {
        path: path.display().to_string(),
        source,
    })?;
    let value: Value = serde_json::from_str(&raw)
        .map_err(|e| StoreError::Backup(format!("{} is not valid JSON: {e}", path.display())))?;
    BackupFile::from_value(value)
}

/// Distinguishes partial files written by this process in the same instant.
static PARTIAL_COUNTER: AtomicU64 = AtomicU64::new(0);

/// Write a backup beside the target and rename it into place.
///
/// A backup is never overwritten: a caller naming an existing file gets
/// [`StoreError::Backup`], so a repeated name (or a request that guesses
/// one) cannot replace the copy already on disk. The partial file has a
/// unique name and is created exclusively, so two writers never share one.
pub fn write_backup(path: &Path, backup: &BackupFile) -> Result<()> {
    let body = BackupOut::from(backup);
    let io = |source| StoreError::Io {
        path: path.display().to_string(),
        source,
    };
    let exists = || StoreError::Backup(format!("{} already exists", path.display()));
    if path.exists() {
        return Err(exists());
    }
    if let Some(parent) = path.parent().filter(|p| !p.as_os_str().is_empty()) {
        fs::create_dir_all(parent).map_err(io)?;
    }
    let partial = path.with_extension(format!(
        "json.{}.{}.partial",
        std::process::id(),
        PARTIAL_COUNTER.fetch_add(1, Ordering::Relaxed)
    ));
    let written = OpenOptions::new()
        .write(true)
        .create_new(true)
        .open(&partial)
        .and_then(|file| {
            // Written as it is serialised: building the whole JSON first
            // copied the store's every memory twice over in memory.
            let mut out = std::io::BufWriter::new(file);
            serde_json::to_writer_pretty(&mut out, &body).map_err(std::io::Error::other)?;
            out.flush()?;
            out.into_inner().map_err(|e| e.into_error())?.sync_all()
        });
    if let Err(source) = written {
        let _ = fs::remove_file(&partial);
        return Err(io(source));
    }
    // Re-checked just before the rename; the window between this check and
    // the rename is the only one left, and it is the file system's.
    if path.exists() {
        let _ = fs::remove_file(&partial);
        return Err(exists());
    }
    if let Err(source) = fs::rename(&partial, path) {
        let _ = fs::remove_file(&partial);
        return Err(io(source));
    }
    Ok(())
}

impl BackupFile {
    pub fn from_value(value: Value) -> Result<Self> {
        let Value::Object(mut top) = value else {
            return Err(StoreError::Backup("a backup is a JSON object".into()));
        };
        let Some(Value::Object(data)) = top.remove("data") else {
            return Err(StoreError::Backup("the backup has no `data` object".into()));
        };
        let feeds = match top.remove("feeds") {
            None | Some(Value::Null) => None,
            Some(Value::Array(feeds)) => Some(feeds),
            Some(_) => {
                return Err(StoreError::Backup(
                    "the backup's `feeds` is not a list".into(),
                ));
            }
        };
        let audit = match top.remove("audit") {
            None | Some(Value::Null) => None,
            Some(Value::Array(rows)) => Some(rows),
            Some(_) => {
                return Err(StoreError::Backup(
                    "the backup's `audit` is not a list".into(),
                ));
            }
        };
        let daydream = match top.remove("daydream") {
            None | Some(Value::Null) => None,
            Some(section @ Value::Object(_)) => Some(section),
            Some(_) => {
                return Err(StoreError::Backup(
                    "the backup's `daydream` is not an object".into(),
                ));
            }
        };
        Ok(Self {
            metadata: top.remove("metadata").unwrap_or(Value::Null),
            data,
            feeds,
            audit,
            daydream,
        })
    }
}

/// Whether a restore moving a memory from `now` to `offered` would raise
/// what OmniMem believes of it: to `accepted` from anything else, or out of
/// `rejected` at all. Those are a person's calls, never a file's.
fn raises_trust(now: &str, offered: &str) -> bool {
    now != offered && (offered == "accepted" || now == "rejected")
}

/// A backup value as a stored string. 6.x only ever wrote strings; anything
/// else is kept as its JSON text rather than dropped.
fn as_field(value: &Value) -> Option<String> {
    match value {
        Value::Null => None,
        Value::String(s) => Some(s.clone()),
        other => Some(other.to_string()),
    }
}

impl Store {
    /// Import a backup. `embedder` re-embeds the restored memories; without
    /// one they are stored but not searchable until embedded. `progress` is
    /// called with (embedded so far, to embed).
    pub fn restore_backup(
        &self,
        backup: &BackupFile,
        embedder: Option<&dyn TextEmbedder>,
        progress: &mut dyn FnMut(usize, usize),
    ) -> Result<ImportReport> {
        if let Some(e) = embedder
            && e.dimension() != self.dimension()
        {
            return Err(StoreError::DimensionMismatch {
                expected: self.dimension(),
                got: e.dimension(),
            });
        }
        let mut report = ImportReport::default();
        let mut restored = Vec::new();
        let _restoring = crate::audit::op(crate::Op::new("restore"));
        {
            let mut conn = self.conn();
            let tx = conn.transaction()?;
            let mut audit = self.recorder();
            for (key, value) in &backup.data {
                if validate_key(key).is_err() {
                    warn!(key = %key.chars().take(50).collect::<String>(), "skipping an invalid key");
                    report.skipped_invalid += 1;
                    continue;
                }
                let Value::Object(object) = value else {
                    report.skipped_invalid += 1;
                    continue;
                };

                if object.get("_type").and_then(Value::as_str) == Some("set") {
                    if key.starts_with("mem:") {
                        report.skipped_invalid += 1;
                        continue;
                    }
                    let members: Vec<String> = object
                        .get("members")
                        .and_then(Value::as_array)
                        .map(|a| a.iter().filter_map(as_field).collect())
                        .unwrap_or_default();
                    if !members.is_empty() {
                        // Topics the store didn't suppress, for telepathy.
                        let fresh: Vec<String> = if key == crate::audit::SUPPRESSED_TOPICS {
                            let current = crate::kv::set_members_of(&tx, key).unwrap_or_default();
                            let mut fresh: Vec<String> = members
                                .iter()
                                .filter(|m| !current.contains(m))
                                .cloned()
                                .collect();
                            fresh.sort();
                            fresh.dedup();
                            fresh
                        } else {
                            Vec::new()
                        };
                        // A key already holding a hash is left alone, as the
                        // hash path leaves a set alone: one odd record must
                        // not abort the whole restore.
                        match set_union(&tx, key, &members) {
                            Ok(_) => {
                                report.sets += 1;
                                audit.sync_topics(&tx, key, &fresh, &[])?;
                            }
                            Err(StoreError::WrongType { .. }) => report.skipped_invalid += 1,
                            Err(e) => return Err(e),
                        }
                    }
                    continue;
                }

                let fields: Fields = object
                    .iter()
                    .filter(|(name, _)| name.as_str() != "vector")
                    .filter_map(|(name, v)| as_field(v).map(|s| (name.clone(), s)))
                    .collect();
                if fields.is_empty() {
                    continue;
                }

                let mut expires_at = None;
                if let Some(stamp) = key.strip_prefix("log:recall:") {
                    // "NaN" or "inf" parse as f64 but make no instant: the
                    // expiry arithmetic below would keep such a log for ever.
                    let at = match fields.get("timestamp").map(|t| t.parse::<f64>()) {
                        Some(Ok(at)) if at.is_finite() => Some(at),
                        Some(Ok(_)) => {
                            report.skipped_invalid += 1;
                            continue;
                        }
                        _ => stamp.parse::<f64>().ok().filter(|at| at.is_finite()),
                    };
                    if let Some(at) = at {
                        if at + RECALL_LOG_TTL <= now() {
                            report.skipped_expired += 1;
                            continue;
                        }
                        expires_at = Some(at + RECALL_LOG_TTL);
                    }
                }

                // Where telepathy has got to belongs to the machine that
                // wrote it, never to one a backup is restored onto.
                if key.starts_with(TELEPATHY_KV_PREFIX) {
                    continue;
                }
                if key.starts_with("mem:") {
                    // A non-finite `updated_at` compares as newer than
                    // anything (NaN fails every `>=`), so it is refused
                    // rather than allowed to win every merge.
                    let incoming = match fields.get("updated_at").map(|v| v.parse::<f64>()) {
                        Some(Ok(at)) if at.is_finite() => at,
                        Some(Ok(_)) => {
                            report.skipped_invalid += 1;
                            continue;
                        }
                        _ => 0.0,
                    };
                    // Read once: the same record decides whether the backup
                    // is newer and is what the merge builds on.
                    let existing = load_fields(&tx, key)?;
                    let stored = existing.as_ref().and_then(|f| {
                        f.get("updated_at")
                            .and_then(|v| v.parse::<f64>().ok())
                            .filter(|at| at.is_finite())
                    });
                    if stored.is_some_and(|stored| stored >= incoming) {
                        report.skipped_older += 1;
                        continue;
                    }
                    // #39: a restore may lower trust but never raise it, so a
                    // file in the backups folder can't confirm a fact.
                    let mut fields = fields;
                    match &existing {
                        Some(current) => {
                            let mut merged = current.clone();
                            merged.extend(fields.clone());
                            let (now, offered) = (trust_of(current), trust_of(&merged));
                            if raises_trust(now, offered) {
                                // The old trust may have been implicit in
                                // enriched_from, which this merge can change.
                                fields.insert("trust".to_owned(), now.to_owned());
                                for name in ["trust_prior", "retired_at"] {
                                    fields.insert(
                                        name.to_owned(),
                                        current.get(name).cloned().unwrap_or_default(),
                                    );
                                }
                                audit.trust_refused(&tx, key, now, offered)?;
                                report.trust_kept += 1;
                            }
                        }
                        None => {
                            if fields.get("enriched_from").is_some_and(|f| !f.is_empty())
                                && trust_of(&fields) == "accepted"
                            {
                                fields.insert("trust".to_owned(), "candidate".to_owned());
                                report.trust_capped += 1;
                            }
                        }
                    }
                    merge_audited_into(
                        &tx,
                        &mut audit,
                        key,
                        memory_namespace(key)?,
                        existing,
                        &fields,
                        &self.origin_id,
                    )?;
                    restored.push(key.clone());
                    report.memories += 1;
                } else {
                    match hash_merge_expiring(&tx, key, &fields, expires_at) {
                        Ok(()) => report.other_records += 1,
                        Err(StoreError::WrongType { .. }) => report.skipped_invalid += 1,
                        Err(e) => return Err(e),
                    }
                }
            }
            audit.finish(&tx)?;
            tx.commit()?;
        }

        report.migrations = self.run_migrations()?;
        if let Some(embedder) = embedder {
            // The rows are committed before embedding starts, so a run that
            // fails part way leaves memories without vectors, and a re-run
            // would skip them as "not newer". Embedding everything that
            // lacks a vector, not only what this run wrote, makes a re-run
            // (or a later import after `--no-embed`) repair them.
            let to_embed: Vec<String> = restored
                .into_iter()
                .chain(self.memories_without_vectors()?)
                .collect::<BTreeSet<_>>()
                .into_iter()
                .collect();
            let (given_vectors, without_text) =
                self.embed_memories(&to_embed, embedder, progress)?;
            report.embedded = given_vectors;
            report.not_embedded = without_text;
        }
        info!(?report, "backup imported");
        Ok(report)
    }

    /// Embed memories' text (a memory's `content`, a skill's discovery text)
    /// and store the vectors. Returns (embedded, had no text).
    pub fn embed_memories(
        &self,
        keys: &[String],
        embedder: &dyn TextEmbedder,
        progress: &mut dyn FnMut(usize, usize),
    ) -> Result<(usize, usize)> {
        // Only what is embedded, not every field of every restored row; the
        // batches below are unchanged, so the vectors are too.
        let rows = self.get_fields_multi(keys, &["content", "name", "description", "domain"])?;
        let mut work: Vec<(String, String)> = Vec::new();
        let mut no_text = 0;
        for (key, row) in keys.iter().zip(rows) {
            let text = row
                .map(|f| {
                    if key.starts_with("mem:skill:") {
                        match f.get("name").filter(|n| !n.is_empty()) {
                            Some(name) => discovery_text(
                                name,
                                f.get("description").map_or("", String::as_str),
                                f.get("domain").map_or("", String::as_str),
                            ),
                            None => String::new(),
                        }
                    } else {
                        f.get("content").cloned().unwrap_or_default()
                    }
                })
                .unwrap_or_default();
            if text.is_empty() {
                no_text += 1;
            } else {
                work.push((key.clone(), text));
            }
        }

        let total = work.len();
        let mut done = 0;
        for batch in work.chunks(EMBED_BATCH) {
            let texts: Vec<&str> = batch.iter().map(|(_, t)| t.as_str()).collect();
            let vectors = embedder
                .embed_texts(&texts)
                .map_err(|e| StoreError::Embedding(e.to_string()))?;
            if vectors.len() != batch.len() {
                return Err(StoreError::Embedding(format!(
                    "asked for {} vectors, got {}",
                    batch.len(),
                    vectors.len()
                )));
            }
            if let Some(bad) = vectors.iter().find(|v| v.len() != self.dimension()) {
                return Err(StoreError::DimensionMismatch {
                    expected: self.dimension(),
                    got: bad.len(),
                });
            }
            {
                let mut conn = self.conn();
                let tx =
                    conn.transaction_with_behavior(rusqlite::TransactionBehavior::Immediate)?;
                let previous = crate::store::vector_generation(&tx)?;
                let mut namespaces = Vec::with_capacity(batch.len());
                for ((key, _), vector) in batch.iter().zip(&vectors) {
                    namespaces.push(memory_namespace(key)?);
                    write_vector(&tx, key, vector)?;
                }
                self.commit_vectors(tx, previous, |index| {
                    for (((key, _), vector), ns) in batch.iter().zip(&vectors).zip(namespaces) {
                        index.insert(ns, key, vector);
                    }
                })?;
            }
            done += batch.len();
            progress(done, total);
        }
        Ok((done, no_text))
    }

    /// Everything a 6.x `dump_to_file` exported: memories, and the live
    /// hashes and sets under `topics:`, `log:recall:` and `meta:`. Strings
    /// (sessions, caches) are left out, as they were. Vectors never travel.
    pub fn dump(&self) -> Result<BackupFile> {
        let mut data = Map::new();
        let mut counts: BTreeMap<&str, usize> = NAMESPACE_COUNTS.iter().map(|n| (*n, 0)).collect();
        let conn = self.conn();

        let mut stmt = conn.prepare("SELECT key, namespace, fields FROM memories ORDER BY key")?;
        let mut rows = stmt.query([])?;
        while let Some(row) = rows.next()? {
            let key: String = row.get(0)?;
            let namespace: String = row.get(1)?;
            let raw: String = row.get(2)?;
            let fields: Value =
                serde_json::from_str(&raw).map_err(|source| StoreError::CorruptRecord {
                    key: key.clone(),
                    source,
                })?;
            if let Some(n) = counts.get_mut(namespace.as_str()) {
                *n += 1;
            }
            data.insert(key, fields);
        }
        drop(rows);
        drop(stmt);

        let mut stmt = conn.prepare(
            "SELECT key, kind, value FROM kv WHERE expires_at IS NULL OR expires_at > ?1 ORDER BY key",
        )?;
        let mut rows = stmt.query([now()])?;
        while let Some(row) = rows.next()? {
            let key: String = row.get(0)?;
            if key.starts_with("mem:")
                || key.starts_with(TELEPATHY_KV_PREFIX)
                || !BACKUP_KEY_PREFIXES.iter().any(|p| key.starts_with(p))
            {
                continue;
            }
            let kind: String = row.get(1)?;
            let raw: String = row.get(2)?;
            let value: Value =
                serde_json::from_str(&raw).map_err(|source| StoreError::CorruptRecord {
                    key: key.clone(),
                    source,
                })?;
            match kind.as_str() {
                "hash" => {
                    data.insert(key, value);
                }
                "set" => {
                    data.insert(key, json!({"_type": "set", "members": value}));
                }
                _ => {}
            }
        }

        let metadata = json!({
            "exported_at": iso8601_utc(now()),
            "total_keys": data.len(),
            "namespaces": counts,
            "version": env!("CARGO_PKG_VERSION"),
        });
        drop(rows);
        drop(stmt);
        drop(conn);
        Ok(BackupFile {
            metadata,
            data,
            feeds: None,
            audit: None,
            daydream: self.dump_daydream()?,
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use omnimem_core::{EmbeddingError, Namespace};

    /// One fixed unit vector per text, enough to see that a memory got one.
    struct Unit;

    impl TextEmbedder for Unit {
        fn dimension(&self) -> usize {
            2
        }
        fn embed_texts(&self, texts: &[&str]) -> Result<Vec<Vec<f32>>, EmbeddingError> {
            Ok(texts.iter().map(|_| vec![1.0, 0.0]).collect())
        }
    }

    fn backup(data: &Value) -> BackupFile {
        BackupFile::from_value(json!({"metadata": {}, "data": data})).unwrap()
    }

    /// The file a backup writes is byte for byte what serialising it as
    /// one `Value` gave, before it was written from a borrowed view.
    #[test]
    fn a_written_backup_is_the_bytes_it_always_was() {
        let dir = std::env::temp_dir().join(format!("omnimem-backup-bytes-{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        for (feeds, audit) in [
            (None, None),
            (
                Some(vec![json!({"url": "u"})]),
                Some(vec![json!({"id": 1})]),
            ),
        ] {
            let mut file = BackupFile::from_value(json!({
                "metadata": {"exported_at": "x", "namespaces": {"episodic": 1}},
                "data": {"mem:episodic:1": {"content": "é \"quoted\"", "tags": "[\"a\"]"}, "meta:x": {"n": "1"}},
            }))
            .unwrap();
            file.feeds = feeds.clone();
            file.audit = audit.clone();
            let mut whole = json!({"metadata": file.metadata, "data": file.data});
            if let Some(feeds) = &feeds {
                whole["feeds"] = Value::Array(feeds.clone());
            }
            if let Some(audit) = &audit {
                whole["audit"] = Value::Array(audit.clone());
            }
            let path = dir.join(format!("b-{}.json", feeds.is_some()));
            write_backup(&path, &file).unwrap();
            assert_eq!(
                fs::read_to_string(&path).unwrap(),
                serde_json::to_string_pretty(&whole).unwrap()
            );
        }
        let _ = fs::remove_dir_all(&dir);
    }

    fn scratch(name: &str) -> std::path::PathBuf {
        let dir = std::env::temp_dir().join(format!(
            "omnimem-store-backup-{}-{name}",
            std::process::id()
        ));
        let _ = fs::remove_dir_all(&dir);
        dir
    }

    #[test]
    fn a_backup_is_never_overwritten() {
        let dir = scratch("overwrite");
        let path = dir.join("memory_backup.json");
        let first = backup(&json!({"meta:a": {"n": "1"}}));
        write_backup(&path, &first).unwrap();
        let second = backup(&json!({"meta:a": {"n": "2"}}));
        let refused = write_backup(&path, &second).unwrap_err();
        assert!(
            matches!(&refused, StoreError::Backup(m) if m.ends_with("already exists")),
            "{refused}"
        );
        assert_eq!(read_backup(&path).unwrap().data, first.data);
        let leftovers: Vec<_> = fs::read_dir(&dir)
            .unwrap()
            .map(|e| e.unwrap().file_name().to_string_lossy().into_owned())
            .filter(|n| n != "memory_backup.json")
            .collect();
        assert!(leftovers.is_empty(), "partial files left: {leftovers:?}");
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn a_set_over_a_hash_is_skipped_not_fatal() {
        let store = Store::open_in_memory_with_dim(2).unwrap();
        store
            .hash_set(
                "topics:suppressed",
                &Fields::from([("x".to_owned(), "1".to_owned())]),
            )
            .unwrap();
        let report = store
            .restore_backup(
                &backup(&json!({
                    "topics:suppressed": {"_type": "set", "members": ["alpine"]},
                    "topics:other": {"_type": "set", "members": ["b"]},
                })),
                None,
                &mut |_, _| {},
            )
            .unwrap();
        assert_eq!(report.skipped_invalid, 1);
        assert_eq!(report.sets, 1);
        assert_eq!(store.set_members("topics:other").unwrap(), ["b"]);
    }

    #[test]
    fn non_finite_timestamps_are_invalid() {
        let store = Store::open_in_memory_with_dim(2).unwrap();
        store
            .set_fields(
                "mem:episodic:a",
                &Fields::from([
                    ("content".to_owned(), "old".to_owned()),
                    ("updated_at".to_owned(), "100".to_owned()),
                ]),
            )
            .unwrap();
        let report = store
            .restore_backup(
                &backup(&json!({
                    "mem:episodic:a": {"content": "new", "updated_at": "NaN"},
                    "mem:episodic:b": {"content": "b", "updated_at": "inf"},
                    "log:recall:1": {"query": "q", "timestamp": "NaN"},
                    "log:recall:2": {"query": "q", "timestamp": "-inf"},
                })),
                None,
                &mut |_, _| {},
            )
            .unwrap();
        assert_eq!(report.skipped_invalid, 4);
        assert_eq!(report.memories, 0);
        assert_eq!(report.other_records, 0);
        assert_eq!(
            store.get("mem:episodic:a").unwrap().unwrap()["content"],
            "old"
        );
        assert!(store.get("mem:episodic:b").unwrap().is_none());

        // A poisoned record already in the store does not block a real one.
        store
            .set_field("mem:episodic:a", "updated_at", "NaN")
            .unwrap();
        let report = store
            .restore_backup(
                &backup(&json!({"mem:episodic:a": {"content": "real", "updated_at": "5"}})),
                None,
                &mut |_, _| {},
            )
            .unwrap();
        assert_eq!(report.memories, 1);
        assert_eq!(
            store.get("mem:episodic:a").unwrap().unwrap()["content"],
            "real"
        );
    }

    #[test]
    fn a_re_run_embeds_what_the_first_run_left_without_vectors() {
        let store = Store::open_in_memory_with_dim(2).unwrap();
        let data = json!({
            "mem:episodic:a": {"content": "alpha", "updated_at": "10"},
            "mem:knowledge:b": {"content": "beta", "updated_at": "10"},
        });
        // As `import --no-embed`, or a run that died before embedding.
        let first = store
            .restore_backup(&backup(&data), None, &mut |_, _| {})
            .unwrap();
        assert_eq!(first.memories, 2);
        assert_eq!(first.embedded, 0);
        assert_eq!(store.vector_count(Namespace::Episodic), 0);
        assert_eq!(
            store.memories_without_vectors().unwrap(),
            ["mem:episodic:a", "mem:knowledge:b"]
        );

        let second = store
            .restore_backup(&backup(&data), Some(&Unit), &mut |_, _| {})
            .unwrap();
        assert_eq!(second.skipped_older, 2, "nothing newer to write");
        assert_eq!(
            second.embedded, 2,
            "but the vectorless memories are repaired"
        );
        assert_eq!(store.vector_count(Namespace::Episodic), 1);
        assert_eq!(store.vector_count(Namespace::Knowledge), 1);
        assert!(store.memories_without_vectors().unwrap().is_empty());
    }
}
