//! Classifying memories and cascading to their derived facts
//! (`memory/lineage.py`, `tools/licence.py`, `tools/provenance.py`).

use std::collections::{BTreeSet, HashSet};

use omnimem_core::Namespace;
use omnimem_store::{Fields, MemoryFilter, Op, op as audit_op};
use serde_json::{Map, Value, json};
use tracing::info;

use crate::classification::{
    is_classifiable_key, resolve_licence, resolve_provenance, validate_licence_note,
};
use crate::pyfmt::compact;
use crate::{Engine, EngineError, Result};

const MAX_KEYS_PER_CALL: usize = 200;

pub(crate) struct Stamped {
    pub classified: Vec<String>,
    pub cascaded: Vec<String>,
    pub not_found: Vec<String>,
}

/// (valid, skipped) or a ready-to-return error object.
fn partition_keys(
    keys: &[String],
    field: &str,
) -> std::result::Result<(Vec<String>, Vec<String>), Value> {
    if keys.is_empty() {
        return Err(json!({"error": "keys is required"}));
    }
    if keys.len() > MAX_KEYS_PER_CALL {
        return Err(
            json!({"error": format!("Too many keys ({}); max {MAX_KEYS_PER_CALL} per call", keys.len())}),
        );
    }
    let skills: Vec<&String> = keys
        .iter()
        .filter(|k| k.starts_with("mem:skill:"))
        .collect();
    if !skills.is_empty() {
        return Err(json!({
            "error": format!("Compiled skills carry no {field} — classify the source memories in the skill's manifest instead"),
            "skill_keys": skills,
        }));
    }
    let (valid, skipped): (Vec<String>, Vec<String>) =
        keys.iter().cloned().partition(|k| is_classifiable_key(k));
    if valid.is_empty() {
        return Err(json!({
            "error": "No valid memory keys given (mem:episodic:, mem:project:, mem:knowledge: or mem:preference:)",
        }));
    }
    Ok((valid, skipped))
}

impl Engine {
    /// The source's facts with the fields a cascade needs. Check the link
    /// on the projected row too, in case another process has changed it
    /// since the index lookup.
    pub(crate) fn derived_facts(
        &self,
        source: &str,
        fields: &[&str],
    ) -> Result<Vec<(String, Fields)>> {
        let keys = self.store.derived_keys(&[source])?;
        let mut projection = vec!["enriched_from", "source_doc_id"];
        projection.extend_from_slice(fields);
        let rows = self.store.get_fields_multi(&keys, &projection)?;
        Ok(keys
            .into_iter()
            .zip(rows)
            .filter_map(|(key, row)| {
                let row = row?;
                let linked = ["enriched_from", "source_doc_id"]
                    .iter()
                    .any(|field| row.get(*field).is_some_and(|v| v == source));
                (key != source && linked).then_some((key, row))
            })
            .collect())
    }

    /// Write `fields` onto `keys`, their document siblings and every fact
    /// derived from them. Never touches `updated_at`.
    pub(crate) fn stamp_lineage(&self, keys: &[String], fields: &Fields) -> Result<Stamped> {
        let rows = self
            .store
            .get_fields_multi(keys, &["created_at", "state", "doc_id"])?;
        let mut found: Vec<String> = Vec::new();
        let mut not_found = Vec::new();
        // Preserve the first-seen namespace order in the tool's reply.
        let mut documents: Vec<(&str, BTreeSet<&str>)> = Vec::new();
        for (key, row) in keys.iter().zip(&rows) {
            match row {
                Some(r) => {
                    found.push(key.clone());
                    if let Some(doc) = r.get("doc_id").filter(|d| !d.is_empty()) {
                        let ns = key.split(':').nth(1).unwrap_or("");
                        if let Some((_, ids)) = documents.iter_mut().find(|(name, _)| *name == ns) {
                            ids.insert(doc);
                        } else {
                            documents.push((ns, BTreeSet::from([doc.as_str()])));
                        }
                    }
                }
                None => not_found.push(key.clone()),
            }
        }
        if found.is_empty() {
            return Ok(Stamped {
                classified: Vec::new(),
                cascaded: Vec::new(),
                not_found,
            });
        }
        let requested: HashSet<_> = keys.iter().map(String::as_str).collect();
        for (ns, ids) in &documents {
            let ids: Vec<_> = ids.iter().copied().collect();
            found.extend(
                self.store
                    .document_keys(ns, &ids)?
                    .into_iter()
                    .filter(|key| !requested.contains(key.as_str())),
            );
        }
        let cascaded: Vec<_> = if found.iter().any(|k| !k.starts_with("mem:knowledge:")) {
            let mut sources: BTreeSet<&str> = found.iter().map(String::as_str).collect();
            sources.extend(documents.into_iter().flat_map(|(_, ids)| ids));
            self.store
                .derived_keys(&sources.iter().copied().collect::<Vec<_>>())?
                .into_iter()
                .filter(|key| !sources.contains(key.as_str()))
                .collect()
        } else {
            Vec::new()
        };
        let all: Vec<String> = found.iter().chain(&cascaded).cloned().collect();
        let action = if fields.contains_key("licence") {
            "set_licence"
        } else {
            "set_provenance"
        };
        let _audit = audit_op(Op::new(action));
        self.store.set_fields_multi(&all, fields)?;
        Ok(Stamped {
            classified: found,
            cascaded,
            not_found,
        })
    }

