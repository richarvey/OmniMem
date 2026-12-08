//! Telepathy's phase 3: the parts of a memory that two machines can change
//! without seeing each other and that latest-change-wins would get wrong
//! (`docs/telepathy-spec.md`, "Merge rules").
//!
//! - **Registers**: a memory's trust, and an accepted skill. Each change
//!   carries a version vector (the clock of the latest change from every
//!   machine it had seen), so a change made after seeing another is told
//!   from one made without seeing it. Merging keeps every change no other
//!   change has seen (a multi-value register): one side is agreement, more
//!   than one is a conflict for a person to settle in the panel.
//! - **Lists that are only added to**: a memory's contradiction links and
//!   its abandoned approaches. Merging is a union, de-duplicated, in an
//!   order every machine works out the same.
//! - **A resolution** on a link: one whose history holds the other was made
//!   after seeing it and replaces it; two made without seeing each other are
//!   both kept on the link (`concurrent`), and a person picks.
//!
//! Every function here is a pure merge of what two sides hold, the same
//! whichever side runs it and in whatever order records arrive, so every
//! machine ends with the same answer.

use std::collections::{BTreeMap, BTreeSet};

use omnimem_core::pyjson::py_json;
use rusqlite::{Connection, OptionalExtension, params};
use serde_json::{Map, Value};

use crate::store::Fields;
use crate::telepathy::{Hlc, is_node};
use crate::{Result, StoreError};

/// The register of a memory's trust: these three fields move together.
pub const TRUST: &str = "trust";
/// The register of an accepted skill: every field of it that travels.
pub const SKILL: &str = "skill";

/// The fields a memory's trust register holds. They travel in it, never as
/// fields of their own, since latest-change-wins can't tell two people's
/// calls made apart from one made after the other.
pub const TRUST_FIELDS: [&str; 3] = ["trust", "trust_prior", "retired_at"];

/// The fields that are only ever added to, merged as a union.
pub const UNION_FIELDS: [&str; 2] = ["abandoned_approaches", "contradictions"];

/// A project's state as each machine last wrote it (phase 4): a JSON object
/// from instance id to that machine's entry, which only that machine writes.
/// Merged entry by entry, the later clock winning ([`merge_per_machine`]),
/// so `update_project_state` on two machines keeps both.
pub const MACHINE_STATES: &str = "machine_states";

/// At most this many sides to a register, and machines to a vector: a group
/// holds five machines, so anything past this isn't from one.
const MAX_SIDES: usize = 16;
const MAX_VECTOR: usize = 64;
const MAX_SIDE_BYTES: usize = 512 * 1024;

/// One change to a register: what it set, and the latest change from each
/// machine that it had seen (its own included).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Side {
    pub value: Fields,
    /// Instance id to the clock of its latest change this side had seen.
    pub vv: BTreeMap<String, String>,
    /// The machine that made this change.
    pub machine: String,
    /// When it made it: `vv[machine]`.
    pub at: String,
    /// A person made it (a click in the panel, a command, an approval).
    pub person: bool,
}

impl Side {
    pub fn to_value(&self) -> Value {
        let mut out = Map::new();
        out.insert(
            "value".into(),
            Value::Object(
                self.value
                    .iter()
                    .map(|(k, v)| (k.clone(), Value::String(v.clone())))
                    .collect(),
            ),
        );
        out.insert(
            "vv".into(),
            Value::Object(
                self.vv
                    .iter()
                    .map(|(k, v)| (k.clone(), Value::String(v.clone())))
                    .collect(),
            ),
        );
        out.insert("machine".into(), self.machine.clone().into());
        out.insert("at".into(), self.at.clone().into());
        out.insert("person".into(), self.person.into());
        Value::Object(out)
    }

