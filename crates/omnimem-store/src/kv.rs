//! Non-memory records: what were `meta:*`, `log:recall:*`, `topics:*` and
//! cache keys in Valkey. Hashes, sets and strings, with optional expiry.

use std::collections::HashMap;
use std::time::Duration;

use rusqlite::{Connection, OptionalExtension, TransactionBehavior, params, params_from_iter};
use serde_json::Value;

use crate::store::{Fields, IN_CHUNK, placeholders, validate_key};
use crate::time::now;
use crate::{Result, Store, StoreError};

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Kind {
    Hash,
    Set,
    String,
}

impl Kind {
    fn as_str(self) -> &'static str {
        match self {
            Self::Hash => "hash",
            Self::Set => "set",
            Self::String => "string",
        }
    }

    fn parse(s: &str) -> Self {
        match s {
            "set" => Self::Set,
            "string" => Self::String,
            _ => Self::Hash,
        }
    }
}

struct Entry {
    kind: Kind,
    value: Value,
    expires_at: Option<f64>,
}

/// A live entry. An expired one is deleted on sight and reads as absent.
fn load(conn: &Connection, key: &str) -> Result<Option<Entry>> {
    let mut stmt = conn.prepare_cached("SELECT kind, value, expires_at FROM kv WHERE key = ?1")?;
    let row: Option<(String, String, Option<f64>)> = stmt
        .query_row(params![key], |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)))
        .optional()?;
    let Some((kind, raw, expires_at)) = row else {
        return Ok(None);
    };
    if expires_at.is_some_and(|t| t <= now()) {
        delete_expired(conn, key)?;
        return Ok(None);
    }
    let value = serde_json::from_str(&raw).map_err(|source| StoreError::CorruptRecord {
        key: key.to_owned(),
        source,
    })?;
    Ok(Some(Entry {
        kind: Kind::parse(&kind),
        value,
        expires_at,
    }))
}

fn delete_expired(conn: &Connection, key: &str) -> Result<()> {
    // Another connection may have renewed the key since we read it.
    let mut stmt = conn.prepare_cached("DELETE FROM kv WHERE key = ?1 AND expires_at <= ?2")?;
    stmt.execute(params![key, now()])?;
    Ok(())
}

/// The live hashes among `keys`, added to `out` by key. One `IN (...)`
/// query per chunk, so a recall-log sweep or a search over `meta:` keys
/// is not a round trip per key. A key holding a set or a string is a
/// [`StoreError::WrongType`], and an expired entry is deleted on sight
/// and left out, exactly as reading each key alone would do; an empty
/// hash is left out as [`Store::hash_get_all`] reports it absent.
pub(crate) fn load_hashes(
    conn: &Connection,
    keys: &[&str],
    out: &mut HashMap<String, Fields>,
) -> Result<()> {
    if keys.is_empty() {
        return Ok(());
    }
    let now = now();
    let mut expired = Vec::new();
    for chunk in keys.chunks(IN_CHUNK) {
        let sql = format!(
            "SELECT key, kind, value, expires_at FROM kv WHERE key IN ({})",
            placeholders(chunk.len())
        );
        let mut stmt = conn.prepare(&sql)?;
        let mut rows = stmt.query(params_from_iter(chunk))?;
        while let Some(row) = rows.next()? {
            let key: String = row.get(0)?;
            let kind: String = row.get(1)?;
            let raw: String = row.get(2)?;
            let expires_at: Option<f64> = row.get(3)?;
            if expires_at.is_some_and(|t| t <= now) {
                expired.push(key);
                continue;
            }
            let entry = Entry {
                kind: Kind::parse(&kind),
                value: serde_json::from_str(&raw).map_err(|source| StoreError::CorruptRecord {
                    key: key.clone(),
                    source,
                })?,
                expires_at,
            };
            expect(&key, &entry, Kind::Hash)?;
            let fields = hash_from(&entry.value);
            if !fields.is_empty() {
                out.insert(key, fields);
            }
        }
    }
    for key in &expired {
        delete_expired(conn, key)?;
    }
    Ok(())
}

