//! A digest issue and its completion count are committed together.

use rusqlite::TransactionBehavior;

use crate::store::{
    existing_keys, load_fields, memory_namespace, merge_audited_into, write_vector,
};
use crate::{Fields, Result, Store, StoreError};

/// Stored only on the first item. Older readers could leave that item on
/// its own after a failure, so its existence alone proves nothing.
pub const RSS_DIGEST_COUNT: &str = "rss_digest_count";

/// On the first surviving item of an older issue that cannot safely be
/// completed. Kept with the item across backups, gone if the item is forgotten.
pub const RSS_DIGEST_REVIEW: &str = "rss_digest_review";

pub enum DigestWrite {
    Complete { added: usize },
    NeedsReview(String),
}

impl Store {
    /// `keys` names every possible slot for the issue, including those past
    /// the new extraction. Never erase or replace a pre-existing item: an
    /// earlier extraction may differ and a person may have promoted or
    /// reclassified it.
    pub fn complete_rss_digest(
        &self,
        keys: &[String],
        items: Vec<(Fields, &[f32])>,
    ) -> Result<DigestWrite> {
        if items.is_empty() || items.len() > keys.len() {
            return Err(StoreError::RssDigest("invalid item count".into()));
        }
        let mut conn = self.conn();
        // Another process may have completed the issue while we were
        // extracting or embedding it. Check under the same writer lock.
        let tx = conn.transaction_with_behavior(TransactionBehavior::Immediate)?;
        let existing = existing_keys(&tx, keys)?;
        let mut stored = Vec::with_capacity(keys.len());
        for key in keys {
            stored.push(if existing.contains(key) {
                load_fields(&tx, key)?
            } else {
                None
            });
        }
        if let Some(reason) = stored
            .iter()
            .flatten()
            .find_map(|f| f.get(RSS_DIGEST_REVIEW))
        {
            return Ok(DigestWrite::NeedsReview(reason.clone()));
        }
        let count = stored[0]
            .as_ref()
            .and_then(|f| f.get(RSS_DIGEST_COUNT))
            .and_then(|n| n.parse::<usize>().ok())
            .filter(|&n| (1..=keys.len()).contains(&n));
        if count.is_some_and(|n| keys[..n].iter().all(|k| existing.contains(k))) {
            return Ok(DigestWrite::Complete { added: 0 });
        }

        let mut audit = self.recorder();
        let has_gaps = stored[..items.len()].iter().any(Option::is_none);
        let conflict = if count.is_some_and(|n| n > items.len())
            || stored[items.len()..].iter().any(Option::is_some)
        {
            Some("the new extraction ends before the stored issue".to_owned())
        } else {
            stored
                .iter()
                .zip(&items)
                .enumerate()
                .find_map(|(i, (old, (new, _)))| {
                    let old = old.as_ref()?;
                    // With no gap there is nothing to merge. An equally long
                    // extraction can paraphrase every title without affecting
                    // the decision to retain the issue exactly as it was.
                    (old.get("source_url") != new.get("source_url")
                        || (has_gaps && old.get("title") != new.get("title")))
                    .then(|| format!("new extraction differs from stored item {}", keys[i]))
                })
        };
        if let Some(reason) = conflict {
            let i = stored
                .iter()
                .position(Option::is_some)
                .expect("conflict with a stored item");
            let key = &keys[i];
            let reason = format!("{reason}; original items retained (review on {key})");
            let fields = Fields::from([(RSS_DIGEST_REVIEW.into(), reason.clone())]);
            merge_audited_into(
                &tx,
                &mut audit,
                key,
                memory_namespace(key)?,
                stored[i].take(),
                &fields,
                self.origin_id(),
            )?;
            audit.finish(&tx)?;
            tx.commit()?;
            return Ok(DigestWrite::NeedsReview(reason));
        }

        let mut inserted = Vec::new();
        let size = items.len().to_string();
        let previous = crate::store::vector_generation(&tx)?;
        for (i, (mut fields, vector)) in items.into_iter().enumerate() {
            let key = &keys[i];
            let namespace = memory_namespace(key)?;
            let old = stored[i].take();
            if let Some(row) = &old {
                if i != 0 || row.get(RSS_DIGEST_COUNT) == Some(&size) {
                    continue;
                }
                fields.clear(); // Only add the count to a pre-existing item.
            }
            if i == 0 {
                fields.insert(RSS_DIGEST_COUNT.to_owned(), size.clone());
            }
            let is_new = old.is_none();
            merge_audited_into(
                &tx,
                &mut audit,
                key,
                namespace,
                old,
                &fields,
                self.origin_id(),
            )?;
            if is_new {
                self.check_dim(vector)?;
                write_vector(&tx, key, vector)?;
                inserted.push((namespace, key, vector));
            }
        }
        audit.finish(&tx)?;
        let added = inserted.len();
        self.commit_vectors(tx, previous, |index| {
            for (namespace, key, vector) in inserted {
                index.insert(namespace, key, vector);
            }
        })?;
        Ok(DigestWrite::Complete { added })
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{AuditLevel, AuditQuery};
    use omnimem_core::Namespace;

    #[test]
    fn a_late_write_failure_rolls_back_the_rows_vectors_count_and_audit() {
        let store = Store::open_in_memory_with_dim(2).unwrap();
        store.set_audit_level(AuditLevel::Writes);
        let keys = ["mem:knowledge:item0".into(), "mem:knowledge:item1".into()];
        let ok: &[f32] = &[1.0, 0.0];
        let short: &[f32] = &[0.0];
        let items = vec![(Fields::new(), ok), (Fields::new(), short)];
        assert!(matches!(
            store.complete_rss_digest(&keys, items),
            Err(StoreError::DimensionMismatch { .. })
        ));
        assert!(store.existing_keys(&keys).unwrap().is_empty());
        assert_eq!(store.vector_count(Namespace::Knowledge), 0);
        assert!(
            store
                .audit_entries(&AuditQuery::default())
                .unwrap()
                .is_empty()
        );
        let items = vec![(Fields::new(), ok), (Fields::new(), ok)];
        assert!(matches!(
            store.complete_rss_digest(&keys, items),
            Ok(DigestWrite::Complete { added: 2 })
        ));
        assert_eq!(store.get(&keys[0]).unwrap().unwrap()[RSS_DIGEST_COUNT], "2");
        assert_eq!(store.vector_count(Namespace::Knowledge), 2);
    }
}
