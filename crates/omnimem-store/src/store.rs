//! Memory records: the operations the 6.x `ValkeyStore` offered, over SQLite.

use std::collections::{BTreeMap, BTreeSet, HashMap, HashSet};
use std::fmt::Write as _;
use std::path::Path;
use std::sync::atomic::{AtomicI64, AtomicU8, Ordering};
use std::sync::{Mutex, MutexGuard, RwLock, RwLockReadGuard, RwLockWriteGuard};

use omnimem_core::classification::DEFAULT_CLASSIFICATION;
use omnimem_core::{Namespace, VECTOR_DIM, content_hash};
use rusqlite::types::Value as SqlValue;
use rusqlite::{
    Connection, OptionalExtension, Transaction, TransactionBehavior, params, params_from_iter,
};

use crate::audit::Recorder;
use crate::vectors::{VectorIndex, to_bytes};
use crate::{Result, StoreError, schema};

/// A record's fields: what a Valkey hash held. Ordered, so a record always
/// serialises the same way.
pub type Fields = BTreeMap<String, String>;

/// Every key the store accepts, as the 6.x store's `_VALID_KEY_PREFIXES`.
pub const VALID_KEY_PREFIXES: [&str; 10] = [
    "mem:episodic:",
    "mem:project:",
    "mem:knowledge:",
    "mem:preference:",
    "mem:skill:",
    "topics:",
    "log:recall:",
    "meta:",
    "qexp:",
    "queue:",
];

/// SQLite caps bound parameters; stay well under it per statement.
pub(crate) const IN_CHUNK: usize = 500;

/// Which memories a search may return. Empty lists mean "no restriction".
#[derive(Debug, Clone, Default, PartialEq)]
pub struct SearchFilter {
    /// Allowed `state` values. A record with no state counts as `active`.
    pub states: Vec<String>,
    /// Allowed projects, matched against `project` or `project_name`.
    pub projects: Vec<String>,
    /// Allowed `trust` values; a record with none has the one
    /// [`trust_of`] gives it.
    pub trusts: Vec<String>,
    /// Only memories true at this instant, as [`valid_at`] reads them.
    /// With `known_at` as well, the end of validity is left to the caller
    /// to check with [`valid_at_as_known`], so the rows are a superset.
    pub valid_at: Option<f64>,
    /// Only memories OmniMem believed at this instant, as [`known_at`]
    /// reads them.
    pub known_at: Option<f64>,
}

impl SearchFilter {
    fn is_empty(&self) -> bool {
        self.states.is_empty()
            && self.projects.is_empty()
            && self.trusts.is_empty()
            && self.valid_at.is_none()
            && self.known_at.is_none()
    }
}

/// A memory's trust (#23): its `trust` field, or for a record with none,
/// `candidate` when it was extracted by the enrichment worker (it carries
/// `enriched_from`) and `accepted` otherwise. The generated column in
/// `schema.rs` spells the same rule for SQL.
pub fn trust_of(fields: &Fields) -> &str {
    match fields.get("trust").map(String::as_str) {
        Some(trust) if !trust.is_empty() => trust,
        _ if fields.get("enriched_from").is_some_and(|f| !f.is_empty()) => "candidate",
        _ => "accepted",
    }
}

/// A field read as a time in seconds: empty, missing or unparseable is
/// `None`, as the generated columns in `schema.rs` read it.
pub fn time_of(fields: &Fields, name: &str) -> Option<f64> {
    fields
        .get(name)
        .map(|v| v.trim())
        .filter(|v| !v.is_empty())
        .and_then(|v| v.parse::<f64>().ok())
        .filter(|v| v.is_finite())
}

/// When a memory became true (#26): `valid_from`, or for none, when it was
/// recorded. `None` only for a record with neither, which reads as always.
pub fn valid_from_of(fields: &Fields) -> Option<f64> {
    time_of(fields, "valid_from").or_else(|| time_of(fields, "created_at"))
}

/// When a memory stopped being true: `valid_to`, or for a superseded record
/// with none, its `updated_at`. `None` is still true. The `valid_to` column
/// in `schema.rs` spells the same rule.
pub fn valid_to_of(fields: &Fields) -> Option<f64> {
    time_of(fields, "valid_to").or_else(|| {
        (trust_of(fields) == "superseded")
            .then(|| time_of(fields, "updated_at"))
            .flatten()
    })
}

/// When OmniMem stopped believing a memory: `retired_at`, or for a
/// superseded or rejected record with none, its `updated_at`. `None` is
/// still believed. The `retired_at` column spells the same rule.
pub fn retired_at_of(fields: &Fields) -> Option<f64> {
    time_of(fields, "retired_at").or_else(|| {
        matches!(trust_of(fields), "superseded" | "rejected")
            .then(|| time_of(fields, "updated_at"))
            .flatten()
    })
}

/// When OmniMem learnt a memory's `valid_to`: `valid_to_recorded_at`, or
/// for none, when it was retired if it is superseded (the resolution that
/// ended it), else when it was recorded.
pub fn valid_to_recorded_at(fields: &Fields) -> Option<f64> {
    time_of(fields, "valid_to_recorded_at").or_else(|| {
        if trust_of(fields) == "superseded" {
            retired_at_of(fields)
        } else {
            time_of(fields, "created_at")
        }
    })
}

/// A memory's `valid_to` as OmniMem knew it at `known`: an end recorded
/// later wasn't known yet, so the memory read as still true.
pub fn valid_to_known_at(fields: &Fields, known: f64) -> Option<f64> {
    valid_to_of(fields).filter(|_| valid_to_recorded_at(fields).is_none_or(|at| at <= known))
}

/// The full bi-temporal question: was a memory true at `valid`, as
/// OmniMem believed things at `known`? With `known` absent it is
/// [`valid_at`]; with both, the memory must also have been believed then.
pub fn valid_at_as_known(fields: &Fields, valid: f64, known: Option<f64>) -> bool {
    let Some(known) = known else {
        return valid_at(fields, valid);
    };
    known_at(fields, known)
        && valid_from_of(fields).is_none_or(|from| from <= valid)
        && valid_to_known_at(fields, known).is_none_or(|to| valid < to)
}

/// A memory's trust as it stood at `known`: one superseded or rejected
/// after then was still believed, so it reads as what it went back from
/// (`trust_prior`, or its default). Trust is otherwise taken as it is now:
/// when a dispute began isn't recorded.
pub fn trust_at(fields: &Fields, known: f64) -> String {
    let now = trust_of(fields);
    if matches!(now, "superseded" | "rejected")
        && retired_at_of(fields).is_some_and(|at| at > known)
    {
        let mut before = fields.clone();
        let prior = fields.get("trust_prior").cloned().unwrap_or_default();
        let prior = if prior == "disputed" {
            String::new()
        } else {
            prior
        };
        before.insert("trust".to_owned(), prior);
        return trust_of(&before).to_owned();
    }
    now.to_owned()
}

/// Whether a memory was true at `t`: `[valid_from, valid_to)`.
pub fn valid_at(fields: &Fields, t: f64) -> bool {
    valid_from_of(fields).is_none_or(|from| from <= t)
        && valid_to_of(fields).is_none_or(|to| t < to)
}

/// Whether OmniMem believed a memory at `t`: `[created_at, retired_at)`.
pub fn known_at(fields: &Fields, t: f64) -> bool {
    time_of(fields, "created_at").is_none_or(|at| at <= t)
        && retired_at_of(fields).is_none_or(|end| t < end)
}

/// Which memories a listing returns. Every condition is evaluated by
/// SQLite over the generated columns (see `schema.rs`), so a filtered
/// listing reads only the rows that match instead of every record in the
/// namespace. Empty lists and `None` mean "no restriction".
#[derive(Debug, Clone, Default, PartialEq)]
pub struct MemoryFilter {
    /// Only keys starting with this prefix (which must lie inside the
    /// namespace, such as `mem:skill:gen:`).
    pub key_prefix: Option<String>,
    /// Allowed `state` values. A record with no state counts as `active`;
    /// one with an empty state matches nothing, as the engine reads it.
    pub states: Vec<String>,
    /// Allowed `trust` values, read as [`trust_of`] reads them.
    pub trusts: Vec<String>,
    /// Only memories true at this instant, as [`valid_at`] reads them.
    pub valid_at: Option<f64>,
    /// The project a memory belongs to: `project` when set and non-empty,
    /// else `project_name`. An empty name matches nothing.
    pub project: Option<String>,
    /// Only the `project` field, exactly; `project_name` is not consulted.
    pub project_field: Option<String>,
    /// Allowed `feed_name` values. An empty name matches records with no
    /// feed, as the engine's `unwrap_or_default` comparison does.
    pub feed_names: Vec<String>,
    /// Exact extraction source, matched on the sparse lineage index.
    pub enriched_from: Option<String>,
    /// At least one of these fields must be present (any value, even empty).
    pub present_any: Vec<String>,
    /// `created_at` at or after this instant. The check is a superset of the
    /// engine's: a value that is not a plain number (the engine's parser
    /// reads `inf` and `nan` as numbers, SQLite's does not) passes through,
    /// so a caller that must match its own parser re-checks the field.
    pub created_at_min: Option<f64>,
    /// Consider only the first `n` keys of the namespace, in key order, as
    /// the capped scans did before filtering. The other conditions then
    /// apply to those keys.
    pub key_cap: Option<usize>,
    /// At most this many rows, in key order, after every other condition.
    pub limit: Option<usize>,
}

#[derive(Debug, Clone, PartialEq)]
pub struct SearchHit {
    pub key: String,
    /// Cosine distance, `1 - cosine`: what valkey-search returned as
    /// `similarity_score`.
    pub distance: f32,
    pub fields: Fields,
}

impl SearchHit {
    pub fn similarity(&self) -> f32 {
        1.0 - self.distance
    }
}

/// A skill's vector embeds its discovery metadata, not its body.
pub fn discovery_text(name: &str, description: &str, domain: &str) -> String {
    format!("{name}. {description} Domain: {domain}.")
}