fn save(
    conn: &Connection,
    key: &str,
    kind: Kind,
    value: &Value,
    expires_at: Option<f64>,
) -> Result<()> {
    let mut stmt = conn.prepare_cached(
        "INSERT INTO kv (key, kind, value, expires_at) VALUES (?1, ?2, ?3, ?4)
         ON CONFLICT (key) DO UPDATE SET kind = excluded.kind, value = excluded.value, expires_at = excluded.expires_at",
    )?;
    stmt.execute(params![key, kind.as_str(), value.to_string(), expires_at])?;
    Ok(())
}

fn expect(key: &str, entry: &Entry, expected: Kind) -> Result<()> {
    if entry.kind == expected {
        Ok(())
    } else {
        Err(StoreError::WrongType {
            key: key.to_owned(),
            expected: expected.as_str(),
            actual: entry.kind.as_str(),
        })
    }
}

fn hash_from(value: &Value) -> Fields {
    value
        .as_object()
        .map(|o| {
            o.iter()
                .filter_map(|(k, v)| v.as_str().map(|s| (k.clone(), s.to_owned())))
                .collect()
        })
        .unwrap_or_default()
}

/// HSET on a non-memory key: merge fields, keep any expiry.
pub(crate) fn hash_merge(conn: &Connection, key: &str, fields: &Fields) -> Result<()> {
    hash_merge_expiring(conn, key, fields, None)
}

/// As [`hash_merge`], setting the expiry when `expires_at` is given.
pub(crate) fn hash_merge_expiring(
    conn: &Connection,
    key: &str,
    fields: &Fields,
    expires_at: Option<f64>,
) -> Result<()> {
    let (mut current, kept_expiry) = match load(conn, key)? {
        Some(entry) => {
            expect(key, &entry, Kind::Hash)?;
            (hash_from(&entry.value), entry.expires_at)
        }
        None => (Fields::new(), None),
    };
    current.extend(fields.iter().map(|(k, v)| (k.clone(), v.clone())));
    save(
        conn,
        key,
        Kind::Hash,
        &serde_json::to_value(&current).unwrap_or_default(),
        expires_at.or(kept_expiry),
    )
}

/// The members of a set, empty when there is none.
pub(crate) fn set_members_of(conn: &Connection, key: &str) -> Result<Vec<String>> {
    Ok(match load(conn, key)? {
        Some(entry) => {
            expect(key, &entry, Kind::Set)?;
            entry
                .value
                .as_array()
                .map(|a| {
                    a.iter()
                        .filter_map(|v| v.as_str().map(str::to_owned))
                        .collect()
                })
                .unwrap_or_default()
        }
        None => Vec::new(),
    })
}

pub(crate) fn set_union(conn: &Connection, key: &str, members: &[String]) -> Result<usize> {
    let (mut current, expiry) = match load(conn, key)? {
        Some(entry) => {
            expect(key, &entry, Kind::Set)?;
            let members: Vec<String> = entry
                .value
                .as_array()
                .map(|a| {
                    a.iter()
                        .filter_map(|v| v.as_str().map(str::to_owned))
                        .collect()
                })
                .unwrap_or_default();
            (members, entry.expires_at)
        }
        None => (Vec::new(), None),
    };
    let before = current.len();
    current.extend(members.iter().cloned());
    current.sort();
    current.dedup();
    let added = current.len() - before;
    save(conn, key, Kind::Set, &Value::from(current), expiry)?;
    Ok(added)
}