    pub fn set_licence(
        &self,
        licence: &str,
        keys: Option<&[String]>,
        feed_name: Option<&str>,
        note: Option<&str>,
    ) -> Result<Value> {
        let keys = keys.filter(|k| !k.is_empty());
        let feed_name = feed_name.filter(|f| !f.is_empty());
        if keys.is_some() == feed_name.is_some() {
            return Ok(json!({"error": "Give either keys or feed_name, not both and not neither"}));
        }
        let (class, derived) = match resolve_licence(licence) {
            Ok(r) => r,
            Err(e) => return Ok(json!({"error": e.to_string()})),
        };
        let note = match validate_licence_note(note) {
            Ok(n) => n.or_else(|| derived.map(str::to_owned)),
            Err(EngineError::Invalid(e)) => return Ok(json!({"error": e})),
            Err(e) => return Err(e),
        };
        let fields = Fields::from([
            ("licence".to_owned(), class.to_owned()),
            ("licence_note".to_owned(), note.clone().unwrap_or_default()),
        ]);

        if let Some(feed) = feed_name {
            let filter = MemoryFilter {
                feed_names: vec![feed.to_owned()],
                ..MemoryFilter::default()
            };
            let targets: Vec<_> = self
                .store
                .list_memories(Namespace::Knowledge, &filter, &["feed_name"])?
                .into_iter()
                .map(|(key, _)| key)
                .collect();
            if targets.is_empty() {
                return Ok(
                    json!({"error": format!("No knowledge articles found for feed '{feed}'")}),
                );
            }
            let outcome = self.stamp_lineage(&targets, &fields)?;
            info!(
                feed,
                count = outcome.classified.len(),
                class,
                "classified feed articles"
            );
            let mut m = Map::new();
            m.insert("feed_name".into(), feed.into());
            m.insert("licence".into(), class.into());
            m.insert("licence_note".into(), note.map_or(Value::Null, Value::from));
            m.insert("classified".into(), outcome.classified.len().into());
            m.insert(
                "note".into(),
                "Existing articles only. Set `licence:` on this feed in feeds.yml or the web UI feed editor so future articles arrive classified.".into(),
            );
            return Ok(compact(m));
        }

        let (valid, skipped) = match partition_keys(keys.unwrap_or_default(), "licence") {
            Ok(p) => p,
            Err(e) => return Ok(e),
        };
        let outcome = self.stamp_lineage(&valid, &fields)?;
        let mut m = Map::new();
        m.insert("licence".into(), class.into());
        m.insert("licence_note".into(), note.map_or(Value::Null, Value::from));
        m.insert("classified".into(), outcome.classified.len().into());
        m.insert("keys".into(), json!(outcome.classified));
        m.insert("cascaded_facts".into(), json!(outcome.cascaded));
        m.insert("not_found".into(), json!(outcome.not_found));
        m.insert("skipped".into(), json!(skipped));
        Ok(compact(m))
    }

    pub fn set_provenance(&self, provenance: &str, keys: &[String]) -> Result<Value> {
        let class = match resolve_provenance(provenance) {
            Ok(c) => c,
            Err(e) => return Ok(json!({"error": e.to_string()})),
        };
        let (valid, skipped) = match partition_keys(keys, "provenance") {
            Ok(p) => p,
            Err(e) => return Ok(e),
        };
        let fields = Fields::from([("provenance".to_owned(), class.to_owned())]);
        let outcome = self.stamp_lineage(&valid, &fields)?;
        let mut m = Map::new();
        m.insert("provenance".into(), class.into());
        m.insert("classified".into(), outcome.classified.len().into());
        m.insert("keys".into(), json!(outcome.classified));
        m.insert("cascaded_facts".into(), json!(outcome.cascaded));
        m.insert("not_found".into(), json!(outcome.not_found));
        m.insert("skipped".into(), json!(skipped));
        Ok(compact(m))
    }
}