    /// A side read from a record or the table, checked as a restore checks
    /// a row.
    pub fn from_value(value: &Value) -> std::result::Result<Self, String> {
        let object = value
            .as_object()
            .ok_or("a register's side isn't an object")?;
        let strings = |name: &str| -> std::result::Result<BTreeMap<String, String>, String> {
            let map = object
                .get(name)
                .and_then(Value::as_object)
                .ok_or_else(|| format!("a register's side has no {name}"))?;
            map.iter()
                .map(|(k, v)| {
                    v.as_str()
                        .map(|s| (k.clone(), s.to_owned()))
                        .ok_or_else(|| format!("a register's {name} holds something not text"))
                })
                .collect()
        };
        let value = strings("value")?;
        if value.len() > 256
            || value.values().map(String::len).sum::<usize>() > MAX_SIDE_BYTES
            || !value.keys().all(|k| crate::telepathy::is_field_name(k))
        {
            return Err("a register's side holds more than one can".into());
        }
        let vv = strings("vv")?;
        if vv.is_empty() || vv.len() > MAX_VECTOR {
            return Err("a register's side has no clocks, or too many".into());
        }
        for (node, hlc) in &vv {
            let parsed = Hlc::parse(hlc).ok_or("a register's clock isn't one")?;
            if !is_node(node) || parsed.node != *node {
                return Err("a register's clock is under another machine's name".into());
            }
        }
        let machine = object
            .get("machine")
            .and_then(Value::as_str)
            .filter(|m| is_node(m))
            .ok_or("a register's side names no machine")?
            .to_owned();
        let at = object
            .get("at")
            .and_then(Value::as_str)
            .ok_or("a register's side has no clock")?
            .to_owned();
        if vv.get(&machine) != Some(&at) {
            return Err("a register's side isn't its machine's latest change".into());
        }
        let person = object
            .get("person")
            .and_then(Value::as_bool)
            .ok_or("a register's side doesn't say whether a person made it")?;
        Ok(Self {
            value,
            vv,
            machine,
            at,
            person,
        })
    }

    /// Whether this side had seen `other`: every clock in `other`'s vector
    /// is at or below this one's for the same machine.
    fn has_seen(&self, other: &Self) -> bool {
        other
            .vv
            .iter()
            .all(|(node, hlc)| self.vv.get(node).is_some_and(|mine| mine >= hlc))
    }
}

pub fn sides_to_value(sides: &[Side]) -> Value {
    Value::Array(sides.iter().map(Side::to_value).collect())
}

pub fn sides_from_value(value: &Value) -> std::result::Result<Vec<Side>, String> {
    let items = value.as_array().ok_or("a register isn't a list")?;
    if items.is_empty() || items.len() > MAX_SIDES {
        return Err("a register has no sides, or too many".into());
    }
    let mut sides = items
        .iter()
        .map(Side::from_value)
        .collect::<std::result::Result<Vec<_>, _>>()?;
    sort_sides(&mut sides);
    Ok(sides)
}

fn sort_sides(sides: &mut [Side]) {
    sides.sort_by(|a, b| (&a.at, &a.machine).cmp(&(&b.at, &b.machine)));
}

/// Merge two registers: every side, less any another side had seen. The
/// same sides whichever order, and whichever machine, merges them.
pub fn merge_sides(a: &[Side], b: &[Side]) -> Vec<Side> {
    let mut all: Vec<Side> = Vec::new();
    for side in a.iter().chain(b) {
        if !all.iter().any(|s| s.vv == side.vv) {
            all.push(side.clone());
        }
    }
    let mut kept: Vec<Side> = all
        .iter()
        .filter(|side| {
            !all.iter()
                .any(|other| other.vv != side.vv && other.has_seen(side))
        })
        .cloned()
        .collect();
    sort_sides(&mut kept);
    kept
}

/// The side a machine writes when it changes a register itself: after every
/// side it holds, at clock `hlc`.
pub fn local_side(
    existing: &[Side],
    value: Fields,
    machine: &str,
    hlc: &str,
    person: bool,
) -> Side {
    let mut vv: BTreeMap<String, String> = BTreeMap::new();
    for side in existing {
        for (node, clock) in &side.vv {
            let slot = vv.entry(node.clone()).or_default();
            if clock > slot {
                slot.clone_from(clock);
            }
        }
    }
    vv.insert(machine.to_owned(), hlc.to_owned());
    Side {
        value,
        vv,
        machine: machine.to_owned(),
        at: hlc.to_owned(),
        person,
    }
}

/// The side every machine treats as current when a register holds more
/// than one: the latest made.
pub fn latest(sides: &[Side]) -> Option<&Side> {
    sides
        .iter()
        .max_by(|a, b| (&a.at, &a.machine).cmp(&(&b.at, &b.machine)))
}