/// A lazy store has not read even generation zero yet.
const NOT_LOADED: i64 = i64::MIN;

pub struct Store {
    pub(crate) conn: Mutex<Connection>,
    pub(crate) vectors: RwLock<VectorIndex>,
    pub(crate) origin_id: String,
    dim: usize,
    /// The committed vector generation reflected in the matrix.
    seen_generation: AtomicI64,
    /// `AUDIT_LOG`, as `AuditLevel::to_u8`; see `audit.rs`.
    pub(crate) audit_level: AtomicU8,
}

impl Store {
    /// Open (creating if needed) the database file.
    pub fn open(path: impl AsRef<Path>) -> Result<Self> {
        Self::init(Self::connect(path.as_ref())?, VECTOR_DIM, true)
    }

    /// Open the database file without loading the vector matrix, which is
    /// read in on the first search instead. For short-lived processes that
    /// mostly never search: a Claude Code hook runs once per tool call, and
    /// loading every vector (about 75 MB at 50,000 memories) would be most of
    /// its cost. Writes before that first search only need to update the table.
    pub fn open_lazy(path: impl AsRef<Path>) -> Result<Self> {
        Self::init(Self::connect(path.as_ref())?, VECTOR_DIM, false)
    }

    fn connect(path: &Path) -> Result<Connection> {
        if let Some(parent) = path.parent().filter(|p| !p.as_os_str().is_empty()) {
            std::fs::create_dir_all(parent).map_err(|source| StoreError::Io {
                path: parent.display().to_string(),
                source,
            })?;
        }
        Ok(Connection::open(path)?)
    }

    /// A private in-memory database, for tests.
    pub fn open_in_memory() -> Result<Self> {
        Self::init(Connection::open_in_memory()?, VECTOR_DIM, true)
    }

    /// In-memory with a different vector size, for small hand-written tests.
    pub fn open_in_memory_with_dim(dim: usize) -> Result<Self> {
        Self::init(Connection::open_in_memory()?, dim, true)
    }

    fn init(mut conn: Connection, dim: usize, preload: bool) -> Result<Self> {
        // rusqlite keeps 16 prepared statements by default; the store
        // prepares more than that on its hot paths, so some were being
        // parsed again each time.
        conn.set_prepared_statement_cache_capacity(64);
        conn.query_row("PRAGMA journal_mode = WAL", [], |_| Ok(()))?;
        conn.execute_batch(
            "PRAGMA foreign_keys = ON; PRAGMA synchronous = NORMAL; PRAGMA busy_timeout = 5000;",
        )?;
        schema::migrate(&conn)?;
        let origin_id = schema::origin_id(&conn)?;
        // A lazy store starts with an empty matrix and a version no database
        // reports, so the first `sync_external_writes` loads it.
        let (vectors, generation) = if preload {
            let tx = conn.transaction()?;
            let generation = vector_generation(&tx)?;
            (VectorIndex::load(&tx, dim)?, generation)
        } else {
            (VectorIndex::new(dim), NOT_LOADED)
        };
        Ok(Self {
            conn: Mutex::new(conn),
            vectors: RwLock::new(vectors),
            origin_id,
            dim,
            seen_generation: AtomicI64::new(generation),
            audit_level: AtomicU8::new(0),
        })
    }

    /// Read the generation and its rows in the caller's SQLite snapshot.
    fn sync_external_writes(&self, tx: &Transaction<'_>) -> Result<()> {
        let generation = vector_generation(tx)?;
        if !self.vectors_are_current(generation) {
            let fresh = VectorIndex::load(tx, self.dim)?;
            tracing::debug!(generation, rows = fresh.total(), "reloaded vectors");
            *self.vectors_write() = fresh;
            self.mark_loaded(generation);
        }
        Ok(())
    }

    pub(crate) fn mark_loaded(&self, generation: i64) {
        self.seen_generation.store(generation, Ordering::Release);
    }

    pub(crate) fn vectors_are_current(&self, generation: i64) -> bool {
        self.seen_generation.load(Ordering::Acquire) == generation
    }

    /// Apply a writer's own delta only if the matrix had the complete
    /// preceding generation. Otherwise the next reader loads the whole
    /// committed snapshot, including changes made by the other writer.
    pub(crate) fn commit_vectors(
        &self,
        tx: Transaction<'_>,
        previous: i64,
        apply: impl FnOnce(&mut VectorIndex),
    ) -> Result<()> {
        if !self.vectors_are_current(previous) {
            tx.commit()?;
            return Ok(());
        }
        let generation = vector_generation(&tx)?;
        let mut index = self.vectors_write();
        tx.commit()?;
        apply(&mut index);
        self.mark_loaded(generation);
        Ok(())
    }

    pub fn dimension(&self) -> usize {
        self.dim
    }

    /// The v7 `origin_id` this store stamps on memories created here.
    pub fn origin_id(&self) -> &str {
        &self.origin_id
    }

