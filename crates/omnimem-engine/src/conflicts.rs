//! What telepathy leaves for a person (`docs/telepathy-spec.md`, "Merge
//! rules"): two machines that changed a memory's trust, accepted a skill or
//! resolved a contradiction without seeing each other. Nothing is chosen
//! for them. The panel lists these beside the pending skills and
//! contradictions, each side labelled with the machine that said it, and
//! `omnimem telepathy status` counts them.
//!
//! Settling one is a person's act: the panel or the CLI calls
//! [`Engine::settle_conflict`], never an MCP tool. What it writes is
//! audited, and travels as an ordinary change made after every side, so it
//! settles the conflict on every machine.

use omnimem_store::{AuditLevel, Conflict, ConflictKind, Fields, Op, op as audit_op};
use serde_json::{Map, Value, json};

use crate::error::invalid;
use crate::pyfmt::take_chars;
use crate::resolution::{ResolveRequest, Retire};
use crate::{Engine, Result};

/// The label a side's machine is shown with.
fn label_of(
    machine: &str,
    me: Option<&str>,
    labels: &std::collections::BTreeMap<String, String>,
) -> String {
    if machine.is_empty() {
        "a machine, before telepathy".to_owned()
    } else if Some(machine) == me {
        "this machine".to_owned()
    } else {
        labels
            .get(machine)
            .cloned()
            .unwrap_or_else(|| machine.to_owned())
    }
}

impl Engine {
    /// Every conflict telepathy left for a person, with each side labelled
    /// by the machine that said it and enough of each memory to decide on.
    pub fn telepathy_conflicts(&self) -> Result<Vec<Value>> {
        let labels = self.store.telepathy_labels()?;
        let me = self.store.telepathy_origin()?;
        let content = |key: &str| -> Result<String> {
            Ok(self
                .store
                .get(key)?
                .and_then(|r| r.get("content").cloned())
                .map(|c| take_chars(&c, crate::PAIR_PREVIEW_CHARS))
                .unwrap_or_default())
        };
        let mut out = Vec::new();
        for conflict in self.store.telepathy_conflicts()? {
            let mut sides = Vec::new();
            for (index, side) in conflict.sides.iter().enumerate() {
                let mut entry = Map::new();
                entry.insert("index".into(), index.into());
                entry.insert("machine".into(), side.machine.clone().into());
                entry.insert(
                    "label".into(),
                    label_of(&side.machine, me.as_deref(), &labels).into(),
                );
                entry.insert("person".into(), side.person.into());
                entry.insert("current".into(), side.current.into());
                match conflict.kind {
                    ConflictKind::Trust => {
                        entry.insert("trust".into(), side.value["trust"].clone());
                    }
                    ConflictKind::Skill => {
                        for name in ["body", "description", "domain", "compiled_at"] {
                            entry.insert(name.into(), side.value[name].clone());
                        }
                    }
                    ConflictKind::Resolution => {
                        for name in ["outcome", "winner", "reason", "resolved_by", "resolved_at"] {
                            entry.insert(name.into(), side.value[name].clone());
                        }
                    }
                }
                sides.push(Value::Object(entry));
            }
            let mut entry = Map::new();
            entry.insert("kind".into(), conflict.kind.as_str().into());
            entry.insert("key".into(), conflict.key.clone().into());
            entry.insert("content".into(), content(&conflict.key)?.into());
            if let Some(other) = &conflict.other {
                entry.insert("other".into(), other.clone().into());
                entry.insert("content_other".into(), content(other)?.into());
            }
            entry.insert("sides".into(), Value::Array(sides));
            out.push(Value::Object(entry));
        }
        Ok(out)
    }

    /// The conflict of `kind` on `key` (and `other`, for a pair), as it
    /// stands now.
    fn conflict(&self, kind: ConflictKind, key: &str, other: Option<&str>) -> Result<Conflict> {
        let pair = |c: &Conflict| match (other, c.other.as_deref()) {
            (None, None) => c.key == key,
            (Some(o), Some(theirs)) => {
                (c.key == key && theirs == o) || (c.key == o && theirs == key)
            }
            _ => false,
        };
        self.store
            .telepathy_conflicts()?
            .into_iter()
            .find(|c| c.kind == kind && pair(c))
            .ok_or_else(|| {
                invalid(format!(
                    "No {} conflict waits for {key}: it may have been settled on another machine.",
                    kind.as_str()
                ))
            })
    }