pub(crate) fn register_of(conn: &Connection, key: &str, name: &str) -> Result<Vec<Side>> {
    let raw: Option<String> = conn
        .prepare_cached("SELECT sides FROM telepathy_registers WHERE key = ?1 AND name = ?2")?
        .query_row(params![key, name], |r| r.get(0))
        .optional()?;
    let Some(raw) = raw else {
        return Ok(Vec::new());
    };
    let value: Value = serde_json::from_str(&raw).map_err(|source| StoreError::CorruptRecord {
        key: key.to_owned(),
        source,
    })?;
    sides_from_value(&value).map_err(|why| StoreError::Telepathy(format!("{key}: {why}")))
}

pub(crate) fn save_register(
    conn: &Connection,
    key: &str,
    name: &str,
    sides: &[Side],
) -> Result<()> {
    conn.prepare_cached(
        "INSERT INTO telepathy_registers (key, name, sides) VALUES (?1, ?2, ?3)
         ON CONFLICT (key, name) DO UPDATE SET sides = excluded.sides",
    )?
    .execute(params![key, name, sides_to_value(sides).to_string()])?;
    Ok(())
}

pub(crate) fn registers_of(conn: &Connection, key: &str) -> Result<BTreeMap<String, Vec<Side>>> {
    let mut out = BTreeMap::new();
    for name in [TRUST, SKILL] {
        let sides = register_of(conn, key, name)?;
        if !sides.is_empty() {
            out.insert(name.to_owned(), sides);
        }
    }
    Ok(out)
}

pub(crate) fn drop_registers(conn: &Connection, key: &str) -> Result<()> {
    conn.prepare_cached("DELETE FROM telepathy_registers WHERE key = ?1")?
        .execute([key])?;
    Ok(())
}

/// What a register's sides say of trust, for a memory whose other fields
/// are `row`.
pub fn trust_value(row: &Fields, value: &Fields) -> String {
    let mut fields = row.clone();
    for name in TRUST_FIELDS {
        fields.remove(name);
    }
    fields.extend(value.clone());
    crate::store::trust_of(&fields).to_owned()
}

/// The trust fields a memory holds when its register is `sides`: the
/// latest side's when every side says the same trust, and back in dispute
/// when two say different things.
pub fn effective_trust(row: &Fields, sides: &[Side]) -> (Fields, bool) {
    let trusts: BTreeSet<String> = sides.iter().map(|s| trust_value(row, &s.value)).collect();
    if trusts.len() > 1 {
        let disputed = Fields::from([
            ("trust".to_owned(), "disputed".to_owned()),
            ("trust_prior".to_owned(), String::new()),
            ("retired_at".to_owned(), String::new()),
        ]);
        return (disputed, true);
    }
    (
        latest(sides).map(|s| s.value.clone()).unwrap_or_default(),
        false,
    )
}

/// Whether moving a memory's trust from `now` to `offered` raises it: to
/// `accepted` from anything else, or out of `rejected` at all. What a
/// restore refuses (`backup.rs`), and what an incoming change may do only
/// when a person made it.
pub fn raises_trust(now: &str, offered: &str) -> bool {
    now != offered && (offered == "accepted" || now == "rejected")
}

// -- lists that are only added to -------------------------------------------

/// A JSON value written with every object's keys in order, so two machines
/// that hold the same item spell it the same.
pub fn canonical(value: &Value) -> String {
    sorted(value).to_string()
}

/// `value` with every object's keys in order.
fn sorted(value: &Value) -> Value {
    match value {
        Value::Object(map) => {
            let mut keys: Vec<&String> = map.keys().collect();
            keys.sort();
            Value::Object(
                keys.into_iter()
                    .map(|k| (k.clone(), sorted(&map[k])))
                    .collect(),
            )
        }
        Value::Array(items) => Value::Array(items.iter().map(sorted).collect()),
        other => other.clone(),
    }
}

fn parse_list(raw: Option<&str>) -> Option<Vec<Value>> {
    let raw = raw.filter(|r| !r.trim().is_empty())?;
    serde_json::from_str::<Value>(raw)
        .ok()
        .and_then(|v| v.as_array().cloned())
}

fn link_id(item: &Value) -> String {
    item.get("key")
        .and_then(Value::as_str)
        .map_or_else(|| format!("\u{0}{}", canonical(item)), str::to_owned)
}