    // Lock order: the connection first, then the vector matrix, never the
    // other way round. A writer takes the matrix lock before committing and
    // keeps it until the matrix matches the rows, so a delete can't land
    // between a row's commit and its vector's insertion and leave a phantom.
    pub(crate) fn conn(&self) -> MutexGuard<'_, Connection> {
        self.conn
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
    }

    fn vectors_read(&self) -> RwLockReadGuard<'_, VectorIndex> {
        self.vectors
            .read()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
    }

    pub(crate) fn vectors_write(&self) -> RwLockWriteGuard<'_, VectorIndex> {
        self.vectors
            .write()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
    }

    pub(crate) fn check_dim(&self, vector: &[f32]) -> Result<()> {
        if vector.len() == self.dim {
            Ok(())
        } else {
            Err(StoreError::DimensionMismatch {
                expected: self.dim,
                got: vector.len(),
            })
        }
    }

    // -- memories ---------------------------------------------------------

    /// Merge fields into a memory (creating it) and, when given, set its
    /// vector. Fields not mentioned are kept, as HSET did.
    pub fn upsert(&self, key: &str, fields: &Fields, vector: Option<&[f32]>) -> Result<()> {
        self.upsert_if_sources_match(key, fields, vector, &[], &[])
            .map(|_| ())
    }

    /// As `upsert`, but only while every source still exists with the same
    /// projected fields the caller read. A mismatch writes neither the
    /// memory, its audit entry nor its vector.
    pub fn upsert_if_sources_match(
        &self,
        key: &str,
        fields: &Fields,
        vector: Option<&[f32]>,
        sources: &[(String, Fields)],
        projection: &[&str],
    ) -> Result<bool> {
        let namespace = memory_namespace(key)?;
        if let Some(v) = vector {
            self.check_dim(v)?;
        }
        let mut conn = self.conn();
        let tx = conn.transaction_with_behavior(TransactionBehavior::Immediate)?;
        for (source_key, snapshot) in sources {
            let Some(live) = load_fields(&tx, source_key)? else {
                return Ok(false);
            };
            if projection.iter().any(|&f| live.get(f) != snapshot.get(f)) {
                return Ok(false);
            }
        }
        let mut audit = self.recorder();
        merge_audited(&tx, &mut audit, key, namespace, fields, &self.origin_id)?;
        audit.finish(&tx)?;
        if let Some(v) = vector {
            let previous = vector_generation(&tx)?;
            write_vector(&tx, key, v)?;
            self.commit_vectors(tx, previous, |index| index.insert(namespace, key, v))?;
        } else {
            tx.commit()?;
        }
        Ok(true)
    }

    /// Set a memory's vector without touching its fields. The memory must exist.
    pub fn set_vector(&self, key: &str, vector: &[f32]) -> Result<bool> {
        let namespace = memory_namespace(key)?;
        self.check_dim(vector)?;
        let mut conn = self.conn();
        let tx = conn.transaction_with_behavior(TransactionBehavior::Immediate)?;
        if load_fields(&tx, key)?.is_none() {
            return Ok(false);
        }
        let previous = vector_generation(&tx)?;
        write_vector(&tx, key, vector)?;
        self.commit_vectors(tx, previous, |index| index.insert(namespace, key, vector))?;
        Ok(true)
    }

    /// Memories with no stored vector: what a restore that failed part way
    /// through re-embedding, or an import run with embedding off, leaves
    /// unsearchable. Sorted by key.
    pub fn memories_without_vectors(&self) -> Result<Vec<String>> {
        let conn = self.conn();
        let mut stmt = conn.prepare(
            "SELECT m.key FROM memories m LEFT JOIN vectors v ON v.key = m.key
             WHERE v.key IS NULL ORDER BY m.key",
        )?;
        let rows = stmt.query_map([], |r| r.get::<_, String>(0))?;
        rows.collect::<std::result::Result<Vec<_>, _>>()
            .map_err(StoreError::from)
    }

    /// All fields of a memory, or of a non-memory hash.
    pub fn get(&self, key: &str) -> Result<Option<Fields>> {
        if key.starts_with("mem:") {
            return load_fields(&self.conn(), key);
        }
        self.hash_get_all(key)
    }

    /// Every field of many records, aligned with `keys`. Memories and
    /// non-memory hashes are each fetched in one `IN (...)` query per
    /// chunk, under one lock, instead of a round trip per key.
    pub fn get_multi(&self, keys: &[String]) -> Result<Vec<Option<Fields>>> {
        Self::get_multi_on(&self.conn(), keys)
    }

    fn get_multi_on(conn: &Connection, keys: &[String]) -> Result<Vec<Option<Fields>>> {
        let mut found: HashMap<String, Fields> = HashMap::new();
        let (memory_keys, other_keys) = split_keys(keys);
        for chunk in memory_keys.chunks(IN_CHUNK) {
            let sql = format!(
                "SELECT key, fields FROM memories WHERE key IN ({})",
                placeholders(chunk.len())
            );
            let mut stmt = conn.prepare(&sql)?;
            let mut rows = stmt.query(params_from_iter(chunk))?;
            while let Some(row) = rows.next()? {
                let key: String = row.get(0)?;
                let raw: String = row.get(1)?;
                let fields = parse_fields(&key, &raw)?;
                found.insert(key, fields);
            }
        }
        crate::kv::load_hashes(conn, &other_keys, &mut found)?;
        Ok(align(keys, found))
    }

    /// A fixed projection of fields for many keys; `None` where a key has
    /// none of them. The projection runs inside SQLite (`json_extract` on
    /// each requested field), so a record's `content` never crosses into
    /// Rust unless it was asked for: the scans behind the briefing, the
    /// abandoned cache and the skill pools read a few short fields from
    /// thousands of rows.
    pub fn get_fields_multi(
        &self,
        keys: &[String],
        fields: &[&str],
    ) -> Result<Vec<Option<Fields>>> {
        if fields.is_empty() {
            return Ok(vec![None; keys.len()]);
        }
        let Some(paths) = json_paths(fields) else {
            // A name that can't be quoted into a JSON path: read whole
            // records and project them here, as this always did.
            return Ok(self
                .get_multi(keys)?
                .into_iter()
                .map(|row| row.and_then(|all| project(&all, fields)))
                .collect());
        };
        let mut found: HashMap<String, Fields> = HashMap::new();
        {
            let conn = self.conn();
            let (memory_keys, other_keys) = split_keys(keys);
            let columns = ", json_extract(fields, ?)".repeat(fields.len());
            for chunk in memory_keys.chunks(IN_CHUNK) {
                let sql = format!(
                    "SELECT key{columns} FROM memories WHERE key IN ({})",
                    placeholders(chunk.len())
                );
                let mut stmt = conn.prepare(&sql)?;
                let args = paths
                    .iter()
                    .map(String::as_str)
                    .chain(chunk.iter().copied());
                let mut rows = stmt.query(params_from_iter(args))?;
                while let Some(row) = rows.next()? {
                    let key: String = row.get(0)?;
                    if let Some(projected) = read_projection(row, fields)? {
                        found.insert(key, projected);
                    }
                }
            }
            let mut hashes = HashMap::new();
            crate::kv::load_hashes(&conn, &other_keys, &mut hashes)?;
            for (key, all) in hashes {
                if let Some(projected) = project(&all, fields) {
                    found.insert(key, projected);
                }
            }
        }
        Ok(align(keys, found))
    }

    /// The memories of one namespace that satisfy `filter`, in key order,
    /// each with the projection of `fields` it has. A row that has none of
    /// the requested fields is left out, as [`Store::get_fields_multi`]
    /// reports it as `None`; with `fields` empty every matching key is
    /// listed with no fields.
    ///
    /// This replaces the scan-every-key-then-filter-in-Rust pattern: one
    /// statement, evaluated over the generated columns and their indexes,
    /// returns only the rows a caller would have kept.
    pub fn list_memories(
        &self,
        namespace: Namespace,
        filter: &MemoryFilter,
        fields: &[&str],
    ) -> Result<Vec<(String, Fields)>> {
        let paths = json_paths(fields).ok_or_else(|| {
            StoreError::InvalidField(fields.iter().map(ToString::to_string).collect())
        })?;
        let mut sql = String::from("SELECT key");
        let mut args: Vec<SqlValue> = Vec::new();
        for path in paths {
            sql.push_str(", json_extract(fields, ?)");
            args.push(SqlValue::Text(path));
        }
        sql.push_str(" FROM memories");
        if filter.enriched_from.is_some() {
            sql.push_str(" INDEXED BY memories_enriched_from");
        }
        sql.push_str(" WHERE namespace = ?");
        args.push(SqlValue::Text(namespace.as_str().to_owned()));
        if let Some(source) = &filter.enriched_from {
            sql.push_str(" AND json_extract(fields, '$.enriched_from') = ?");
            args.push(SqlValue::Text(source.clone()));
        }

        if let Some(prefix) = &filter.key_prefix {
            sql.push_str(" AND key >= ? AND key < ?");
            args.push(SqlValue::Text(prefix.clone()));
            args.push(SqlValue::Text(format!("{prefix}\u{10FFFF}")));
        }
        push_state_filter(&mut sql, &mut args, &filter.states);
        push_trust_filter(&mut sql, &mut args, &filter.trusts);
        push_time_filter(&mut sql, &mut args, filter.valid_at, None);
        if let Some(project) = &filter.project {
            if project.is_empty() {
                // Neither field can equal a name the engine reads as "none".
                sql.push_str(" AND 0");
            } else {
                // `project` when set and non-empty, else `project_name`,
                // spelt so each branch can use its own index.
                sql.push_str(
                    " AND (project = ? OR ((project IS NULL OR project = '') AND project_name = ?))",
                );
                args.push(SqlValue::Text(project.clone()));
                args.push(SqlValue::Text(project.clone()));
            }
        }
        if let Some(project) = &filter.project_field {
            sql.push_str(" AND project = ?");
            args.push(SqlValue::Text(project.clone()));
        }
        if !filter.feed_names.is_empty() {
            let _ = write!(
                sql,
                " AND (feed_name IN ({})",
                placeholders(filter.feed_names.len())
            );
            args.extend(filter.feed_names.iter().cloned().map(SqlValue::Text));
            if filter.feed_names.iter().any(String::is_empty) {
                sql.push_str(" OR feed_name IS NULL");
            }
            sql.push(')');
        }
        if !filter.present_any.is_empty() {
            // Written into the SQL rather than bound: SQLite only uses a
            // partial index (`memories_abandoned`) when the query spells its
            // condition, and a bound path can't.
            let conditions: Option<Vec<String>> = filter
                .present_any
                .iter()
                .map(|f| schema::present_condition(f))
                .collect();
            let Some(conditions) = conditions else {
                return Err(StoreError::InvalidField(filter.present_any.join(", ")));
            };
            let _ = write!(sql, " AND ({})", conditions.join(" OR "));
        }
        if let Some(min) = filter.created_at_min {
            // `created_at` is `CAST(... AS REAL)`, which reads `inf`, `nan`
            // and their kin as 0; the engine's parser reads them as numbers.
            // Any value carrying an `i` or `n` passes so the caller's own
            // parse decides, and no plain number does both.
            sql.push_str(
                " AND (created_at >= ? OR lower(json_extract(fields, '$.created_at')) GLOB '*[in]*')",
            );
            args.push(SqlValue::Real(min));
        }
        if let Some(cap) = filter.key_cap {
            sql.push_str(
                " AND key IN (SELECT key FROM memories WHERE namespace = ? ORDER BY key LIMIT ?)",
            );
            args.push(SqlValue::Text(namespace.as_str().to_owned()));
            args.push(SqlValue::Integer(cap as i64));
        }
        sql.push_str(" ORDER BY key");
        if let Some(limit) = filter.limit {
            sql.push_str(" LIMIT ?");
            args.push(SqlValue::Integer(limit as i64));
        }

        let conn = self.conn();
        let mut stmt = conn.prepare(&sql)?;
        let mut rows = stmt.query(params_from_iter(args))?;
        let mut out = Vec::new();
        while let Some(row) = rows.next()? {
            let key: String = row.get(0)?;
            if fields.is_empty() {
                out.push((key, Fields::new()));
            } else if let Some(projected) = read_projection(row, fields)? {
                out.push((key, projected));
            }
        }
        Ok(out)
    }

    pub fn set_field(&self, key: &str, field: &str, value: &str) -> Result<()> {
        self.set_fields(key, &Fields::from([(field.to_owned(), value.to_owned())]))
    }

    /// Merge fields into a record without re-embedding. Like HSET, a memory
    /// that doesn't exist yet is created.
    pub fn set_fields(&self, key: &str, fields: &Fields) -> Result<()> {
        validate_key(key)?;
        if fields.is_empty() {
            return Ok(());
        }
        if key.starts_with("mem:") {
            let namespace = memory_namespace(key)?;
            let mut conn = self.conn();
            let tx = conn.transaction()?;
            let mut audit = self.recorder();
            merge_audited(&tx, &mut audit, key, namespace, fields, &self.origin_id)?;
            audit.finish(&tx)?;
            tx.commit()?;
            return Ok(());
        }
        self.hash_set(key, fields)
    }

    /// The same field updates on many memories, in one transaction.
    pub fn set_fields_multi(&self, keys: &[String], fields: &Fields) -> Result<usize> {
        if keys.is_empty() || fields.is_empty() {
            return Ok(0);
        }
        for key in keys {
            validate_key(key)?;
        }
        let mut conn = self.conn();
        let tx = conn.transaction()?;
        let mut audit = self.recorder();
        for key in keys {
            if key.starts_with("mem:") {
                let namespace = memory_namespace(key)?;
                merge_audited(&tx, &mut audit, key, namespace, fields, &self.origin_id)?;
            } else {
                crate::kv::hash_merge(&tx, key, fields)?;
            }
        }
        audit.finish(&tx)?;
        tx.commit()?;
        Ok(keys.len())
    }

    /// Different field updates on different memories, in one transaction:
    /// what the derived-fact cascade needs, each fact moving by its own
    /// saved values. Every key must be a memory.
    pub fn set_fields_each(&self, updates: &[(String, Fields)]) -> Result<usize> {
        for (key, _) in updates {
            validate_key(key)?;
            memory_namespace(key)?;
        }
        let mut conn = self.conn();
        let tx = conn.transaction()?;
        let mut audit = self.recorder();
        for (key, fields) in updates {
            let namespace = memory_namespace(key)?;
            merge_audited(&tx, &mut audit, key, namespace, fields, &self.origin_id)?;
        }
        audit.finish(&tx)?;
        tx.commit()?;
        Ok(updates.len())
    }

    pub fn delete(&self, key: &str) -> Result<bool> {
        Ok(self.delete_many(&[key.to_owned()])? == 1)
    }

    /// Hard delete; a memory's vector goes with it. Keys are deleted in
    /// `IN (...)` chunks rather than one statement each, and `RETURNING`
    /// names the memories that existed so the matrix can drop them.
    pub fn delete_many(&self, keys: &[String]) -> Result<usize> {
        for key in keys {
            validate_key(key)?;
        }
        let mut conn = self.conn();
        let tx = conn.transaction_with_behavior(TransactionBehavior::Immediate)?;
        let (memory_keys, other_keys) = split_keys(keys);
        let previous = vector_generation(&tx)?;
        let mut removed_memories: Vec<String> = Vec::new();
        let mut audit = self.recorder();
        for chunk in memory_keys.chunks(IN_CHUNK) {
            removed_memories.extend(delete_memories_in(&tx, &mut audit, chunk)?);
        }
        audit.finish(&tx)?;
        let mut deleted = removed_memories.len();
        for chunk in other_keys.chunks(IN_CHUNK) {
            let sql = format!(
                "DELETE FROM kv WHERE key IN ({})",
                placeholders(chunk.len())
            );
            deleted += tx.execute(&sql, params_from_iter(chunk))?;
        }
        self.commit_vectors(tx, previous, |index| {
            for key in &removed_memories {
                if let Ok(ns) = memory_namespace(key) {
                    index.remove(ns, key);
                }
            }
        })?;
        Ok(deleted)
    }

    /// Sibling chunks in a namespace, in key order.
    pub fn document_keys(&self, namespace: &str, doc_ids: &[&str]) -> Result<Vec<String>> {
        self.lineage_keys(&[namespace], &["doc_id"], doc_ids)
    }

    /// Knowledge and preference keys whose source is one of these memory
    /// keys or document ids. A fact matching both fields is returned once.
    pub fn derived_keys(&self, sources: &[&str]) -> Result<Vec<String>> {
        self.lineage_keys(
            &["knowledge", "preference"],
            &["enriched_from", "source_doc_id"],
            sources,
        )
    }

    fn lineage_keys(
        &self,
        namespaces: &[&str],
        fields: &[&str],
        values: &[&str],
    ) -> Result<Vec<String>> {
        let mut found = BTreeSet::new();
        let conn = self.conn();
        // Each arm is an equality lookup in its own sparse expression index;
        // many document ids (e.g. an entire feed) fit in bounded IN queries.
        for chunk in values.chunks(IN_CHUNK) {
            for field in fields {
                let sql = format!(
                    "SELECT key FROM memories INDEXED BY memories_{field}
                     WHERE json_extract(fields, '$.{field}') IN ({}) AND namespace IN ({})",
                    placeholders(chunk.len()),
                    placeholders(namespaces.len())
                );
                let mut stmt = conn.prepare_cached(&sql)?;
                let args = chunk.iter().chain(namespaces);
                let keys = stmt.query_map(params_from_iter(args), |r| r.get::<_, String>(0))?;
                for key in keys {
                    found.insert(key?);
                }
            }
        }
        Ok(found.into_iter().collect())
    }

    /// The memory keys under `prefix` that carry contradiction links, in key
    /// order, from the partial index (`memories_linked`): a store with no
    /// disputes answers at once.
    pub fn keys_with_contradictions(&self, prefix: &str) -> Result<Vec<String>> {
        let upper = format!("{prefix}\u{10FFFF}");
        let conn = self.conn();
        let sql = format!(
            "SELECT key FROM memories WHERE key >= ?1 AND key < ?2 AND {} ORDER BY key",
            crate::schema::LINKED_CONDITION
        );
        let mut stmt = conn.prepare_cached(&sql)?;
        let rows = stmt.query_map(params![prefix, upper], |r| r.get::<_, String>(0))?;
        Ok(rows.collect::<rusqlite::Result<_>>()?)
    }

    /// Every live key starting with `prefix`, memories and others, sorted.
    pub fn scan_prefix(&self, prefix: &str) -> Result<Vec<String>> {
        let upper = format!("{prefix}\u{10FFFF}");
        let conn = self.conn();
        let mut keys = Vec::new();
        let scan_memories = "mem:".starts_with(prefix) || prefix.starts_with("mem:");
        let scan_kv = !prefix.starts_with("mem:");
        if scan_memories {
            let mut stmt = conn.prepare_cached(
                "SELECT key FROM memories WHERE key >= ?1 AND key < ?2 ORDER BY key",
            )?;
            let rows = stmt.query_map(params![prefix, upper], |r| r.get::<_, String>(0))?;
            for key in rows {
                keys.push(key?);
            }
        }
        if scan_kv {
            let memories = keys.len();
            let mut stmt = conn.prepare_cached(
                "SELECT key FROM kv WHERE key >= ?1 AND key < ?2 AND (expires_at IS NULL OR expires_at > ?3) ORDER BY key",
            )?;
            let rows = stmt.query_map(params![prefix, upper, crate::time::now()], |r| {
                r.get::<_, String>(0)
            })?;
            for key in rows {
                keys.push(key?);
            }
            // Each table came back sorted; only a mix of both needs merging.
            if memories > 0 && keys.len() > memories {
                keys.sort();
            }
        }
        Ok(keys)
    }

    pub fn count_records(&self, namespace: Namespace) -> Result<usize> {
        let n: i64 = self.conn().query_row(
            "SELECT COUNT(*) FROM memories WHERE namespace = ?1",
            params![namespace.as_str()],
            |r| r.get(0),
        )?;
        Ok(n as usize)
    }

    /// The total across namespaces, for the desktop status line.
    pub fn total_records(&self) -> Result<usize> {
        let n: i64 = self
            .conn()
            .query_row("SELECT count(*) FROM memories", [], |row| row.get(0))?;
        Ok(n as usize)
    }

    /// Record counts for every namespace, zero where there are none.
    pub fn count_all_records(&self) -> Result<BTreeMap<Namespace, usize>> {
        let mut counts: BTreeMap<Namespace, usize> =
            Namespace::ALL.iter().map(|ns| (*ns, 0)).collect();
        let conn = self.conn();
        let mut stmt =
            conn.prepare("SELECT namespace, COUNT(*) FROM memories GROUP BY namespace")?;
        let rows = stmt.query_map([], |r| Ok((r.get::<_, String>(0)?, r.get::<_, i64>(1)?)))?;
        for row in rows {
            let (namespace, n) = row?;
            if let Ok(ns) = namespace.parse::<Namespace>() {
                counts.insert(ns, n as usize);
            }
        }
        Ok(counts)
    }

    /// How many facts wait for a person: candidate trust, active or
    /// deprioritised, in any namespace but skills (the Unconfirmed page's set).
    pub fn count_unconfirmed(&self) -> Result<usize> {
        let n: i64 = self.conn().query_row(
            // The namespaces are named rather than `!= 'skill'`, which no
            // index can seek on: the count is then a walk of the candidates.
            "SELECT COUNT(*) FROM memories
             WHERE namespace IN ('episodic', 'project', 'knowledge', 'preference')
               AND trust = 'candidate'
               AND COALESCE(NULLIF(state, ''), 'active') IN ('active', 'deprioritised')",
            [],
            |r| r.get(0),
        )?;
        Ok(n as usize)
    }

    /// One project's memories: `(namespace, state, count)` and the keys of
    /// the `limit` most recently updated, leaving out its context entry.
    pub fn project_memories(
        &self,
        project: &str,
        limit: usize,
    ) -> Result<(Vec<StateCount>, Vec<String>)> {
        let conn = self.conn();
        let filter = "(project = ?1 OR project_name = ?1) AND key != 'mem:project:' || ?1";
        let mut counts = Vec::new();
        {
            let mut stmt = conn.prepare(&format!(
                "SELECT namespace, COALESCE(NULLIF(state, ''), 'active'), COUNT(*) FROM memories WHERE {filter} GROUP BY 1, 2"
            ))?;
            let rows = stmt.query_map(params![project], |r| {
                Ok((
                    r.get::<_, String>(0)?,
                    r.get::<_, String>(1)?,
                    r.get::<_, i64>(2)? as u64,
                ))
            })?;
            for row in rows {
                counts.push(row?);
            }
        }
        let mut stmt = conn.prepare(&format!(
            "SELECT key FROM memories WHERE {filter} AND COALESCE(state, '') != 'archived'
             ORDER BY updated_at DESC LIMIT ?2"
        ))?;
        let keys = stmt
            .query_map(params![project, limit as i64], |r| r.get::<_, String>(0))?
            .collect::<rusqlite::Result<Vec<_>>>()?;
        Ok((counts, keys))
    }

    /// How many memories name each project, in any namespace, leaving out a
    /// project's own context entry and articles (which carry their feed's
    /// label as a project).
    pub fn memory_counts_by_project(&self) -> Result<HashMap<String, u64>> {
        let conn = self.conn();
        let mut stmt = conn.prepare(
            "SELECT p, COUNT(*) FROM (
                 SELECT key, COALESCE(NULLIF(project, ''), NULLIF(project_name, '')) AS p
                 FROM memories
                 WHERE namespace != 'skill' AND NOT (namespace = 'knowledge' AND NULLIF(feed_name, '') IS NOT NULL)
             ) WHERE p IS NOT NULL AND key != 'mem:project:' || p GROUP BY p",
        )?;
        let rows = stmt.query_map([], |r| {
            Ok((r.get::<_, String>(0)?, r.get::<_, i64>(1)? as u64))
        })?;
        Ok(rows.collect::<rusqlite::Result<_>>()?)
    }

    /// The aggregates the settings panel's dashboard draws, each one query
    /// over the generated columns, so the whole set costs a few
    /// milliseconds on thousands of memories. `now` is in epoch seconds;
    /// the growth chart counts `weeks` whole weeks back from it, project
    /// activity counts updates in the last `recent_days`, and the article
    /// intake counts the last 30 days.
    pub fn dashboard_counts(
        &self,
        now: f64,
        weeks: i64,
        recent_days: i64,
    ) -> Result<DashboardCounts> {
        const WEEK: f64 = 604_800.0;
        const DAY: f64 = 86_400.0;
        let conn = self.conn();
        let pairs = |sql: &str, args: &[&dyn rusqlite::ToSql]| -> Result<Vec<(String, u64)>> {
            let mut stmt = conn.prepare(sql)?;
            let rows = stmt.query_map(args, |r| {
                Ok((
                    r.get::<_, Option<String>>(0)?.unwrap_or_default(),
                    r.get::<_, i64>(1)? as u64,
                ))
            })?;
            Ok(rows.collect::<rusqlite::Result<_>>()?)
        };
        let buckets = |sql: &str, args: &[&dyn rusqlite::ToSql]| -> Result<Vec<(i64, u64)>> {
            let mut stmt = conn.prepare(sql)?;
            let rows = stmt.query_map(args, |r| {
                Ok((r.get::<_, i64>(0)?, r.get::<_, i64>(1)? as u64))
            })?;
            Ok(rows.collect::<rusqlite::Result<_>>()?)
        };

        let mut by_namespace_state = Vec::new();
        {
            let mut stmt = conn.prepare(
                "SELECT namespace, COALESCE(NULLIF(state, ''), 'active'), COUNT(*)
                 FROM memories GROUP BY 1, 2",
            )?;
            let rows = stmt.query_map([], |r| {
                Ok((
                    r.get::<_, String>(0)?,
                    r.get::<_, String>(1)?,
                    r.get::<_, i64>(2)? as u64,
                ))
            })?;
            for row in rows {
                by_namespace_state.push(row?);
            }
        }

        let start = now - weeks as f64 * WEEK;
        let mut created_weekly = Vec::new();
        {
            let mut stmt = conn.prepare(
                "SELECT namespace, CAST((created_at - ?1) / ?2 AS INTEGER), COUNT(*)
                 FROM memories WHERE created_at >= ?1 AND created_at < ?3 GROUP BY 1, 2",
            )?;
            let rows = stmt.query_map(params![start, WEEK, now], |r| {
                Ok((
                    r.get::<_, String>(0)?,
                    r.get::<_, i64>(1)?,
                    r.get::<_, i64>(2)? as u64,
                ))
            })?;
            for row in rows {
                created_weekly.push(row?);
            }
        }

        let recent = now - recent_days as f64 * DAY;
        let mut projects = Vec::new();
        {
            // Articles carry their feed's label as a project; they aren't one.
            let mut stmt = conn.prepare(
                "SELECT p, COUNT(*), SUM(updated_at >= ?1) FROM (
                     SELECT key, COALESCE(NULLIF(project, ''), NULLIF(project_name, '')) AS p, updated_at
                     FROM memories
                     WHERE namespace != 'skill' AND NOT (namespace = 'knowledge' AND NULLIF(feed_name, '') IS NOT NULL)
                 ) WHERE p IS NOT NULL AND key != 'mem:project:' || p GROUP BY p ORDER BY 3 DESC, 2 DESC, p LIMIT 8",
            )?;
            let rows = stmt.query_map(params![recent], |r| {
                Ok((
                    r.get::<_, String>(0)?,
                    r.get::<_, i64>(1)? as u64,
                    r.get::<_, Option<i64>>(2)?.unwrap_or(0) as u64,
                ))
            })?;
            for row in rows {
                projects.push(row?);
            }
        }

        let outcomes = pairs(
            "SELECT json_extract(fields, '$.outcome'), COUNT(*) FROM memories
             WHERE namespace = 'episodic' AND json_extract(fields, '$.outcome') IS NOT NULL GROUP BY 1",
            &[],
        )?;
        let efforts = buckets(
            "SELECT e, COUNT(*) FROM (
                 SELECT CAST(json_extract(fields, '$.effort_score') AS INTEGER) AS e
                 FROM memories WHERE namespace = 'episodic'
             ) WHERE e BETWEEN 1 AND 5 GROUP BY e",
            &[],
        )?;
        let month = now - 30.0 * DAY;
        let articles_daily = buckets(
            "SELECT CAST((created_at - ?1) / ?2 AS INTEGER), COUNT(*) FROM memories
             WHERE namespace = 'knowledge' AND NULLIF(feed_name, '') IS NOT NULL AND created_at >= ?1 AND created_at < ?3
             GROUP BY 1",
            &[&month, &DAY, &now],
        )?;
        let trust = pairs("SELECT trust, COUNT(*) FROM memories GROUP BY 1", &[])?;
        // A project is a context entry: one with goals or a stack, whatever
        // its key, as the projects page decides.
        let project_contexts = pairs(
            "SELECT COALESCE(NULLIF(state, ''), 'active'), COUNT(*) FROM memories
             WHERE namespace = 'project'
               AND (COALESCE(json_extract(fields, '$.goals'), '') != ''
                    OR COALESCE(json_extract(fields, '$.stack'), '') != '')
             GROUP BY 1",
            &[],
        )?;
        let recent = {
            let mut stmt =
                conn.prepare("SELECT key FROM memories ORDER BY updated_at DESC LIMIT 10")?;
            stmt.query_map([], |r| r.get::<_, String>(0))?
                .collect::<rusqlite::Result<Vec<_>>>()?
        };
        Ok(DashboardCounts {
            by_namespace_state,
            created_weekly,
            projects,
            outcomes,
            efforts,
            articles_daily,
            trust,
            project_contexts,
            recent,
        })
    }

    /// Which of `keys` are stored memories, in chunked `IN` queries: one
    /// round of the connection for a whole feed's entries rather than a full
    /// record read for each.
    pub fn existing_keys(&self, keys: &[String]) -> Result<HashSet<String>> {
        existing_keys(&self.conn(), keys)
    }

    /// Each memory's content length in characters, by key, counted by
    /// SQLite (`length` counts characters, as `chars().count()` does) so no
    /// text is copied out. A memory with no content is absent.
    pub fn content_chars(&self, namespace: Namespace) -> Result<HashMap<String, usize>> {
        let conn = self.conn();
        let mut stmt = conn.prepare_cached(
            "SELECT key, length(json_extract(fields, '$.content')) FROM memories
              WHERE namespace = ?1 AND json_extract(fields, '$.content') IS NOT NULL",
        )?;
        let rows = stmt.query_map(params![namespace.as_str()], |r| {
            Ok((r.get::<_, String>(0)?, r.get::<_, i64>(1)?))
        })?;
        let mut lengths = HashMap::new();
        for row in rows {
            let (key, chars) = row?;
            lengths.insert(key, usize::try_from(chars).unwrap_or(0));
        }
        Ok(lengths)
    }

    /// How many memories in a namespace have a vector.
    pub fn vector_count(&self, namespace: Namespace) -> usize {
        self.refresh_vectors();
        self.vectors_read().len(namespace)
    }

    /// Stored vectors, aligned with `keys`.
    pub fn get_vectors_multi(&self, keys: &[String]) -> Vec<Option<Vec<f32>>> {
        self.refresh_vectors();
        let index = self.vectors_read();
        keys.iter()
            .map(|k| memory_namespace(k).ok().and_then(|ns| index.get(ns, k)))
            .collect()
    }

    /// These infallible, matrix-only reads keep the last good snapshot if
    /// the database cannot be read. Search itself propagates that error.
    fn refresh_vectors(&self) {
        let mut conn = self.conn();
        let result = conn
            .transaction()
            .map_err(StoreError::from)
            .and_then(|tx| self.sync_external_writes(&tx));
        if let Err(e) = result {
            tracing::warn!(error = %e, "could not check the vector generation");
        }
    }

    /// Keys of live (not deleted) memories in `namespaces` whose content
    /// contains `needle`, ignoring ASCII case, oldest first, at most `limit`.
    /// A plain substring scan: the caller checks token boundaries. Used by
    /// the lifecycle tools' query mode to find an exact identifier (an
    /// email, a key) that semantic similarity can't pin down.
    pub fn keys_containing(
        &self,
        namespaces: &[&str],
        needle: &str,
        limit: usize,
    ) -> Result<Vec<String>> {
        if needle.is_empty() || namespaces.is_empty() {
            return Ok(Vec::new());
        }
        let conn = self.conn();
        let sql = format!(
            "SELECT key FROM memories
             WHERE namespace IN ({})
               AND coalesce(state, 'active') != 'deleted'
               AND instr(lower(coalesce(json_extract(fields, '$.content'), '')), lower(?)) > 0
             ORDER BY key LIMIT ?",
            placeholders(namespaces.len())
        );
        let mut stmt = conn.prepare(&sql)?;
        let mut args: Vec<SqlValue> = namespaces
            .iter()
            .map(|n| SqlValue::Text((*n).to_owned()))
            .collect();
        args.push(SqlValue::Text(needle.to_owned()));
        args.push(SqlValue::Integer(i64::try_from(limit).unwrap_or(i64::MAX)));
        let rows = stmt.query_map(params_from_iter(args), |r| r.get::<_, String>(0))?;
        let mut keys = Vec::new();
        for key in rows {
            keys.push(key?);
        }
        Ok(keys)
    }

    /// The nearest memories in a namespace. `top_k` is clamped to 1..=100 as
    /// in 6.x. `return_fields` projects each hit's fields; `None` returns all.
    pub fn search(
        &self,
        namespace: Namespace,
        vector: &[f32],
        top_k: usize,
        filter: &SearchFilter,
        return_fields: Option<&[&str]>,
    ) -> Result<Vec<SearchHit>> {
        self.check_dim(vector)?;
        // Ranking, filter membership and the fields returned must all be
        // from one commit, even if another process is importing meanwhile.
        let mut conn = self.conn();
        let tx = conn.transaction()?;
        self.sync_external_writes(&tx)?;
        let top_k = top_k.clamp(1, 100);
        let allowed = if filter.is_empty() {
            None
        } else {
            Some(Self::filtered_keys(&tx, namespace, filter)?)
        };
        let ranked = self
            .vectors_read()
            .search(namespace, vector, top_k, allowed.as_ref());
        let keys: Vec<String> = ranked.iter().map(|(k, _)| k.clone()).collect();
        let rows = Self::get_multi_on(&tx, &keys)?;
        Ok(ranked
            .into_iter()
            .zip(rows)
            .filter_map(|((key, distance), row)| {
                let all = row?;
                let fields = match return_fields {
                    None => all,
                    Some(names) => project(&all, names).unwrap_or_default(),
                };
                Some(SearchHit {
                    key,
                    distance,
                    fields,
                })
            })
            .collect())
    }

    fn filtered_keys(
        conn: &Connection,
        namespace: Namespace,
        filter: &SearchFilter,
    ) -> Result<HashSet<String>> {
        let ns = SqlValue::Text(namespace.as_str().to_owned());
        let mut args = vec![ns.clone()];
        let mut sql = if filter.projects.is_empty() {
            String::from("SELECT key FROM memories WHERE namespace = ?")
        } else {
            // A single OR on the project columns can walk the whole namespace
            // before the matrix sees its small allowed set. Seek each project
            // index and apply the other conditions only to the matching keys.
            let marks = placeholders(filter.projects.len());
            args.extend(filter.projects.iter().cloned().map(SqlValue::Text));
            args.push(ns);
            args.extend(filter.projects.iter().cloned().map(SqlValue::Text));
            format!(
                "SELECT key FROM memories WHERE key IN (
                     SELECT key FROM memories WHERE namespace = ? AND project IN ({marks})
                     UNION ALL
                     SELECT key FROM memories WHERE namespace = ? AND project_name IN ({marks})
                 )"
            )
        };
        push_state_filter(&mut sql, &mut args, &filter.states);
        push_trust_filter(&mut sql, &mut args, &filter.trusts);
        push_time_filter(&mut sql, &mut args, filter.valid_at, filter.known_at);
        let mut stmt = conn.prepare(&sql)?;
        let rows = stmt.query_map(params_from_iter(args), |r| r.get::<_, String>(0))?;
        rows.collect::<std::result::Result<HashSet<_>, _>>()
            .map_err(StoreError::from)
    }
}