/// SREM inside the caller's transaction: the members that were there and
/// went, in the set's order.
pub(crate) fn set_remove_in(
    conn: &Connection,
    key: &str,
    members: &[String],
) -> Result<Vec<String>> {
    let Some(entry) = load(conn, key)? else {
        return Ok(Vec::new());
    };
    expect(key, &entry, Kind::Set)?;
    let current: Vec<String> = entry
        .value
        .as_array()
        .map(|a| {
            a.iter()
                .filter_map(|v| v.as_str().map(str::to_owned))
                .collect()
        })
        .unwrap_or_default();
    let (gone, kept): (Vec<String>, Vec<String>) =
        current.into_iter().partition(|m| members.contains(m));
    if kept.is_empty() {
        conn.execute("DELETE FROM kv WHERE key = ?1", params![key])?;
    } else if !gone.is_empty() {
        save(conn, key, Kind::Set, &Value::from(kept), entry.expires_at)?;
    }
    Ok(gone)
}

impl Store {
    /// All fields of a non-memory hash.
    pub fn hash_get_all(&self, key: &str) -> Result<Option<Fields>> {
        let conn = self.conn();
        match load(&conn, key)? {
            Some(entry) => {
                expect(key, &entry, Kind::Hash)?;
                Ok(Some(hash_from(&entry.value)).filter(|f| !f.is_empty()))
            }
            None => Ok(None),
        }
    }

    pub fn hash_set(&self, key: &str, fields: &Fields) -> Result<()> {
        validate_key(key)?;
        hash_merge(&self.conn(), key, fields)
    }

    /// HSET then EXPIRE, in one write: what a recall's log entry needs, and
    /// one commit instead of two on every recall.
    pub fn hash_set_expiring(&self, key: &str, fields: &Fields, ttl: Duration) -> Result<()> {
        validate_key(key)?;
        hash_merge_expiring(&self.conn(), key, fields, Some(now() + ttl.as_secs_f64()))
    }

    /// Count this briefing and, when due, claim the project's maintenance
    /// pass. The counter and lease move in one writer transaction across
    /// processes. Briefings during a pass count towards the next one.
    pub fn claim_maintenance(&self, project: &str, interval: i64) -> Result<Option<String>> {
        if interval <= 0 {
            return Ok(None);
        }
        let key = format!("meta:maintenance:{project}");
        let lease = format!("meta:maintenance_claim:{project}");
        validate_key(&key)?;
        validate_key(&lease)?;
        let mut conn = self.conn();
        let tx = conn.transaction_with_behavior(TransactionBehavior::Immediate)?;
        let current = load(&tx, &key)?;
        let (mut fields, expiry) = if let Some(entry) = current {
            expect(&key, &entry, Kind::Hash)?;
            (hash_from(&entry.value), entry.expires_at)
        } else {
            (Fields::new(), None)
        };
        let count = fields
            .get("briefing_count")
            .map_or(Ok(0_i64), |value| value.trim().parse())
            .map_err(|_| StoreError::NotAnInteger {
                key: key.clone(),
                field: "briefing_count".to_owned(),
            })?
            .saturating_add(1);
        let claim = if count >= interval && load(&tx, &lease)?.is_none() {
            // A crashed process cannot block the project forever. A string
            // lease, unlike the maintenance report hash, never travels in a backup.
            let token = ulid::Ulid::generate().to_string();
            save(
                &tx,
                &lease,
                Kind::String,
                &Value::from(token.as_str()),
                Some(now() + 3600.0),
            )?;
            Some(token)
        } else {
            None
        };
        let next = if claim.is_some() { 0 } else { count };
        fields.insert("briefing_count".to_owned(), next.to_string());
        save(
            &tx,
            &key,
            Kind::Hash,
            &serde_json::to_value(fields).unwrap_or_default(),
            expiry,
        )?;
        tx.commit()?;
        Ok(claim)
    }