    /// A person settles a conflict telepathy left, taking side `side` of it
    /// (its index in [`Engine::telepathy_conflicts`]). The panel and the CLI
    /// call this; no MCP tool does. `by` is who decided (`panel`, `cli`).
    pub fn settle_conflict(
        &self,
        kind: &str,
        key: &str,
        other: Option<&str>,
        side: usize,
        reason: Option<&str>,
        by: &str,
    ) -> Result<Value> {
        let kind = ConflictKind::parse(kind)
            .ok_or_else(|| invalid("kind must be trust, skill or resolution"))?;
        let conflict = self.conflict(kind, key, other)?;
        let chosen = conflict
            .sides
            .get(side)
            .ok_or_else(|| invalid("That side isn't one of the conflict's."))?
            .clone();
        match kind {
            ConflictKind::Trust => self.settle_trust_conflict(key, &chosen, reason),
            ConflictKind::Skill => self.settle_skill_conflict(key, &chosen),
            ConflictKind::Resolution => {
                self.settle_resolution_conflict(&conflict, &chosen, side, reason, by)
            }
        }
    }

    /// Write the skill body a person chose, as a change after every side.
    fn settle_skill_conflict(
        &self,
        key: &str,
        chosen: &omnimem_store::ConflictSide,
    ) -> Result<Value> {
        let fields: Fields = chosen
            .value
            .as_object()
            .map(|m| {
                m.iter()
                    .filter_map(|(k, v)| v.as_str().map(|s| (k.clone(), s.to_owned())))
                    .collect()
            })
            .unwrap_or_default();
        if fields.get("body").is_none_or(String::is_empty) {
            return Err(invalid("That side holds no skill body."));
        }
        let text = |name: &str| fields.get(name).cloned().unwrap_or_default();
        let vector = self.embed(&omnimem_store::discovery_text(
            &text("name"),
            &text("description"),
            &text("domain"),
        ))?;
        {
            let _audit = audit_op(
                Op::new("skill_write")
                    .at(AuditLevel::Lifecycle)
                    .detail(json!({"chosen": chosen.machine}))
                    .person()
                    .settles(),
            );
            self.store.upsert(key, &fields, Some(&vector))?;
        }
        Ok(json!({"status": "settled", "kind": "skill", "key": key, "chosen": chosen.machine}))
    }

    /// Resolve the pair as the side a person chose. The resolution replaces
    /// every side, and the ends of validity the sides not chosen wrote are
    /// taken back first, as reopening one would.
    fn settle_resolution_conflict(
        &self,
        conflict: &Conflict,
        chosen: &omnimem_store::ConflictSide,
        index: usize,
        reason: Option<&str>,
        by: &str,
    ) -> Result<Value> {
        let other = conflict.other.as_deref().unwrap_or_default();
        let text = |v: &Value, name: &str| v.get(name).and_then(Value::as_str).map(str::to_owned);
        let outcome = text(&chosen.value, "outcome").unwrap_or_default();
        let request = ResolveRequest::new(
            &conflict.key,
            other,
            &outcome,
            text(&chosen.value, "winner").as_deref(),
            reason.or(text(&chosen.value, "reason").as_deref()),
            Retire::No,
        )?;
        self.review_resolution(&request)?;
        // Take back what each side not chosen did to the pair: the trust it
        // settled and the end of validity it wrote, as reopening it would.
        let now = crate::pyfmt::now_str();
        let mut writes: Vec<(String, Fields)> = Vec::new();
        for (i, side) in conflict.sides.iter().enumerate() {
            if i == index {
                continue;
            }
            let winner = text(&side.value, "winner");
            let closed = text(&side.value, "closed_valid_to");
            for (key, counterpart) in [
                (conflict.key.as_str(), other),
                (other, conflict.key.as_str()),
            ] {
                let Some(row) = self.store.get(key)?.filter(|r| !r.is_empty()) else {
                    continue;
                };
                let mut updates = Fields::new();
                match text(&side.value, "outcome").as_deref() {
                    Some("supersedes") if winner.as_deref() == Some(counterpart) => {
                        crate::trust::unsupersede(&row, counterpart, &mut updates);
                        if closed.is_some() && row.get(crate::validity::VALID_TO) == closed.as_ref()
                        {
                            updates.insert(crate::validity::VALID_TO.to_owned(), String::new());
                            updates.insert(
                                crate::validity::VALID_TO_RECORDED.to_owned(),
                                String::new(),
                            );
                        }
                    }
                    Some("both_wrong") => crate::trust::unreject(&row, &mut updates),
                    _ => {}
                }
                if updates.is_empty() {
                    continue;
                }
                crate::validity::follow_trust(&row, &mut updates, &now);
                writes.push((key.to_owned(), updates));
            }
        }
        if !writes.is_empty() {
            let _audit = audit_op(
                Op::new("contradiction_resolve")
                    .at(AuditLevel::Lifecycle)
                    .detail(json!({"key_a": conflict.key, "key_b": other, "outcome": "reopened"}))
                    .person(),
            );
            self.store.set_fields_each(&writes)?;
        }
        self.resolve_contradiction(&request, by)
    }
}