// -- shared row helpers ------------------------------------------------------

/// The longest key the store accepts.
///
/// Keys are ULIDs, project names and `mem:skill:gen:<domain>-<user>` forms,
/// all far shorter; the cap keeps a backup or bundle from smuggling in a key
/// the size of a record.
pub const MAX_KEY_BYTES: usize = 512;

/// A key must carry a known prefix and a non-empty id after it, with no
/// control characters (a NUL or newline would corrupt logs and any text
/// export) and a bounded length.
pub(crate) fn validate_key(key: &str) -> Result<()> {
    let invalid = || StoreError::InvalidKey(key.chars().take(50).collect());
    let rest = VALID_KEY_PREFIXES
        .iter()
        .find_map(|p| key.strip_prefix(p))
        .ok_or_else(invalid)?;
    if rest.is_empty() || key.len() > MAX_KEY_BYTES || key.chars().any(char::is_control) {
        return Err(invalid());
    }
    Ok(())
}

pub(crate) fn memory_namespace(key: &str) -> Result<Namespace> {
    validate_key(key)?;
    key.strip_prefix("mem:")
        .and_then(|rest| rest.split(':').next())
        .and_then(|ns| ns.parse().ok())
        .ok_or_else(|| StoreError::InvalidKey(key.chars().take(50).collect()))
}