    /// Publish a completed report without overwriting later briefings, or a
    /// newer worker's report if this one's lease expired and was reclaimed.
    pub fn finish_maintenance(
        &self,
        project: &str,
        token: &str,
        ran_at: &str,
        summary: &str,
    ) -> Result<()> {
        let key = format!("meta:maintenance:{project}");
        let lease = format!("meta:maintenance_claim:{project}");
        let mut conn = self.conn();
        let tx = conn.transaction_with_behavior(TransactionBehavior::Immediate)?;
        let owned = tx.execute(
            "DELETE FROM kv WHERE key = ?1 AND kind = 'string' AND value = ?2",
            params![lease, Value::from(token).to_string()],
        )?;
        if owned > 0 {
            let fields = Fields::from([
                ("last_maintenance_at".to_owned(), ran_at.to_owned()),
                ("last_maintenance_summary".to_owned(), summary.to_owned()),
            ]);
            hash_merge(&tx, &key, &fields)?;
        }
        tx.commit()?;
        Ok(())
    }

    /// HINCRBY: add `by` to an integer field, creating it at zero.
    pub fn hash_incr(&self, key: &str, field: &str, by: i64) -> Result<i64> {
        validate_key(key)?;
        let conn = self.conn();
        let mut fields = match load(&conn, key)? {
            Some(entry) => {
                expect(key, &entry, Kind::Hash)?;
                hash_from(&entry.value)
            }
            None => Fields::new(),
        };
        let current = match fields.get(field) {
            None => 0,
            Some(raw) => raw
                .trim()
                .parse::<i64>()
                .map_err(|_| StoreError::NotAnInteger {
                    key: key.to_owned(),
                    field: field.to_owned(),
                })?,
        };
        // A counter fed from outside (a backup, a bundle) may already sit at
        // the edge; clamp rather than panic in debug or wrap in release.
        let next = current.saturating_add(by);
        fields.insert(field.to_owned(), next.to_string());
        hash_merge(&conn, key, &fields)?;
        Ok(next)
    }

    /// Several HINCRBYs and an HSET on one hash in one write, for a counter
    /// bumped on every call. A field that holds something other than an
    /// integer is left alone, as `hash_incr` refusing it would have left it,
    /// and the rest still apply.
    pub fn hash_incr_many(
        &self,
        key: &str,
        increments: &[(&str, i64)],
        set: &Fields,
    ) -> Result<()> {
        validate_key(key)?;
        let conn = self.conn();
        let mut fields = match load(&conn, key)? {
            Some(entry) => {
                expect(key, &entry, Kind::Hash)?;
                hash_from(&entry.value)
            }
            None => Fields::new(),
        };
        for (field, by) in increments {
            let current = match fields.get(*field) {
                None => 0,
                Some(raw) => match raw.trim().parse::<i64>() {
                    Ok(n) => n,
                    Err(_) => continue,
                },
            };
            fields.insert((*field).to_owned(), current.saturating_add(*by).to_string());
        }
        fields.extend(set.iter().map(|(k, v)| (k.clone(), v.clone())));
        hash_merge(&conn, key, &fields)
    }

    pub fn hash_delete_fields(&self, key: &str, fields: &[&str]) -> Result<usize> {
        let conn = self.conn();
        let Some(entry) = load(&conn, key)? else {
            return Ok(0);
        };
        expect(key, &entry, Kind::Hash)?;
        let mut current = hash_from(&entry.value);
        let removed = fields
            .iter()
            .filter(|f| current.remove(**f).is_some())
            .count();
        if current.is_empty() {
            conn.execute("DELETE FROM kv WHERE key = ?1", params![key])?;
        } else {
            save(
                &conn,
                key,
                Kind::Hash,
                &serde_json::to_value(&current).unwrap_or_default(),
                entry.expires_at,
            )?;
        }
        Ok(removed)
    }