/// The union of two stored lists of field `name`, or `None` to keep `local`
/// as it is. Abandoned approaches are the same when they are equal; links
/// are the same when they point at the same memory, and two of them merge
/// ([`merge_link`]).
///
/// The order: `local`'s when the union is what it holds already, the
/// incoming one's when that is the union and `local` held less, and
/// otherwise every item sorted by what identifies it, which every machine
/// works out the same.
pub fn merge_list(name: &str, local: Option<&str>, incoming: Option<&str>) -> Option<String> {
    // Nothing comes off a list, so a field the other side doesn't hold
    // leaves this one as it is.
    let raw_incoming = incoming?;
    let Some(here) = parse_list(local) else {
        // Nothing here, or nothing this can read: take theirs as it is.
        return (local != Some(raw_incoming)).then(|| raw_incoming.to_owned());
    };
    let incoming = parse_list(Some(raw_incoming))?;
    let links = name == "contradictions";
    let id = |item: &Value| {
        if links {
            link_id(item)
        } else {
            canonical(item)
        }
    };
    let index = |items: &[Value]| -> BTreeMap<String, Value> {
        let mut out: BTreeMap<String, Value> = BTreeMap::new();
        for item in items {
            let key = id(item);
            let merged = match out.remove(&key) {
                Some(seen) if links => merge_link(&seen, item),
                Some(seen) => seen,
                None => item.clone(),
            };
            out.insert(key, merged);
        }
        out
    };
    let (mine, theirs) = (index(&here), index(&incoming));
    let mut union = mine.clone();
    for (key, item) in &theirs {
        let merged = match union.remove(key) {
            Some(seen) if links => merge_link(&seen, item),
            Some(seen) => seen,
            None => item.clone(),
        };
        union.insert(key.clone(), merged);
    }
    let same = |a: &BTreeMap<String, Value>, b: &BTreeMap<String, Value>| {
        a.len() == b.len()
            && a.iter()
                .zip(b)
                .all(|((ka, va), (kb, vb))| ka == kb && canonical(va) == canonical(vb))
    };
    // By what identifies each item, duplicates and all: a list one machine
    // wrote with an item twice travels as it was written.
    let order = |items: &[Value]| items.iter().map(id).collect::<Vec<_>>();
    let text =
        if same(&union, &mine) && (!same(&union, &theirs) || order(&here) == order(&incoming)) {
            return None;
        } else if same(&union, &theirs) && !same(&union, &mine) {
            raw_incoming.to_owned()
        } else {
            py_json(&Value::Array(union.values().map(sorted).collect()))
        };
    (local != Some(text.as_str())).then_some(text)
}

/// The per-machine entries a stored [`MACHINE_STATES`] holds: instance id to
/// entry, each entry an object with its clock in `at`. Anything else in it
/// (an id that isn't one, an entry without a clock) is left out, so a value
/// from elsewhere can't put more in than an entry.
pub fn per_machine(raw: Option<&str>) -> BTreeMap<String, Value> {
    let Some(Value::Object(map)) = raw.and_then(|r| serde_json::from_str::<Value>(r).ok()) else {
        return BTreeMap::new();
    };
    map.into_iter()
        .filter(|(id, entry)| {
            is_node(id)
                && entry
                    .get("at")
                    .and_then(Value::as_str)
                    .and_then(Hlc::parse)
                    .is_some()
        })
        .take(MAX_VECTOR)
        .collect()
}

/// The stored text of a [`MACHINE_STATES`]: keys in order, so every machine
/// holding the same entries holds the same bytes.
pub fn per_machine_text(entries: &BTreeMap<String, Value>) -> String {
    canonical(&Value::Object(
        entries
            .iter()
            .map(|(k, v)| (k.clone(), v.clone()))
            .collect(),
    ))
}

/// Two [`MACHINE_STATES`] as one: every machine's entry, the one with the
/// later clock where both hold one (and the one that sorts last on a tie,
/// which two copies of one entry never are). `None` to keep `local`.
pub fn merge_per_machine(local: Option<&str>, incoming: Option<&str>) -> Option<String> {
    let theirs = per_machine(incoming);
    if theirs.is_empty() {
        return None;
    }
    let mut union = per_machine(local);
    for (id, entry) in theirs {
        let later = union.get(&id).is_none_or(|here| {
            let clock = |e: &Value| e["at"].as_str().unwrap_or_default().to_owned();
            (clock(&entry), canonical(&entry)) > (clock(here), canonical(here))
        });
        if later {
            union.insert(id, entry);
        }
    }
    let text = per_machine_text(&union);
    (local != Some(text.as_str())).then_some(text)
}