pub(crate) fn placeholders(n: usize) -> String {
    vec!["?"; n].join(", ")
}

/// Memory keys and the rest, each in the order given.
fn split_keys(keys: &[String]) -> (Vec<&str>, Vec<&str>) {
    keys.iter()
        .map(String::as_str)
        .partition(|k| k.starts_with("mem:"))
}

/// Rows back into the order of `keys`. A record found under a key is
/// handed out once per mention: keys are normally unique, and only a list
/// that repeats one pays for the clone.
fn align(keys: &[String], mut found: HashMap<String, Fields>) -> Vec<Option<Fields>> {
    let unique = keys
        .iter()
        .map(String::as_str)
        .collect::<HashSet<_>>()
        .len()
        == keys.len();
    keys.iter()
        .map(|k| {
            let row = if unique {
                found.remove(k)
            } else {
                found.get(k).cloned()
            };
            row.filter(|f| !f.is_empty())
        })
        .collect()
}

/// `$."name"` for each field, or `None` when a name can't be quoted. Every
/// field the engine reads is a plain identifier; the guard is for callers
/// passing user text.
fn json_paths(fields: &[&str]) -> Option<Vec<String>> {
    fields
        .iter()
        .map(|f| (!f.contains(['"', '\\', '\0'])).then(|| format!("$.\"{f}\"")))
        .collect()
}