    /// SADD: the number of members that were new.
    pub fn set_add(&self, key: &str, members: &[String]) -> Result<usize> {
        validate_key(key)?;
        let mut conn = self.conn();
        let tx = conn.transaction()?;
        let mut audit = self.recorder();
        // Only the topics that weren't there are a change worth a row.
        let fresh: Vec<String> = if audit.wants_old(&tx)? {
            let current = set_members_of(&tx, key)?;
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
        let added = set_union(&tx, key, members)?;
        audit.topics(&tx, key, &fresh, &[])?;
        tx.commit()?;
        Ok(added)
    }

    /// SREM: the number of members removed.
    pub fn set_remove(&self, key: &str, members: &[String]) -> Result<usize> {
        let mut conn = self.conn();
        let tx = conn.transaction()?;
        let gone = set_remove_in(&tx, key, members)?;
        self.recorder().topics(&tx, key, &[], &gone)?;
        tx.commit()?;
        Ok(gone.len())
    }

    /// SMEMBERS, sorted.
    pub fn set_members(&self, key: &str) -> Result<Vec<String>> {
        let conn = self.conn();
        match load(&conn, key)? {
            Some(entry) => {
                expect(key, &entry, Kind::Set)?;
                Ok(entry
                    .value
                    .as_array()
                    .map(|a| {
                        a.iter()
                            .filter_map(|v| v.as_str().map(str::to_owned))
                            .collect()
                    })
                    .unwrap_or_default())
            }
            None => Ok(Vec::new()),
        }
    }

    pub fn string_get(&self, key: &str) -> Result<Option<String>> {
        let conn = self.conn();
        match load(&conn, key)? {
            Some(entry) => {
                expect(key, &entry, Kind::String)?;
                Ok(entry.value.as_str().map(str::to_owned))
            }
            None => Ok(None),
        }
    }

    /// SET, with EX when `ttl` is given. Without one, any expiry is cleared.
    pub fn string_set(&self, key: &str, value: &str, ttl: Option<Duration>) -> Result<()> {
        validate_key(key)?;
        let expires_at = ttl.map(|t| now() + t.as_secs_f64());
        save(
            &self.conn(),
            key,
            Kind::String,
            &Value::from(value),
            expires_at,
        )
    }

    /// EXPIRE: false when the key doesn't exist.
    pub fn expire(&self, key: &str, ttl: Duration) -> Result<bool> {
        let conn = self.conn();
        if key.starts_with("mem:") {
            return Ok(false);
        }
        if load(&conn, key)?.is_none() {
            return Ok(false);
        }
        conn.execute(
            "UPDATE kv SET expires_at = ?1 WHERE key = ?2",
            params![now() + ttl.as_secs_f64(), key],
        )?;
        Ok(true)
    }

    /// DEL on a non-memory key: true when something was removed.
    pub fn kv_delete(&self, key: &str) -> Result<bool> {
        Ok(self
            .conn()
            .execute("DELETE FROM kv WHERE key = ?1", params![key])?
            > 0)
    }

    /// Delete every expired entry. Reads already ignore them; this reclaims space.
    pub fn purge_expired(&self) -> Result<usize> {
        Ok(self.conn().execute(
            "DELETE FROM kv WHERE expires_at IS NOT NULL AND expires_at <= ?1",
            params![now()],
        )?)
    }

    /// Reclaim at most `limit` expired rows, oldest first, using `kv_expires`.
    /// A single bounded transaction leaves room for concurrent service work.
    pub fn purge_expired_batch(&self, limit: usize) -> Result<usize> {
        Ok(self.conn().execute(
            "DELETE FROM kv WHERE rowid IN (
                 SELECT rowid FROM kv WHERE expires_at <= ?1 ORDER BY expires_at LIMIT ?2
             )",
            params![now(), i64::try_from(limit).unwrap_or(i64::MAX)],
        )?)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn fields(pairs: &[(&str, &str)]) -> Fields {
        pairs
            .iter()
            .map(|(k, v)| ((*k).to_owned(), (*v).to_owned()))
            .collect()
    }

    #[test]
    fn hashes_merge_and_count() {
        let store = Store::open_in_memory().unwrap();
        store
            .hash_set("meta:tool_metrics:recall", &fields(&[("call_count", "2")]))
            .unwrap();
        assert_eq!(
            store
                .hash_incr("meta:tool_metrics:recall", "call_count", 3)
                .unwrap(),
            5
        );
        assert_eq!(
            store
                .hash_incr("meta:tool_metrics:recall", "error_count", 1)
                .unwrap(),
            1
        );
        store
            .hash_set(
                "meta:tool_metrics:recall",
                &fields(&[("last_called_at", "9")]),
            )
            .unwrap();
        let all = store
            .hash_get_all("meta:tool_metrics:recall")
            .unwrap()
            .unwrap();
        assert_eq!(
            all,
            fields(&[
                ("call_count", "5"),
                ("error_count", "1"),
                ("last_called_at", "9")
            ])
        );
    }

    #[test]
    fn incrementing_text_is_an_error() {
        let store = Store::open_in_memory().unwrap();
        store.hash_set("meta:x", &fields(&[("n", "many")])).unwrap();
        assert!(matches!(
            store.hash_incr("meta:x", "n", 1),
            Err(StoreError::NotAnInteger { .. })
        ));
    }

    #[test]
    fn sets_are_unique_and_sorted() {
        let store = Store::open_in_memory().unwrap();
        let members = |m: &[&str]| m.iter().map(|s| (*s).to_owned()).collect::<Vec<_>>();
        assert_eq!(
            store
                .set_add("topics:suppressed", &members(&["b", "a", "b"]))
                .unwrap(),
            2
        );
        assert_eq!(
            store
                .set_add("topics:suppressed", &members(&["a", "c"]))
                .unwrap(),
            1
        );
        assert_eq!(
            store.set_members("topics:suppressed").unwrap(),
            ["a", "b", "c"]
        );
        assert_eq!(
            store
                .set_remove("topics:suppressed", &members(&["a", "zz"]))
                .unwrap(),
            1
        );
        assert_eq!(store.set_members("topics:suppressed").unwrap(), ["b", "c"]);
    }

    #[test]
    fn strings_expire() {
        let store = Store::open_in_memory().unwrap();
        store
            .string_set("meta:dashboard_stats", "{}", Some(Duration::from_mins(1)))
            .unwrap();
        assert_eq!(
            store.string_get("meta:dashboard_stats").unwrap().as_deref(),
            Some("{}")
        );
        store
            .string_set("meta:gone", "x", Some(Duration::from_millis(1)))
            .unwrap();
        std::thread::sleep(Duration::from_millis(20));
        assert_eq!(store.string_get("meta:gone").unwrap(), None);
        assert!(
            !store
                .scan_prefix("meta:")
                .unwrap()
                .contains(&"meta:gone".to_owned())
        );
    }

    #[test]
    fn a_sweep_physically_deletes_only_its_batch_of_expired_rows() {
        let store = Store::open_in_memory().unwrap();
        for key in ["meta:a", "meta:b", "meta:c"] {
            store
                .string_set(key, "expired", Some(Duration::ZERO))
                .unwrap();
        }
        store
            .string_set("meta:live", "x", Some(Duration::from_hours(1)))
            .unwrap();
        store.string_set("meta:permanent", "x", None).unwrap();
        let physical = || {
            store
                .conn()
                .query_row("SELECT count(*) FROM kv", [], |r| r.get::<_, i64>(0))
                .unwrap()
        };
        assert_eq!(physical(), 5);
        assert_eq!(store.purge_expired_batch(2).unwrap(), 2);
        assert_eq!(physical(), 3);
        assert_eq!(store.purge_expired_batch(2).unwrap(), 1);
        assert_eq!(store.purge_expired_batch(2).unwrap(), 0);
        assert_eq!(
            store.scan_prefix("meta:").unwrap(),
            ["meta:live", "meta:permanent"]
        );
    }

    #[test]
    fn concurrent_briefings_claim_once_and_preserve_the_next_interval() {
        let path =
            std::env::temp_dir().join(format!("omnimem-claim-{}.db", ulid::Ulid::generate()));
        let first = Store::open(&path).unwrap();
        let second = Store::open(&path).unwrap();
        let start = std::sync::Barrier::new(2);
        let run = |store: &Store| {
            start.wait();
            store.claim_maintenance("a", 1).unwrap()
        };
        let claim = std::thread::scope(|scope| {
            let other = scope.spawn(|| run(&second));
            let a = run(&first);
            let b = other.join().unwrap();
            assert_ne!(a.is_some(), b.is_some());
            a.or(b).unwrap()
        });
        assert!(second.claim_maintenance("b", 1).unwrap().is_some());
        first.finish_maintenance("a", &claim, "1", "{}").unwrap();
        assert_eq!(
            first.hash_get_all("meta:maintenance:a").unwrap().unwrap()["briefing_count"],
            "1"
        );
        let expired = second.claim_maintenance("a", 2).unwrap().unwrap();
        second
            .expire("meta:maintenance_claim:a", Duration::ZERO)
            .unwrap();
        let successor = first.claim_maintenance("a", 1).unwrap().unwrap();
        second.finish_maintenance("a", &expired, "2", "{}").unwrap();
        assert_eq!(
            first.hash_get_all("meta:maintenance:a").unwrap().unwrap()["last_maintenance_at"],
            "1"
        );
        assert!(first.claim_maintenance("a", 1).unwrap().is_none());
        first
            .finish_maintenance("a", &successor, "3", "{}")
            .unwrap();
        assert_eq!(
            second.hash_get_all("meta:maintenance:a").unwrap().unwrap()["last_maintenance_at"],
            "3"
        );
        drop((first, second));
        std::fs::remove_file(path).unwrap();
    }

    #[test]
    fn batched_hash_reads_match_single_reads() {
        let store = Store::open_in_memory().unwrap();
        store
            .hash_set("log:recall:1", &fields(&[("query", "alpha")]))
            .unwrap();
        store
            .hash_set("log:recall:2", &fields(&[("query", "beta"), ("n", "2")]))
            .unwrap();
        store
            .string_set("meta:short", "x", Some(Duration::from_millis(1)))
            .unwrap();
        store.hash_set("meta:gone", &fields(&[("a", "1")])).unwrap();
        store.expire("meta:gone", Duration::from_millis(1)).unwrap();
        std::thread::sleep(Duration::from_millis(20));
        let keys = vec![
            "log:recall:2".to_owned(),
            "meta:missing".to_owned(),
            "meta:gone".to_owned(),
            "log:recall:1".to_owned(),
        ];
        let batched = store.get_multi(&keys).unwrap();
        let single: Vec<Option<Fields>> = keys
            .iter()
            .map(|k| store.hash_get_all(k).unwrap())
            .collect();
        assert_eq!(batched, single);
        assert_eq!(
            batched,
            vec![
                Some(fields(&[("query", "beta"), ("n", "2")])),
                None,
                None,
                Some(fields(&[("query", "alpha")])),
            ]
        );
        assert_eq!(
            store.get_fields_multi(&keys, &["n"]).unwrap(),
            vec![Some(fields(&[("n", "2")])), None, None, None]
        );
        assert!(
            !store
                .scan_prefix("meta:gone")
                .unwrap()
                .iter()
                .any(|k| k == "meta:gone"),
            "an expired entry read in a batch is deleted on sight"
        );
        store.string_set("meta:s", "x", None).unwrap();
        assert!(matches!(
            store.get_multi(&["meta:s".to_owned()]),
            Err(StoreError::WrongType { .. })
        ));
    }

    #[test]
    fn wrong_types_are_refused() {
        let store = Store::open_in_memory().unwrap();
        store.string_set("meta:s", "x", None).unwrap();
        assert!(matches!(
            store.hash_get_all("meta:s"),
            Err(StoreError::WrongType { .. })
        ));
        assert!(matches!(
            store.set_members("meta:s"),
            Err(StoreError::WrongType { .. })
        ));
    }

    #[test]
    fn unknown_prefixes_are_refused() {
        let store = Store::open_in_memory().unwrap();
        assert!(matches!(
            store.string_set("secret:x", "y", None),
            Err(StoreError::InvalidKey(_))
        ));
    }
}