/// Two records of one link (the same pair, seen from the same side) as one:
/// the link a model confirmed over one it didn't, else the one that sorts
/// first, and their resolutions merged ([`merge_resolution`]).
pub fn merge_link(a: &Value, b: &Value) -> Value {
    let base = |link: &Value| {
        let mut link = link.clone();
        if let Some(map) = link.as_object_mut() {
            map.remove("resolution");
        }
        link
    };
    let verified = |link: &Value| link.get("verified") == Some(&Value::Bool(true));
    let (base_a, base_b) = (base(a), base(b));
    let mut out = match (verified(a), verified(b)) {
        (true, false) => base_a,
        (false, true) => base_b,
        _ if canonical(&base_a) <= canonical(&base_b) => base_a,
        _ => base_b,
    };
    let resolution = merge_resolution(a.get("resolution"), b.get("resolution"));
    if let (Some(map), Some(resolution)) = (out.as_object_mut(), resolution) {
        map.insert("resolution".into(), resolution);
    }
    out
}

/// A resolution with neither its history nor the resolutions made beside
/// it: what makes it this resolution.
fn resolution_id(resolution: &Value) -> String {
    let mut own = resolution.clone();
    if let Some(map) = own.as_object_mut() {
        map.remove("history");
        map.remove("concurrent");
    }
    canonical(&own)
}

/// Every resolution `resolution` replaced, however far back, and those made
/// beside them.
fn ancestors(resolution: &Value, out: &mut BTreeSet<String>) {
    let Some(history) = resolution.get("history").and_then(Value::as_array) else {
        return;
    };
    for earlier in history {
        out.insert(resolution_id(earlier));
        ancestors(earlier, out);
        for beside in earlier
            .get("concurrent")
            .and_then(Value::as_array)
            .into_iter()
            .flatten()
        {
            out.insert(resolution_id(beside));
            ancestors(beside, out);
        }
    }
}

/// A resolution and those made beside it, each without the list.
fn frontier(resolution: &Value) -> Vec<Value> {
    let mut own = resolution.clone();
    let beside = own
        .as_object_mut()
        .and_then(|m| m.remove("concurrent"))
        .and_then(|c| c.as_array().cloned())
        .unwrap_or_default();
    let mut out = vec![own];
    out.extend(beside.into_iter().filter(Value::is_object));
    out
}

fn settles(resolution: &Value) -> bool {
    resolution
        .get("outcome")
        .and_then(Value::as_str)
        .is_some_and(|o| o != "reopened")
}