/// The requested fields of a row whose columns after the key are their
/// `json_extract` values, or `None` when it has none of them. Every stored
/// value is a string; a number met in a hand-edited row is kept as its text
/// rather than refused.
fn read_projection(row: &rusqlite::Row<'_>, fields: &[&str]) -> Result<Option<Fields>> {
    let mut projected = Fields::new();
    for (i, name) in fields.iter().enumerate() {
        let value = match row.get_ref(i + 1)? {
            rusqlite::types::ValueRef::Null | rusqlite::types::ValueRef::Blob(_) => continue,
            rusqlite::types::ValueRef::Text(t) => String::from_utf8_lossy(t).into_owned(),
            rusqlite::types::ValueRef::Integer(i) => i.to_string(),
            rusqlite::types::ValueRef::Real(r) => r.to_string(),
        };
        projected.insert((*name).to_owned(), value);
    }
    Ok((!projected.is_empty()).then_some(projected))
}

/// The requested fields of a whole record, or `None` when it has none.
fn project(all: &Fields, fields: &[&str]) -> Option<Fields> {
    let projected: Fields = fields
        .iter()
        .filter_map(|f| all.get(*f).map(|v| ((*f).to_owned(), v.clone())))
        .collect();
    (!projected.is_empty()).then_some(projected)
}

/// `COALESCE(state, 'active') IN (states)`, written so the
/// `(namespace, state)` index still applies: a missing state matches only
/// when `active` is allowed.
fn push_state_filter(sql: &mut String, args: &mut Vec<SqlValue>, states: &[String]) {
    if states.is_empty() {
        return;
    }
    let _ = write!(sql, " AND (state IN ({})", placeholders(states.len()));
    args.extend(states.iter().cloned().map(SqlValue::Text));
    if states.iter().any(|s| s == "active") {
        sql.push_str(" OR state IS NULL");
    }
    sql.push(')');
}

/// The generated `trust` column always has a value, so this is a plain IN.
/// The bi-temporal conditions (#26). Each is the SQL spelling of
/// [`valid_at`] and [`known_at`], over the generated columns.
fn push_time_filter(
    sql: &mut String,
    args: &mut Vec<SqlValue>,
    valid: Option<f64>,
    known: Option<f64>,
) {
    if let Some(t) = valid {
        sql.push_str(" AND COALESCE(valid_from, created_at, 0) <= ?");
        args.push(SqlValue::Real(t));
        // With `known` too, an end recorded after `known` doesn't count,
        // which the columns can't say: the end is checked by the caller
        // ([`valid_at_as_known`]) and the SQL stays a superset.
        if known.is_none() {
            sql.push_str(" AND (valid_to IS NULL OR valid_to > ?)");
            args.push(SqlValue::Real(t));
        }
    }
    if let Some(t) = known {
        sql.push_str(
            " AND COALESCE(created_at, 0) <= ? AND (retired_at IS NULL OR retired_at > ?)",
        );
        args.extend([SqlValue::Real(t), SqlValue::Real(t)]);
    }
}

fn push_trust_filter(sql: &mut String, args: &mut Vec<SqlValue>, trusts: &[String]) {
    if trusts.is_empty() {
        return;
    }
    let _ = write!(sql, " AND trust IN ({})", placeholders(trusts.len()));
    args.extend(trusts.iter().cloned().map(SqlValue::Text));
}

pub(crate) fn parse_fields(key: &str, raw: &str) -> Result<Fields> {
    serde_json::from_str(raw).map_err(|source| StoreError::CorruptRecord {
        key: key.to_owned(),
        source,
    })
}

pub(crate) fn load_fields(conn: &Connection, key: &str) -> Result<Option<Fields>> {
    let mut stmt = conn.prepare_cached("SELECT fields FROM memories WHERE key = ?1")?;
    let raw: Option<String> = stmt.query_row(params![key], |r| r.get(0)).optional()?;
    raw.map(|raw| parse_fields(key, &raw)).transpose()
}

pub(crate) fn existing_keys(conn: &Connection, keys: &[String]) -> Result<HashSet<String>> {
    let mut found = HashSet::new();
    for chunk in keys.chunks(IN_CHUNK) {
        let sql = format!(
            "SELECT key FROM memories WHERE key IN ({})",
            placeholders(chunk.len())
        );
        let mut stmt = conn.prepare(&sql)?;
        let rows = stmt.query_map(params_from_iter(chunk), |r| r.get::<_, String>(0))?;
        for key in rows {
            found.insert(key?);
        }
    }
    Ok(found)
}

/// Merge `updates` into a memory, creating it if needed, and keep the v7
/// identity fields right: a new memory gets this store's `origin_id`,
/// `epoch` 1 and the default classification, and any write of `content`
/// recomputes `content_hash`. Bumping `epoch` on a meaningful edit is the
/// engine's decision (v7 spec §5), not the store's.
pub(crate) fn merge_memory(
    conn: &Connection,
    key: &str,
    namespace: Namespace,
    updates: &Fields,
    origin_id: &str,
) -> Result<Fields> {
    let existing = load_fields(conn, key)?;
    merge_memory_into(conn, key, namespace, existing, updates, origin_id)
}

/// [`merge_memory`], recording the change in the audit log. Records are read
/// first only when the log is on, so with it off this is `merge_memory`.
pub(crate) fn merge_audited(
    conn: &Connection,
    audit: &mut Recorder,
    key: &str,
    namespace: Namespace,
    updates: &Fields,
    origin_id: &str,
) -> Result<()> {
    let existing = load_fields(conn, key)?;
    merge_audited_into(conn, audit, key, namespace, existing, updates, origin_id)
}

/// [`merge_audited`] for a caller that has already read the record.
pub(crate) fn merge_audited_into(
    conn: &Connection,
    audit: &mut Recorder,
    key: &str,
    namespace: Namespace,
    existing: Option<Fields>,
    updates: &Fields,
    origin_id: &str,
) -> Result<()> {
    let old = if audit.wants_old(conn)? {
        existing.clone()
    } else {
        None
    };
    let new = merge_memory_into(conn, key, namespace, existing, updates, origin_id)?;
    audit.memory(conn, key, old.as_ref(), Some(&new))
}