/// Two machines' resolutions of one link as one. One made after seeing the
/// other (it holds the other in its history) replaces it. Two made without
/// seeing each other are both kept: the one that settles the pair and was
/// made last is the link's `resolution`, so a settled pair stays settled,
/// and the other goes in its `concurrent` list for a person to choose
/// between. Nothing is chosen for them.
pub fn merge_resolution(a: Option<&Value>, b: Option<&Value>) -> Option<Value> {
    let (a, b) = match (a.filter(|v| v.is_object()), b.filter(|v| v.is_object())) {
        (None, None) => return None,
        (Some(one), None) | (None, Some(one)) => return Some(one.clone()),
        (Some(a), Some(b)) => (a, b),
    };
    let mut sides: BTreeMap<String, Value> = BTreeMap::new();
    for side in frontier(a).into_iter().chain(frontier(b)) {
        sides.entry(resolution_id(&side)).or_insert(side);
    }
    let mut replaced = BTreeSet::new();
    for side in sides.values() {
        ancestors(side, &mut replaced);
    }
    let mut kept: Vec<(String, Value)> = sides
        .into_iter()
        .filter(|(id, _)| !replaced.contains(id))
        .collect();
    let when = |r: &Value| {
        r.get("resolved_at")
            .and_then(Value::as_str)
            .and_then(|t| t.trim().parse::<f64>().ok())
            .unwrap_or(0.0)
    };
    kept.sort_by(|(ia, ra), (ib, rb)| {
        (settles(ra), when(ra))
            .partial_cmp(&(settles(rb), when(rb)))
            .unwrap_or(std::cmp::Ordering::Equal)
            .then_with(|| ia.cmp(ib))
    });
    let (_, mut current) = kept.pop()?;
    if !kept.is_empty() {
        kept.sort_by(|(ia, _), (ib, _)| ia.cmp(ib));
        if let Some(map) = current.as_object_mut() {
            map.insert(
                "concurrent".into(),
                Value::Array(kept.into_iter().map(|(_, r)| r).collect()),
            );
        }
    }
    Some(current)
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn side(machine: &str, at: u64, vv: &[(&str, u64)], trust: &str, person: bool) -> Side {
        let clock = |node: &str, n: u64| format!("{:013}-0000-{node}", 1_796_000_000_000 + n);
        Side {
            value: Fields::from([("trust".to_owned(), trust.to_owned())]),
            vv: vv
                .iter()
                .map(|(n, c)| ((*n).to_owned(), clock(n, *c)))
                .collect(),
            machine: machine.to_owned(),
            at: clock(machine, at),
            person,
        }
    }

    #[test]
    fn a_change_made_after_seeing_another_replaces_it_and_two_made_apart_both_stay() {
        let a1 = side("inst_a", 1, &[("inst_a", 1)], "accepted", true);
        let b2 = side(
            "inst_b",
            2,
            &[("inst_a", 1), ("inst_b", 2)],
            "rejected",
            true,
        );
        assert_eq!(
            merge_sides(std::slice::from_ref(&a1), std::slice::from_ref(&b2)),
            vec![b2.clone()]
        );
        assert_eq!(
            merge_sides(std::slice::from_ref(&b2), std::slice::from_ref(&a1)),
            vec![b2.clone()]
        );
        let c3 = side("inst_c", 3, &[("inst_c", 3)], "candidate", false);
        let both = merge_sides(std::slice::from_ref(&b2), std::slice::from_ref(&c3));
        assert_eq!(both.len(), 2);
        assert_eq!(
            both,
            merge_sides(std::slice::from_ref(&c3), std::slice::from_ref(&b2))
        );
        // A machine that changed it twice before sending is still one side
        // after the other: its vector has seen what it replaced.
        let a5 = side("inst_a", 5, &[("inst_a", 5)], "rejected", true);
        assert_eq!(merge_sides(&[a1], std::slice::from_ref(&a5)), vec![a5]);
        let row = Fields::new();
        assert_eq!(effective_trust(&row, &both).0["trust"], "disputed");
        let settled = local_side(
            &both,
            Fields::new(),
            "inst_a",
            "1796000000009-0000-inst_a",
            true,
        );
        assert_eq!(
            merge_sides(&both, std::slice::from_ref(&settled)),
            vec![settled]
        );
    }

    #[test]
    fn a_side_reads_back_and_a_forged_one_is_refused() {
        let s = side("inst_a", 1, &[("inst_a", 1)], "accepted", true);
        assert_eq!(Side::from_value(&s.to_value()).unwrap(), s);
        let mut moved = s.to_value();
        moved["machine"] = json!("inst_b");
        assert!(Side::from_value(&moved).is_err());
        let mut no_person = s.to_value();
        no_person.as_object_mut().unwrap().remove("person");
        assert!(Side::from_value(&no_person).is_err());
    }

    #[test]
    fn lists_merge_to_one_union_in_one_order() {
        let a = r#"[{"name": "redis"}, {"name": "kafka"}]"#;
        let b = r#"[{"name": "redis"}, {"name": "mongodb"}]"#;
        let ab = merge_list("abandoned_approaches", Some(a), Some(b)).unwrap();
        let ba = merge_list("abandoned_approaches", Some(b), Some(a)).unwrap();
        assert_eq!(ab, ba);
        assert_eq!(
            serde_json::from_str::<Value>(&ab)
                .unwrap()
                .as_array()
                .unwrap()
                .len(),
            3
        );
        // What is already here changes nothing; more is taken as it is.
        assert_eq!(
            merge_list(
                "abandoned_approaches",
                Some(a),
                Some(r#"[{"name": "redis"}]"#)
            ),
            None
        );
        assert_eq!(
            merge_list(
                "abandoned_approaches",
                Some(r#"[{"name": "redis"}]"#),
                Some(a)
            )
            .as_deref(),
            Some(r#"[{"name": "redis"}, {"name": "kafka"}]"#)
        );
        assert_eq!(
            merge_list("abandoned_approaches", None, Some(a)).as_deref(),
            Some(a)
        );
    }

    fn resolution(outcome: &str, at: &str, history: Vec<Value>) -> Value {
        json!({"outcome": outcome, "resolved_at": at, "resolved_by": "panel", "history": history})
    }

    #[test]
    fn a_later_resolution_replaces_and_two_made_apart_are_both_kept() {
        let first = resolution("both_valid", "1.0", vec![]);
        let later = resolution("false_positive", "2.0", vec![first.clone()]);
        assert_eq!(
            merge_resolution(Some(&first), Some(&later)),
            Some(later.clone())
        );
        assert_eq!(
            merge_resolution(Some(&later), Some(&first)),
            Some(later.clone())
        );
        let apart = resolution("supersedes", "3.0", vec![first.clone()]);
        let one = merge_resolution(Some(&later), Some(&apart)).unwrap();
        let other = merge_resolution(Some(&apart), Some(&later)).unwrap();
        assert_eq!(one, other);
        assert_eq!(one["outcome"], "supersedes");
        assert_eq!(one["concurrent"][0]["outcome"], "false_positive");
        // A person's choice after seeing both replaces both, wherever it
        // meets either.
        let mut prior = one.clone();
        prior.as_object_mut().unwrap().remove("history");
        let chosen = resolution("false_positive", "4.0", vec![first, prior]);
        for seen in [&one, &later, &apart] {
            assert_eq!(
                merge_resolution(Some(seen), Some(&chosen)),
                Some(chosen.clone())
            );
        }
    }

    #[test]
    fn links_are_a_union_and_one_pair_seen_twice_is_one_link() {
        let a = r#"[{"key": "mem:episodic:x", "explanation": "e", "detected_at": "1.0"}]"#;
        let b = r#"[{"key": "mem:episodic:y", "explanation": "f", "detected_at": "2.0", "verified": true}]"#;
        let ab = merge_list("contradictions", Some(a), Some(b)).unwrap();
        assert_eq!(
            Some(ab.clone()),
            merge_list("contradictions", Some(b), Some(a))
        );
        let again = merge_list("contradictions", Some(&ab), Some(a));
        assert_eq!(again, None, "a link already here adds nothing");
    }

    /// A project's state per machine merges entry by entry: each machine's
    /// latest is kept, whichever order they arrive in, and the stored text
    /// is the same bytes everywhere.
    #[test]
    fn states_per_machine_keep_each_machines_latest() {
        let entry = |state: &str, n: u64, node: &str| json!({"current_state": state, "at": format!("{:013}-0000-{node}", 1_796_000_000_000 + n)});
        let text = |pairs: &[(&str, Value)]| {
            per_machine_text(
                &pairs
                    .iter()
                    .map(|(k, v)| ((*k).to_owned(), v.clone()))
                    .collect(),
            )
        };
        let a1 = text(&[("inst_a", entry("a first", 1, "inst_a"))]);
        let a2 = text(&[("inst_a", entry("a second", 5, "inst_a"))]);
        let b1 = text(&[("inst_b", entry("b first", 3, "inst_b"))]);
        let both = |a: &str, b: &str| {
            let one = merge_per_machine(Some(a), Some(b)).unwrap_or_else(|| a.to_owned());
            let other = merge_per_machine(Some(b), Some(a)).unwrap_or_else(|| b.to_owned());
            assert_eq!(one, other, "the same whichever side merges");
            one
        };
        let ab = both(&a1, &b1);
        assert_eq!(per_machine(Some(&ab)).len(), 2);
        // A's later entry replaces its earlier one, and B's stays.
        let later = both(&ab, &a2);
        let got = per_machine(Some(&later));
        assert_eq!(got["inst_a"]["current_state"], "a second");
        assert_eq!(got["inst_b"]["current_state"], "b first");
        // An older copy arriving late changes nothing.
        assert_eq!(merge_per_machine(Some(&later), Some(&a1)), None);
        assert_eq!(merge_per_machine(Some(&later), Some(&later)), None);
        // What isn't an entry is left out.
        let junk = r#"{"inst c": {"at": "1796000000000-0000-inst_c"}, "inst_d": {"current_state": "no clock"}, "inst_e": 5}"#;
        assert!(per_machine(Some(junk)).is_empty());
        assert_eq!(merge_per_machine(Some(&later), Some(junk)), None);
        assert_eq!(merge_per_machine(Some(&later), Some("not json")), None);
        assert_eq!(merge_per_machine(None, Some(&a1)), Some(a1.clone()));
    }
}