/// [`merge_memory`] for a caller that has already read the record, so the
/// row is not fetched twice.
pub(crate) fn merge_memory_into(
    conn: &Connection,
    key: &str,
    namespace: Namespace,
    existing: Option<Fields>,
    updates: &Fields,
    origin_id: &str,
) -> Result<Fields> {
    let created = existing.is_none();
    let mut fields = existing.unwrap_or_default();
    for (name, value) in updates {
        if name != "vector" {
            fields.insert(name.clone(), value.clone());
        }
    }
    if updates.contains_key("content") || (created && fields.contains_key("content")) {
        match fields.get("content").filter(|c| !c.is_empty()) {
            Some(content) => {
                let hash = content_hash(content);
                fields.insert("content_hash".to_owned(), hash);
            }
            None => {
                fields.remove("content_hash");
            }
        }
    }
    if created {
        fields
            .entry("origin_id".to_owned())
            .or_insert_with(|| origin_id.to_owned());
        fields
            .entry("epoch".to_owned())
            .or_insert_with(|| "1".to_owned());
        fields
            .entry("classification".to_owned())
            .or_insert_with(|| DEFAULT_CLASSIFICATION.to_owned());
    }
    let json = serde_json::to_string(&fields).map_err(|source| StoreError::CorruptRecord {
        key: key.to_owned(),
        source,
    })?;
    let mut stmt = conn.prepare_cached(
        "INSERT INTO memories (key, namespace, fields) VALUES (?1, ?2, ?3)
         ON CONFLICT (key) DO UPDATE SET fields = excluded.fields",
    )?;
    stmt.execute(params![key, namespace.as_str(), json])?;
    Ok(fields)
}

/// Delete memories inside the caller's transaction, with everything a
/// forget takes along: the recall log entries that name them, what daydream
/// kept of the words they were made from, and their text in the audit log.
/// Each is recorded (in the log, and in telepathy's outbox as a tombstone).
/// Returns the keys that were there. The caller drops them from the matrix.
pub(crate) fn delete_memories_in(
    tx: &Connection,
    audit: &mut Recorder,
    keys: &[&str],
) -> Result<Vec<String>> {
    let mut removed = Vec::new();
    scrub_recall_log(tx, keys)?;
    let wants_old = audit.wants_old(tx)?;
    for chunk in keys.chunks(IN_CHUNK) {
        // A daydreamed memory takes the words it was made from with it.
        crate::transcripts::scrub_signals_of(tx, chunk)?;
        // Before the delete's own row is written, so it can say how many
        // earlier rows lost their text.
        audit
            .scrubbed
            .extend(crate::audit::scrub_forgotten(tx, chunk)?);
        // The fields come back with the key when the log or telepathy wants
        // them, which is all either needs to say what was deleted.
        let columns = if wants_old { "key, fields" } else { "key, ''" };
        let sql = format!(
            "DELETE FROM memories WHERE key IN ({}) RETURNING {columns}",
            placeholders(chunk.len())
        );
        let mut stmt = tx.prepare(&sql)?;
        let rows = stmt.query_map(params_from_iter(chunk), |r| {
            Ok((r.get::<_, String>(0)?, r.get::<_, String>(1)?))
        })?;
        let mut gone = Vec::new();
        for row in rows {
            gone.push(row?);
        }
        drop(stmt);
        for (key, raw) in gone {
            if wants_old {
                let old = parse_fields(&key, &raw)?;
                audit.memory(tx, &key, Some(&old), None)?;
            }
            removed.push(key);
        }
    }
    Ok(removed)
}

pub(crate) fn write_vector(conn: &Connection, key: &str, vector: &[f32]) -> Result<()> {
    let mut stmt = conn.prepare_cached(
        "INSERT INTO vectors (key, data) VALUES (?1, ?2)
         ON CONFLICT (key) DO UPDATE SET data = excluded.data",
    )?;
    stmt.execute(params![key, to_bytes(vector)])?;
    Ok(())
}

pub(crate) fn vector_generation(conn: &Connection) -> Result<i64> {
    let mut stmt = conn.prepare_cached(
        "SELECT CAST(value AS INTEGER) FROM store_meta WHERE name = 'vector_generation'",
    )?;
    Ok(stmt
        .query_row([], |row| row.get(0))
        .optional()?
        .unwrap_or(0))
}

/// A forget takes the recall log with it: every `log:recall:*` entry whose
/// results named a forgotten memory is deleted, since its `query` is the
/// text someone searched for that memory with and would otherwise survive
/// in exports and backups for the log's 30 days. Runs inside the delete's
/// transaction, so it rolls back with it.
///
/// The log is read once and matched in memory, not scanned once per key:
/// deleting a project of 2,000 memories against 5,000 log entries was ten
/// seconds of full scans with the connection held.
fn scrub_recall_log(tx: &Connection, keys: &[&str]) -> Result<usize> {
    if keys.is_empty() {
        return Ok(0);
    }
    let forgotten: HashSet<&str> = keys.iter().copied().collect();
    let mut doomed: Vec<String> = Vec::new();
    {
        let mut stmt = tx.prepare_cached(
            "SELECT key, json_extract(value, '$.result_keys') FROM kv
              WHERE key >= 'log:recall:' AND key < 'log:recall;'",
        )?;
        let mut rows = stmt.query([])?;
        while let Some(row) = rows.next()? {
            let rusqlite::types::ValueRef::Text(text) = row.get_ref(1)? else {
                continue;
            };
            let text = String::from_utf8_lossy(text);
            if names_a_forgotten_key(&text, &forgotten) {
                doomed.push(row.get(0)?);
            }
        }
    }
    let mut removed = 0;
    for chunk in doomed.chunks(IN_CHUNK) {
        let sql = format!(
            "DELETE FROM kv WHERE key IN ({})",
            placeholders(chunk.len())
        );
        removed += tx.execute(&sql, params_from_iter(chunk))?;
    }
    Ok(removed)
}

/// Whether a log entry's `result_keys` (a JSON array held as a string)
/// names one of `forgotten`. A value that isn't such an array is searched
/// for each key in quotes, so one key can't match another it is a prefix
/// of, which is how the log was matched before it was parsed.
fn names_a_forgotten_key(result_keys: &str, forgotten: &HashSet<&str>) -> bool {
    match serde_json::from_str::<Vec<String>>(result_keys) {
        Ok(list) => list.iter().any(|k| forgotten.contains(k.as_str())),
        Err(_) => forgotten
            .iter()
            .any(|k| result_keys.contains(&format!("\"{k}\""))),
    }
}

/// `(namespace, state, count)`.
pub type StateCount = (String, String, u64);

/// What [`Store::dashboard_counts`] returns.
#[derive(Debug, Default, Clone)]
pub struct DashboardCounts {
    /// `(namespace, state, count)`, an unset state counted as active.
    pub by_namespace_state: Vec<(String, String, u64)>,
    /// `(namespace, week, count)` of memories created, week 0 the oldest.
    pub created_weekly: Vec<(String, i64, u64)>,
    /// `(project, memories, updated recently)`, the eight busiest.
    pub projects: Vec<(String, u64, u64)>,
    /// Episodic `(outcome, count)`.
    pub outcomes: Vec<(String, u64)>,
    /// Episodic `(effort score 1 to 5, count)`.
    pub efforts: Vec<(i64, u64)>,
    /// `(day, articles)` over the last 30 days, day 0 the oldest.
    pub articles_daily: Vec<(i64, u64)>,
    /// `(trust, count)` across every namespace.
    pub trust: Vec<(String, u64)>,
    /// Project contexts `(state, count)`.
    pub project_contexts: Vec<(String, u64)>,
    /// The ten most recently updated keys, newest first.
    pub recent: Vec<String>,
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn keys_need_a_prefix_an_id_and_no_control_characters() {
        for key in [
            "mem:episodic:01J8X0Q9Z4T5M6N7P8R9S0T1U2",
            "mem:skill:gen:python-local",
            "meta:tool_metrics:recall",
            "topics:suppressed",
            "log:recall:1700000000.5",
        ] {
            assert!(validate_key(key).is_ok(), "{key}");
        }
        for key in [
            "",
            "secret:x",
            "mem:episodic:",
            "meta:",
            "mem:episodic:a\0b",
            "mem:episodic:a\nb",
            "mem:episodic:a\u{7f}",
        ] {
            assert!(
                matches!(validate_key(key), Err(StoreError::InvalidKey(_))),
                "{key:?}"
            );
        }
        let long = format!("mem:episodic:{}", "a".repeat(MAX_KEY_BYTES));
        assert!(matches!(
            validate_key(&long),
            Err(StoreError::InvalidKey(_))
        ));
        let just_fits = format!("mem:episodic:{}", "a".repeat(MAX_KEY_BYTES - 13));
        assert_eq!(just_fits.len(), MAX_KEY_BYTES);
        assert!(validate_key(&just_fits).is_ok());
    }

    #[test]
    fn keys_with_contradictions_finds_only_linked_rows() {
        let store = Store::open_in_memory_with_dim(2).unwrap();
        let put = |key: &str, links: Option<&str>| {
            let mut fields = Fields::from([("content".to_owned(), key.to_owned())]);
            if let Some(links) = links {
                fields.insert("contradictions".to_owned(), links.to_owned());
            }
            store.upsert(key, &fields, None).unwrap();
        };
        put("mem:episodic:01A", Some(r#"[{"key": "mem:episodic:01B"}]"#));
        put("mem:episodic:01B", Some(r#"[{"key": "mem:episodic:01A"}]"#));
        put("mem:episodic:01C", Some(""));
        put("mem:episodic:01D", None);
        put(
            "mem:knowledge:01E",
            Some(r#"[{"key": "mem:episodic:01A"}]"#),
        );
        assert_eq!(
            store.keys_with_contradictions("mem:episodic:").unwrap(),
            ["mem:episodic:01A", "mem:episodic:01B"]
        );
        assert_eq!(
            store.keys_with_contradictions("mem:knowledge:").unwrap(),
            ["mem:knowledge:01E"]
        );
        // It walks the partial index.
        let plan: Vec<String> = {
            let conn = store.conn();
            let sql = format!(
                "EXPLAIN QUERY PLAN SELECT key FROM memories WHERE key >= 'mem:' AND key < 'mem:\u{10FFFF}' AND {} ORDER BY key",
                crate::schema::LINKED_CONDITION
            );
            let mut stmt = conn.prepare(&sql).unwrap();
            stmt.query_map([], |r| r.get::<_, String>(3))
                .unwrap()
                .collect::<rusqlite::Result<_>>()
                .unwrap()
        };
        assert!(
            plan.iter().any(|p| p.contains("memories_linked")),
            "{plan:?}"
        );
    }

    #[test]
    fn indexed_lineage_looks_up_both_links_once_across_batches() {
        let store = Store::open_in_memory_with_dim(2).unwrap();
        let set = |key, name, value| store.set_field(key, name, value).unwrap();
        set("mem:knowledge:fact", "enriched_from", "source");
        set("mem:knowledge:fact", "source_doc_id", "doc");
        set("mem:preference:derived", "source_doc_id", "doc");
        set("mem:knowledge:unrelated", "enriched_from", "other");
        set("mem:episodic:sibling", "doc_id", "doc");
        set("mem:project:unrelated", "doc_id", "doc");
        set("mem:project:unrelated", "enriched_from", "source");
        let mut sources = vec!["source"; IN_CHUNK];
        sources.push("doc");
        assert_eq!(
            store.derived_keys(&sources).unwrap(),
            ["mem:knowledge:fact", "mem:preference:derived"]
        );
        assert_eq!(
            store.document_keys("episodic", &["doc"]).unwrap(),
            ["mem:episodic:sibling"]
        );
    }

    #[test]
    fn only_vector_changes_advance_the_generation_even_for_older_writers() {
        let store = Store::open_in_memory_with_dim(2).unwrap();
        let generation = || vector_generation(&store.conn()).unwrap();
        let key = "mem:episodic:g";
        store.set_field(key, "content", "first").unwrap();
        store.string_set("meta:metrics", "1", None).unwrap();
        assert_eq!(generation(), 0);
        store.set_vector(key, &[1.0, 0.0]).unwrap();
        let inserted = generation();
        assert!(inserted > 0);
        store.set_vector(key, &[1.0, 0.0]).unwrap();
        assert_eq!(generation(), inserted);
        store.set_field(key, "state", "archived").unwrap();
        assert_eq!(generation(), inserted);
        // SQL writes outside the Store API still run the triggers, including
        // foreign-key deletion. Rolled-back updates do not invalidate anything.
        {
            let mut conn = store.conn();
            let tx = conn.transaction().unwrap();
            write_vector(&tx, key, &[0.0, 1.0]).unwrap();
            assert!(vector_generation(&tx).unwrap() > inserted);
        }
        assert_eq!(generation(), inserted);
        write_vector(&store.conn(), key, &[0.0, 1.0]).unwrap();
        let changed = generation();
        assert!(changed > inserted);
        assert_eq!(
            store.get_vectors_multi(&[key.to_owned()]),
            [Some(vec![0.0, 1.0])]
        );
        store
            .conn()
            .execute("DELETE FROM memories WHERE key = ?1", [key])
            .unwrap();
        assert!(generation() > changed);
        assert_eq!(store.vector_count(Namespace::Episodic), 0);
    }

    #[test]
    fn the_dashboard_counts_namespaces_growth_projects_and_outcomes() {
        let store = Store::open_in_memory_with_dim(2).unwrap();
        let now = 10_000_000.0;
        let put = |key: &str, extra: &[(&str, &str)], created: f64| {
            let mut fields = Fields::from([
                ("content".to_owned(), key.to_owned()),
                ("created_at".to_owned(), created.to_string()),
                ("updated_at".to_owned(), created.to_string()),
            ]);
            for (k, v) in extra {
                fields.insert((*k).to_owned(), (*v).to_owned());
            }
            store.upsert(key, &fields, None).unwrap();
        };
        put(
            "mem:episodic:1",
            &[
                ("project", "omnimem"),
                ("outcome", "succeeded"),
                ("effort_score", "3"),
            ],
            now - 3600.0,
        );
        put(
            "mem:episodic:2",
            &[
                ("project", "omnimem"),
                ("state", "archived"),
                ("outcome", "abandoned"),
                ("effort_score", "5"),
            ],
            now - 8.0 * 86_400.0,
        );
        put(
            "mem:episodic:3",
            &[("project", "other")],
            now - 400.0 * 86_400.0,
        );
        put(
            "mem:project:omnimem",
            &[("project_name", "omnimem"), ("goals", "x")],
            now - 60.0,
        );
        put(
            "mem:knowledge:a",
            &[("feed_name", "Rust Blog"), ("project", "RSS")],
            now - 2.0 * 86_400.0,
        );

        let counts = store.dashboard_counts(now, 26, 30).unwrap();
        let count = |ns: &str, state: &str| {
            counts
                .by_namespace_state
                .iter()
                .find(|(n, s, _)| n == ns && s == state)
                .map_or(0, |r| r.2)
        };
        assert_eq!(count("episodic", "active"), 2);
        assert_eq!(count("episodic", "archived"), 1);
        assert_eq!(count("knowledge", "active"), 1);
        // The 400-day-old memory is outside the 26 weeks.
        let weekly: u64 = counts
            .created_weekly
            .iter()
            .filter(|(ns, _, _)| ns == "episodic")
            .map(|r| r.2)
            .sum();
        assert_eq!(weekly, 2);
        assert!(
            counts
                .created_weekly
                .iter()
                .all(|(_, week, _)| (0..26).contains(week))
        );
        // Articles aren't a project, and a project's context row is the
        // project, not one of its memories (as `memory_counts_by_project`
        // counts), so the dashboard and the Projects page agree.
        assert_eq!(counts.projects[0], ("omnimem".to_owned(), 2, 2));
        assert!(counts.projects.iter().all(|(p, _, _)| p != "RSS"));
        assert_eq!(
            counts.projects.iter().find(|p| p.0 == "other").unwrap().2,
            0
        );
        assert!(counts.outcomes.contains(&("succeeded".to_owned(), 1)));
        assert!(counts.outcomes.contains(&("abandoned".to_owned(), 1)));
        assert_eq!(counts.efforts, vec![(3, 1), (5, 1)]);
        assert_eq!(counts.articles_daily, vec![(28, 1)]);
    }

    #[test]
    fn vectorless_memories_are_listed_until_given_a_vector() {
        let store = Store::open_in_memory_with_dim(2).unwrap();
        let fields = Fields::from([("content".to_owned(), "x".to_owned())]);
        store.upsert("mem:episodic:a", &fields, None).unwrap();
        store
            .upsert("mem:knowledge:b", &fields, Some(&[1.0, 0.0]))
            .unwrap();
        store.set_fields("mem:episodic:c", &fields).unwrap();
        assert_eq!(
            store.memories_without_vectors().unwrap(),
            ["mem:episodic:a", "mem:episodic:c"]
        );
        assert!(store.set_vector("mem:episodic:a", &[0.0, 1.0]).unwrap());
        assert_eq!(
            store.memories_without_vectors().unwrap(),
            ["mem:episodic:c"]
        );
    }

    #[test]
    fn rows_and_matrix_change_together_under_contention() {
        // Writers and deleters race on the same keys; at every quiet point
        // the matrix must hold exactly the vectors of the rows that exist.
        let store = std::sync::Arc::new(Store::open_in_memory_with_dim(2).unwrap());
        let fields = Fields::from([("content".to_owned(), "x".to_owned())]);
        let keys: Vec<String> = (0..8).map(|i| format!("mem:episodic:{i}")).collect();
        let workers: Vec<_> = (0..4)
            .map(|w| {
                let store = std::sync::Arc::clone(&store);
                let keys = keys.clone();
                let fields = fields.clone();
                std::thread::spawn(move || {
                    for round in 0..200 {
                        let key = &keys[(round + w) % keys.len()];
                        if (round + w) % 3 == 0 {
                            store.delete(key).unwrap();
                        } else {
                            store.upsert(key, &fields, Some(&[1.0, 0.0])).unwrap();
                        }
                    }
                })
            })
            .collect();
        for worker in workers {
            worker.join().unwrap();
        }
        let rows = store.scan_prefix("mem:episodic:").unwrap();
        let with_vector = store.memories_without_vectors().unwrap();
        assert!(
            with_vector.is_empty(),
            "every row was written with a vector"
        );
        assert_eq!(store.vector_count(Namespace::Episodic), rows.len());
        let vectors = store.get_vectors_multi(&rows);
        assert!(vectors.iter().all(Option::is_some));
        let report = store.reload_vectors().unwrap();
        assert_eq!(report[&Namespace::Episodic], (rows.len(), rows.len()));
    }

    #[test]
    fn json_paths_quote_names_and_refuse_the_unquotable() {
        assert_eq!(
            json_paths(&["state", "a.b", "with space"]).unwrap(),
            [r#"$."state""#, r#"$."a.b""#, r#"$."with space""#]
        );
        assert!(json_paths(&["state", "quo\"te"]).is_none());
        assert!(json_paths(&["back\\slash"]).is_none());
    }

    #[test]
    fn repeated_keys_each_get_the_record() {
        let store = Store::open_in_memory_with_dim(2).unwrap();
        let fields = Fields::from([("content".to_owned(), "x".to_owned())]);
        store.set_fields("mem:episodic:a", &fields).unwrap();
        let twice = vec!["mem:episodic:a".to_owned(), "mem:episodic:a".to_owned()];
        let rows = store.get_multi(&twice).unwrap();
        assert!(rows.iter().all(Option::is_some), "{rows:?}");
        let rows = store.get_fields_multi(&twice, &["content"]).unwrap();
        assert!(rows.iter().all(Option::is_some), "{rows:?}");
    }
}
