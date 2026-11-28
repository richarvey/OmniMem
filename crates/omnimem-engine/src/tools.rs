//! The core tool behaviours (`tools/core.py`, `tools/backup.py`,
//! `tools/queue.py` and the `health` tool), returning 6.x's result shapes.

use omnimem_store::{AuditLevel, Op, op as audit_op};
use std::fs;
use std::path::{Path, PathBuf};
use std::sync::LazyLock;

use chrono::{DateTime, Local, Utc};
use omnimem_core::{MemoryKey, Namespace};
use omnimem_store::{BackupFile, Fields};
use regex::Regex;
use serde::Deserialize;
use serde_json::{Map, Value, json};
use tracing::{info, warn};
use ulid::Ulid;

use crate::chunking::{self, VALID_STRATEGIES};
use crate::classification::{classification_fields, licence_for_write, provenance_for_write};
use crate::domains::DomainInput;
use crate::error::invalid;
use crate::lifecycle::{
    MAX_TOPIC_CHARS, MIN_TOPIC_CHARS, MemoryState, SUPPRESSED_KEY, SUPPRESSED_REASONS_KEY,
    validate_reinstate_hints,
};
use crate::pyfmt::{compact, now_str, py_json, round_to, take_chars};
use crate::recall::{RecallResult, tags_truthy};
use crate::tags::validate_tags;
use crate::validity::{AsOf, Validity};
use crate::{Engine, EngineError, Result};

pub const MAX_CONTENT_LENGTH: usize = 50_000;
/// Cap on short free text: reasons, hints, names, descriptions.
pub(crate) const MAX_SHORT_TEXT: usize = 2_000;
/// Cap on longer free text that is stored and embedded: lessons, notes, state.
pub(crate) const MAX_LONG_TEXT: usize = 10_000;
pub const MAX_TOP_K: i64 = 50;
/// A document that chunks into more pieces than this is refused: every
/// chunk is embedded, stored and (in full mode) enriched by an LLM call.
pub(crate) const MAX_DOCUMENT_CHUNKS: usize = 200;
/// Above this many chunks a document is stored but not enriched, so one
/// call cannot queue hundreds of LLM jobs.
pub(crate) const MAX_ENRICHED_CHUNKS: usize = 50;
/// Query-mode lifecycle tools act only on hits at least this similar. Raw
/// similarity, not the adjusted score: experience and temporal multipliers
/// can lift a loosely related memory past any threshold.
const QUERY_TARGET_MIN_SCORE: f64 = 0.85;
/// At most this many memories one identifier in a query can reach.
const MAX_IDENTIFIER_TARGETS: usize = 50;

/// A memory a key-or-query lifecycle call acts on.
struct QueryTarget {
    key: String,
    state: String,
    content: String,
}

/// When query mode matched nothing, the closest memory and its raw
/// similarity, so an agent can confirm it is the one meant and retry by key
/// in one step rather than lowering a bar that protects against acting on
/// the wrong memory.
fn nearest_miss(hits: &[RecallResult]) -> Option<Value> {
    let hit = hits.iter().find(|r| !r.reinstate_candidate)?;
    Some(json!({
        "key": hit.key,
        "content": take_chars(&hit.content, 80),
        "similarity": (hit.score * 1000.0).round() / 1000.0,
        "needed": QUERY_TARGET_MIN_SCORE,
        "hint": "Nothing was close enough to act on by query. If this is the memory you mean, call again with its key.",
    }))
}

fn is_cjk(c: char) -> bool {
    matches!(c as u32,
        0x3040..=0x30FF   // hiragana, katakana
        | 0x3400..=0x4DBF // CJK extension A
        | 0x4E00..=0x9FFF // CJK unified
        | 0xAC00..=0xD7AF // hangul
        | 0xF900..=0xFAFF)
}

/// A character that continues an identifier: "bob@example.com" is not the
/// whole of "bob@example.com.uk", nor "api_key_v1" of "api_key_v10".
fn continues_identifier(c: char) -> bool {
    c.is_alphanumeric() || matches!(c, '@' | '_' | '-' | '.')
}

/// The exact identifiers in a lifecycle query, lowercased: tokens with an
/// `@` or `_`, letters mixed with digits, or five digits or more with only
/// number punctuation between them (a code, a phone or case number, not a
/// year), at least four characters long; and runs of two or more CJK
/// characters, which carry a name without spaces. Plain words never count,
/// so a query of ordinary words still needs the similarity bar.
pub(crate) fn query_identifiers(query: &str) -> Vec<String> {
    let mut out: Vec<String> = Vec::new();
    let mut push = |t: String| {
        if !out.contains(&t) {
            out.push(t);
        }
    };
    for raw in query.split_whitespace() {
        let token: String = raw
            .trim_matches(|c: char| !(c.is_alphanumeric() || matches!(c, '@' | '_')))
            .trim_start_matches('+')
            .to_lowercase();
        let cjk: String = token.chars().filter(|c| is_cjk(*c)).collect();
        if cjk.chars().count() >= 2 && cjk.chars().count() == token.chars().count() {
            push(token);
            continue;
        }
        if token.chars().count() < 4 {
            continue;
        }
        let digits = token.chars().filter(char::is_ascii_digit).count();
        let letters = token.chars().filter(|c| c.is_alphabetic()).count();
        if token.contains('@')
            || token.contains('_')
            || (digits > 0 && letters > 0)
            || (digits >= 5
                && token
                    .chars()
                    .all(|c| c.is_ascii_digit() || matches!(c, '-' | '.' | '/' | '(' | ')')))
        {
            push(token);
        }
    }
    out
}

/// `content` holds `ident` as a whole token, ignoring case. A trailing `.`
/// ends a token only when no identifier character follows it.
pub(crate) fn contains_token(content: &str, ident: &str) -> bool {
    let hay = content.to_lowercase();
    let cjk = ident.chars().all(is_cjk);
    let mut from = 0;
    while let Some(at) = hay[from..].find(ident) {
        let start = from + at;
        let end = start + ident.len();
        let before = hay[..start].chars().next_back();
        let mut rest = hay[end..].chars();
        let after = rest.next();
        let ok_before = cjk || before.is_none_or(|c| !continues_identifier(c));
        let ok_after = cjk
            || match after {
                None => true,
                Some('.') => rest.next().is_none_or(|c| !continues_identifier(c)),
                Some(c) => !continues_identifier(c),
            };
        if ok_before && ok_after {
            return true;
        }
        from = start + hay[start..].chars().next().map_or(1, char::len_utf8);
    }
    false
}
const MAX_BACKUP_FILE_SIZE: u64 = 100 * 1024 * 1024;
const BACKUP_PREFIXES: [&str; 4] = ["mem:", "topics:", "log:recall:", "meta:"];
const WRITABLE: [&str; 4] = ["episodic", "knowledge", "preference", "project"];

static SAFE_NAME_RE: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"^[a-zA-Z0-9_\-. ]+$").expect("valid"));
static SAFE_FILENAME_RE: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"^[a-zA-Z0-9_][a-zA-Z0-9_.\-]*\.json$").expect("valid"));

/// `domain_filter`: one domain (or a comma list in a string), or a list.
#[derive(Debug, Clone, Deserialize, PartialEq, Eq)]
#[serde(untagged)]
pub enum DomainFilter {
    One(String),
    Many(Vec<String>),
}

impl DomainFilter {
    fn is_empty(&self) -> bool {
        match self {
            Self::One(s) => s.is_empty(),
            Self::Many(v) => v.is_empty(),
        }
    }

    fn input(&self) -> DomainInput<'_> {
        match self {
            Self::One(s) => DomainInput::Text(s),
            Self::Many(v) => DomainInput::List(v),
        }
    }

    fn as_list(&self) -> Vec<String> {
        match self {
            Self::One(s) => vec![s.clone()],
            Self::Many(v) => v.clone(),
        }
    }
}

pub(crate) fn validate_namespace(namespace: &str) -> Result<()> {
    if WRITABLE.contains(&namespace) {
        Ok(())
    } else {
        Err(invalid(format!(
            "Invalid namespace '{namespace}'. Must be one of: {}",
            WRITABLE.join(", ")
        )))
    }
}

pub(crate) fn validate_project_name(project: Option<&str>) -> Result<()> {
    let Some(project) = project else {
        return Ok(());
    };
    if project.is_empty() || project.chars().count() > 200 {
        return Err(invalid("Project name must be 1-200 characters"));
    }
    if !SAFE_NAME_RE.is_match(project) {
        return Err(invalid(
            "Project name contains invalid characters. Only alphanumeric, hyphens, underscores, dots, and spaces are allowed.",
        ));
    }
    Ok(())
}

fn validate_content(content: &str) -> Result<()> {
    if content.trim().is_empty() {
        return Err(invalid("Content cannot be empty"));
    }
    let length = content.chars().count();
    if length > MAX_CONTENT_LENGTH {
        return Err(invalid(format!(
            "Content too long ({length} chars). Maximum is {MAX_CONTENT_LENGTH}."
        )));
    }
    Ok(())
}

/// Cap a free-text field that is stored (and often embedded) verbatim.
/// `field` names it in the error as the caller passed it.
pub(crate) fn validate_text(field: &str, value: &str, max: usize) -> Result<()> {
    let length = value.chars().count();
    if length > max {
        return Err(invalid(format!(
            "{field} too long ({length} chars). Maximum is {max}."
        )));
    }
    Ok(())
}

/// A `mem:` key in one of the namespaces tools may change. Compiled skills
/// are build output written only through the compile gate, so lifecycle
/// and experience tools must not reach them; `action` names the tool in the
/// error, as retag's does.
pub(crate) fn validate_writable_key(key: &str, action: &str) -> Result<()> {
    let parts: Vec<&str> = key.split(':').collect();
    if !key.starts_with("mem:") || parts.len() < 3 || parts[2].is_empty() {
        return Err(invalid(format!(
            "Invalid memory key: {}",
            take_chars(key, 50)
        )));
    }
    let namespace = parts[1];
    if !WRITABLE.contains(&namespace) {
        return Err(invalid(format!(
            "Cannot {action} '{namespace}' entries. Only {} memories can be changed.",
            WRITABLE.join(", ")
        )));
    }
    Ok(())
}

fn nonempty(value: &Option<String>) -> Option<&str> {
    value.as_deref().filter(|v| !v.is_empty())
}

/// The recall-output shape of one result.
fn recall_entry(r: &RecallResult) -> Value {
    let mut e = Map::new();
    e.insert("key".into(), r.key.as_str().into());
    e.insert("namespace".into(), r.namespace.as_str().into());
    e.insert("content".into(), r.content.as_str().into());
    e.insert("score".into(), json!(r.adjusted_score));
    e.insert("similarity".into(), json!(round_to(r.score, 4)));
    e.insert("state".into(), r.state.as_str().into());
    if let Some(p) = nonempty(&r.project) {
        e.insert("project".into(), p.into());
    }
    if r.result_type != "memory" {
        e.insert("result_type".into(), r.result_type.into());
    }
    if r.weak_match {
        e.insert("weak_match".into(), true.into());
    }
    if tags_truthy(&r.tags) {
        e.insert("tags".into(), r.tags.clone());
    }
    if r.reinstate_candidate {
        e.insert("reinstate_candidate".into(), true.into());
        if let Some(reason) = nonempty(&r.deprioritised_reason) {
            e.insert("deprioritised_reason".into(), reason.into());
        }
    }
    if let Some(effort) = r.effort_score {
        e.insert("effort_score".into(), effort.into());
    }
    for (name, value) in [
        ("outcome", &r.outcome),
        ("breakthrough", &r.breakthrough),
        ("lesson", &r.lesson),
    ] {
        if let Some(v) = nonempty(value) {
            e.insert(name.into(), v.into());
        }
    }
    // The count is of links still in dispute, as 6.x's was of all of them
    // before a link could be settled. A settled one is shown with what was
    // decided, so a reader sees "superseded by X" and not "disputed".
    let open = r
        .contradictions
        .iter()
        .filter(|l| !crate::resolution::link_is_resolved(l))
        .count();
    if open > 0 {
        e.insert("contradictions".into(), open.into());
    }
    let settled: Vec<Value> = r
        .contradictions
        .iter()
        .filter(|l| crate::resolution::link_is_resolved(l))
        .map(|l| {
            let mut s = Map::new();
            s.insert("key".into(), l.get("key").cloned().unwrap_or(Value::Null));
            if let Some(Value::Object(res)) = l.get("resolution") {
                for name in ["outcome", "winner", "reason", "resolved_at", "resolved_by"] {
                    if let Some(v) = res.get(name) {
                        s.insert(name.into(), v.clone());
                    }
                }
            }
            Value::Object(s)
        })
        .collect();
    if !settled.is_empty() {
        e.insert("resolved_contradictions".into(), settled.into());
    }
    if let Some(winner) = nonempty(&r.superseded_by) {
        e.insert("superseded_by".into(), winner.into());
    }
    // Every memory hit says whether OmniMem believes it (#24); a warning
    // is the graveyard's, which trust doesn't touch.
    if r.result_type != "abandoned_warning" {
        e.insert("trust".into(), r.trust.as_str().into());
    }
    if let Some(caveat) = r.caveat {
        e.insert("caveat".into(), caveat.into());
    }
    if !r.replaces.is_empty() {
        e.insert("replaces".into(), r.replaces.clone().into());
    }
    if let Some(url) = nonempty(&r.source_url) {
        e.insert("source_url".into(), url.into());
    }
    if let Some(date) = r.event_date {
        e.insert("event_date".into(), json!(date));
    }
    insert_intervals(&mut e, r);
    for (name, value) in [
        ("enriched_from", &r.enriched_from),
        ("as_of", &r.as_of),
        ("licence", &r.licence),
        ("licence_note", &r.licence_note),
        ("provenance", &r.provenance),
    ] {
        if let Some(v) = nonempty(value) {
            e.insert(name.into(), v.into());
        }
    }
    Value::Object(e)
}

/// A hit's validity and retirement (#28), as ISO 8601 UTC times, only where
/// it has them, so a memory with neither reads as it did in 6.x.
fn insert_intervals(e: &mut Map<String, Value>, r: &RecallResult) {
    for (name, at) in [
        ("valid_from", r.valid_from),
        ("valid_to", r.valid_to),
        ("retired_at", r.retired_at),
    ] {
        if let Some(iso) = at.and_then(crate::validity::iso) {
            e.insert(name.into(), iso.into());
        }
    }
}

/// A trailing notice listing results whose licence is still unknown.
fn licence_notice(entries: &[Value]) -> Option<Value> {
    let unclassified: Vec<&str> = entries
        .iter()
        .filter(|e| e.get("licence").and_then(Value::as_str) == Some("unknown"))
        .filter(|e| {
            matches!(
                e.get("result_type")
                    .and_then(Value::as_str)
                    .unwrap_or("memory"),
                "memory" | "knowledge"
            )
        })
        .filter_map(|e| e.get("key").and_then(Value::as_str))
        .collect();
    if unclassified.is_empty() {
        return None;
    }
    let n = unclassified.len();
    let (s, have) = if n == 1 { ("", "has") } else { ("s", "have") };
    Some(json!({
        "result_type": "licence_notice",
        "unclassified": unclassified,
        "note": format!(
            "{n} result{s} above {have} no recorded redistribution licence. If the human can say \
             whether the source may be redistributed, record it with set_licence(keys=[...], \
             licence='open'|'restricted'), or set_licence(feed_name=...) to classify every \
             article from one feed."
        ),
    }))
}

impl Engine {
    fn resolve_mode(&self, mode: Option<&str>) -> Result<String> {
        let mode = match mode {
            Some(m) => m.to_owned(),
            None => self.config.ingest_mode.trim().to_lowercase(),
        };
        if mode == "full" || mode == "raw" {
            Ok(mode)
        } else {
            Err(invalid(format!(
                "Invalid mode '{mode}'. Must be 'full' or 'raw'."
            )))
        }
    }

    pub fn version(&self) -> Value {
        json!({"version": env!("CARGO_PKG_VERSION")})
    }

    #[allow(clippy::too_many_arguments)]
    pub fn remember(
        &self,
        content: &str,
        project: Option<&str>,
        tags: Option<&[String]>,
        namespace: &str,
        force: bool,
        mode: Option<&str>,
        licence: Option<&str>,
        provenance: Option<&str>,
    ) -> Result<Value> {
        self.remember_valid(
            content,
            project,
            tags,
            namespace,
            force,
            mode,
            licence,
            provenance,
            &Validity::default(),
        )
    }

    /// `remember` with a validity (#27): when the claim became true and
    /// when it stopped, as dates, timestamps or prose. Both optional; with
    /// neither it is `remember` exactly.
    #[allow(clippy::too_many_arguments)]
    pub fn remember_valid(
        &self,
        content: &str,
        project: Option<&str>,
        tags: Option<&[String]>,
        namespace: &str,
        force: bool,
        mode: Option<&str>,
        licence: Option<&str>,
        provenance: Option<&str>,
        validity: &Validity,
    ) -> Result<Value> {
        self.remember_with(
            content,
            project,
            tags,
            namespace,
            force,
            mode,
            licence,
            provenance,
            validity,
            &Fields::new(),
        )
    }

    /// `remember_valid` with fields of the caller's own written in the same
    /// transaction as the memory. Daydream uses it so a suggestion is a
    /// `candidate` from the moment it exists, never accepted for an instant.
    /// No MCP tool reaches this.
    #[allow(clippy::too_many_arguments)]
    pub(crate) fn remember_with(
        &self,
        content: &str,
        project: Option<&str>,
        tags: Option<&[String]>,
        namespace: &str,
        force: bool,
        mode: Option<&str>,
        licence: Option<&str>,
        provenance: Option<&str>,
        validity: &Validity,
        extra: &Fields,
    ) -> Result<Value> {
        let validity_fields = crate::validity::validity_fields(
            crate::validity::instant_arg("valid_from", validity.valid_from.as_deref())?,
            crate::validity::instant_arg("valid_to", validity.valid_to.as_deref())?,
        )?;
        validate_namespace(namespace)?;
        validate_content(content)?;
        validate_project_name(project)?;
        validate_tags(tags)?;
        let mode = self.resolve_mode(mode)?;
        let licence_fields = licence_for_write(licence, namespace)?;
        let provenance_class = provenance_for_write(provenance, namespace)?;
        let ns: Namespace = namespace.parse().map_err(|e| invalid(format!("{e}")))?;
        let enrich_after = mode == "full" && namespace != "knowledge" && !force;

        let key = MemoryKey::generate(ns).to_string();
        let now = now_str();
        let vector = self.embed(content)?;

        // One search serves both checks: the duplicate check reads the
        // nearest five of the heuristic's ten.
        let neighbours = if force {
            Vec::new()
        } else {
            self.store.search(
                ns,
                &vector,
                crate::contradiction::CONTRADICTION_NEIGHBOURS,
                &omnimem_store::SearchFilter::default(),
                None,
            )?
        };
        if !force && let Some(dup) = self.duplicate_among(&neighbours, project) {
            info!(similarity = dup.similarity, existing = %dup.key, "duplicate detected");
            return Ok(json!({
                "status": "duplicate_found",
                "existing_key": dup.key,
                "existing_content": take_chars(&dup.content, 80),
                "similarity": round_to(dup.similarity, 4),
            }));
        }
        let contradiction = if force {
            None
        } else {
            self.contradiction_among(&neighbours, content, project)
        };

        let mut fields = Fields::from([
            ("content".to_owned(), content.to_owned()),
            ("state".to_owned(), "active".to_owned()),
            ("surface_score".to_owned(), "1.0".to_owned()),
            ("experience_weight".to_owned(), "1.0".to_owned()),
            ("created_at".to_owned(), now.clone()),
            ("updated_at".to_owned(), now.clone()),
            ("tags".to_owned(), py_json(&json!(tags.unwrap_or_default()))),
            ("provenance".to_owned(), provenance_class.to_owned()),
        ]);
        fields.extend(licence_fields.clone());
        fields.extend(validity_fields.clone());
        if let Some(p) = project.filter(|p| !p.is_empty()) {
            fields.insert("project".to_owned(), p.to_owned());
            if namespace == "project" {
                fields.insert("project_name".to_owned(), p.to_owned());
            }
        }
        fields.extend(extra.clone());
        self.store.upsert(&key, &fields, Some(&vector))?;
        info!(%key, namespace, "stored memory");

        let classification = classification_payload(&licence_fields, provenance_class);
        if enrich_after {
            self.store.enqueue_enrichment(&json!({
                "key": key,
                "namespace": namespace,
                "project": project,
                "tags": tags,
                "doc_id": null,
                "created_at": now,
                "classification": classification,
            }))?;
        }

        let mut result = Map::new();
        result.insert("key".into(), key.into());
        result.insert("namespace".into(), namespace.into());
        result.insert("licence".into(), licence_fields["licence"].as_str().into());
        result.insert("provenance".into(), provenance_class.into());
        if enrich_after {
            result.insert("enrichment".into(), "queued".into());
        }
        for (name, value) in &validity_fields {
            result.insert(name.clone(), value.clone().into());
        }
        if let Some(c) = contradiction {
            if c.may_supersede {
                // #35: the agent proposes the resolution; nothing here
                // changes either memory.
                result.insert(
                    "may_supersede".into(),
                    json!({
                        "key": c.existing_key,
                        "content": c.existing_content,
                        "similarity": round_to(c.similarity, 4),
                        "suggestion": "If this replaces that memory, propose check_contradictions(mode=\"resolve\", outcome=\"supersedes\") with this one as the winner; a person confirms it.",
                    }),
                );
            }
            result.insert(
                "contradiction_warning".into(),
                json!({
                    "existing_key": c.existing_key,
                    "existing_content": c.existing_content,
                    "similarity": round_to(c.similarity, 4),
                    "explanation": crate::contradiction::HEURISTIC_EXPLANATION,
                }),
            );
        }
        Ok(Value::Object(result))
    }

    #[allow(clippy::too_many_arguments)]
    pub fn remember_document(
        &self,
        content: &str,
        chunk_strategy: &str,
        project: Option<&str>,
        tags: Option<&[String]>,
        namespace: &str,
        chunk_size: Option<i64>,
        mode: Option<&str>,
        licence: Option<&str>,
        provenance: Option<&str>,
    ) -> Result<Value> {
        validate_namespace(namespace)?;
        validate_content(content)?;
        validate_project_name(project)?;
        validate_tags(tags)?;
        let mode = self.resolve_mode(mode)?;
        let licence_fields = licence_for_write(licence, namespace)?;
        let provenance_class = provenance_for_write(provenance, namespace)?;
        if !VALID_STRATEGIES.contains(&chunk_strategy) {
            return Err(invalid(format!(
                "Invalid chunk_strategy '{chunk_strategy}'. Must be one of: {}",
                VALID_STRATEGIES.join(", ")
            )));
        }
        let ns: Namespace = namespace.parse().map_err(|e| invalid(format!("{e}")))?;

        let chunks = chunking::chunk(content, chunk_strategy, chunk_size)?;
        if chunks.is_empty() {
            return Ok(json!({"doc_id": null, "keys": [], "chunks_stored": 0}));
        }
        if chunks.len() > MAX_DOCUMENT_CHUNKS {
            return Err(invalid(format!(
                "Document splits into {} chunks. Maximum is {MAX_DOCUMENT_CHUNKS}; raise \
                 chunk_size or split the document.",
                chunks.len()
            )));
        }
        let doc_id = Ulid::generate().to_string();
        let now = now_str();
        let too_many_to_enrich = chunks.len() > MAX_ENRICHED_CHUNKS;
        let enrich_after = mode == "full" && namespace != "knowledge" && !too_many_to_enrich;
        let batch_mode = self.config.enrichment_batch_mode;

        let texts: Vec<String> = chunks
            .iter()
            .map(|c| take_chars(c, MAX_CONTENT_LENGTH))
            .collect();
        let refs: Vec<&str> = texts.iter().map(String::as_str).collect();
        let vectors = self.embed_many(&refs)?;

        let mut keys: Vec<String> = Vec::new();
        let mut skipped = 0;
        for (idx, (text, vector)) in texts.iter().zip(&vectors).enumerate() {
            if self.check_duplicate(ns, vector, project)?.is_some() {
                skipped += 1;
                continue;
            }
            let key = MemoryKey::generate(ns).to_string();
            let mut fields = Fields::from([
                ("content".to_owned(), text.clone()),
                ("state".to_owned(), "active".to_owned()),
                ("surface_score".to_owned(), "1.0".to_owned()),
                ("experience_weight".to_owned(), "1.0".to_owned()),
                ("created_at".to_owned(), now.clone()),
                ("updated_at".to_owned(), now.clone()),
                ("tags".to_owned(), py_json(&json!(tags.unwrap_or_default()))),
                ("doc_id".to_owned(), doc_id.clone()),
                ("chunk_index".to_owned(), idx.to_string()),
                ("chunk_strategy".to_owned(), chunk_strategy.to_owned()),
                ("provenance".to_owned(), provenance_class.to_owned()),
            ]);
            fields.extend(licence_fields.clone());
            if let Some(p) = project.filter(|p| !p.is_empty()) {
                fields.insert("project".to_owned(), p.to_owned());
            }
            self.store.upsert(&key, &fields, Some(vector))?;
            keys.push(key);
        }

        let classification = classification_payload(&licence_fields, provenance_class);
        if enrich_after && !keys.is_empty() {
            if batch_mode {
                self.store.enqueue_enrichment(&json!({
                    "key": keys[0],
                    "namespace": namespace,
                    "project": project,
                    "tags": tags,
                    "doc_id": doc_id,
                    "created_at": now,
                    "classification": classification,
                    "batch_mode": true,
                }))?;
            } else {
                for key in &keys {
                    self.store.enqueue_enrichment(&json!({
                        "key": key,
                        "namespace": namespace,
                        "project": project,
                        "tags": tags,
                        "doc_id": doc_id,
                        "created_at": now,
                        "classification": classification,
                    }))?;
                }
            }
        }
        info!(%doc_id, %mode, chunks = chunks.len(), stored = keys.len(), skipped, "stored document");

        let enrichment = match (enrich_after, batch_mode) {
            (true, true) => "batch_queued",
            (true, false) => "queued",
            _ => "none",
        };
        let mut result = Map::new();
        result.insert("doc_id".into(), doc_id.into());
        result.insert("keys".into(), json!(keys));
        result.insert("chunks_stored".into(), keys.len().into());
        result.insert("chunks_total".into(), chunks.len().into());
        result.insert("duplicates_skipped".into(), skipped.into());
        result.insert("namespace".into(), namespace.into());
        result.insert("mode".into(), mode.as_str().into());
        result.insert("licence".into(), licence_fields["licence"].as_str().into());
        result.insert("provenance".into(), provenance_class.into());
        result.insert("enrichment".into(), enrichment.into());
        if mode == "full" && namespace != "knowledge" && too_many_to_enrich {
            result.insert(
                "note".into(),
                format!(
                    "Stored without enrichment: {} chunks is above the {MAX_ENRICHED_CHUNKS} \
                     that one document may queue. Raise chunk_size or split the document to \
                     have it enriched.",
                    chunks.len()
                )
                .into(),
            );
        }
        Ok(Value::Object(result))
    }

    /// Project and domain filters to the project list recall takes, with the
    /// notice that reports a filter which could not be applied honestly.
    fn resolve_recall_scope(
        &self,
        project_filter: Option<&str>,
        domain_filter: Option<&DomainFilter>,
    ) -> Result<(Vec<String>, Option<Value>, bool)> {
        let project_filter = project_filter.filter(|p| !p.is_empty());
        validate_project_name(project_filter)?;
        let Some(domain_filter) = domain_filter.filter(|d| !d.is_empty()) else {
            return Ok((
                project_filter
                    .map(|p| vec![p.to_owned()])
                    .unwrap_or_default(),
                None,
                false,
            ));
        };
        let resolution = self.resolve_projects_for_domains(domain_filter.input())?;
        let mut projects = resolution.projects();

        if let Some(project) = project_filter {
            projects.retain(|p| p == project);
            if projects.is_empty() {
                let which = if resolution.requested.len() == 1 {
                    "this domain"
                } else {
                    "any of these domains"
                };
                return Ok((
                    Vec::new(),
                    Some(json!({
                        "result_type": "domain_filter_notice",
                        "domain_filter": resolution.requested,
                        "project_filter": project,
                        "applied": true,
                        "projects": [],
                        "note": format!("Project '{project}' does not declare {which}, so nothing matches both filters."),
                    })),
                    true,
                ));
            }
        }

        let mut notice = None;
        if resolution.fully_unmatched() {
            let which = if resolution.unmatched.len() == 1 {
                "this domain"
            } else {
                "any of these domains"
            };
            notice = Some(json!({
                "result_type": "domain_filter_notice",
                "domain_filter": resolution.requested,
                "unmatched_domains": resolution.unmatched,
                "applied": false,
                "note": format!(
                    "No project declares {which}, so the domain filter was not applied and these \
                     results span every project. Run compile_project_domains(project_name) or \
                     list_projects(domain=...) to see what is declared."
                ),
            }));
            projects.clear();
        } else if !resolution.unmatched.is_empty() {
            notice = Some(json!({
                "result_type": "domain_filter_notice",
                "domain_filter": resolution.requested,
                "unmatched_domains": resolution.unmatched,
                "applied": true,
                "projects": projects,
                "note": format!(
                    "Filtered on the domains that matched; no project declares {}.",
                    resolution.unmatched.join(", ")
                ),
            }));
        }
        Ok((projects, notice, false))
    }

    fn validate_recall_namespaces(namespaces: Option<&[String]>) -> Result<()> {
        for ns in namespaces.unwrap_or_default() {
            validate_namespace(ns)?;
        }
        Ok(())
    }

    #[allow(clippy::too_many_arguments)]
    pub fn recall(
        &self,
        query: &str,
        top_k: i64,
        namespaces: Option<&[String]>,
        project_filter: Option<&str>,
        expand_queries: Option<bool>,
        domain_filter: Option<&DomainFilter>,
    ) -> Result<Value> {
        self.recall_at(
            query,
            top_k,
            namespaces,
            project_filter,
            expand_queries,
            domain_filter,
            AsOf::default(),
        )
    }

    /// `recall` at a point in valid time, record time or both (#28).
    #[allow(clippy::too_many_arguments)]
    pub fn recall_at(
        &self,
        query: &str,
        top_k: i64,
        namespaces: Option<&[String]>,
        project_filter: Option<&str>,
        expand_queries: Option<bool>,
        domain_filter: Option<&DomainFilter>,
        as_of: AsOf,
    ) -> Result<Value> {
        let top_k = top_k.clamp(1, MAX_TOP_K);
        Self::validate_recall_namespaces(namespaces)?;
        let (projects, notice, empty_scope) =
            self.resolve_recall_scope(project_filter, domain_filter)?;
        if empty_scope {
            return Ok(Value::Array(notice.into_iter().collect()));
        }
        let results = self.recall_results_at(
            query,
            namespaces,
            Some(top_k),
            &projects,
            None,
            expand_queries,
            as_of,
        )?;
        let mut output: Vec<Value> = notice.into_iter().collect();
        output.extend(results.iter().map(recall_entry));
        if let Some(n) = licence_notice(&output) {
            output.push(n);
        }
        Ok(Value::Array(output))
    }

    #[allow(clippy::too_many_arguments)]
    pub fn recall_index(
        &self,
        query: &str,
        top_k: i64,
        namespaces: Option<&[String]>,
        project_filter: Option<&str>,
        snippet_length: i64,
        expand_queries: Option<bool>,
        domain_filter: Option<&DomainFilter>,
    ) -> Result<Value> {
        self.recall_index_at(
            query,
            top_k,
            namespaces,
            project_filter,
            snippet_length,
            expand_queries,
            domain_filter,
            AsOf::default(),
        )
    }

    /// `recall_index` at a point in valid time, record time or both (#28).
    #[allow(clippy::too_many_arguments)]
    pub fn recall_index_at(
        &self,
        query: &str,
        top_k: i64,
        namespaces: Option<&[String]>,
        project_filter: Option<&str>,
        snippet_length: i64,
        expand_queries: Option<bool>,
        domain_filter: Option<&DomainFilter>,
        as_of: AsOf,
    ) -> Result<Value> {
        let top_k = top_k.clamp(1, MAX_TOP_K);
        Self::validate_recall_namespaces(namespaces)?;
        let (projects, notice, empty_scope) =
            self.resolve_recall_scope(project_filter, domain_filter)?;
        if empty_scope {
            return Ok(json!({
                "results": [],
                "token_estimate": {"index": 0, "full": 0},
                "domain_filter": notice,
            }));
        }
        let snippet_length = snippet_length.clamp(50, 500) as usize;
        let results = self.recall_results_at(
            query,
            namespaces,
            Some(top_k),
            &projects,
            None,
            expand_queries,
            as_of,
        )?;

        let mut output = Vec::new();
        let (mut full_tokens, mut index_tokens) = (0usize, 0usize);
        for r in &results {
            let length = r.content.chars().count();
            let estimate = length / 4;
            full_tokens += estimate;
            let mut snippet = take_chars(&r.content, snippet_length);
            if length > snippet_length {
                snippet.push_str("...");
            }
            let mut e = Map::new();
            e.insert("key".into(), r.key.as_str().into());
            e.insert("namespace".into(), r.namespace.as_str().into());
            e.insert("snippet".into(), snippet.as_str().into());
            e.insert("score".into(), json!(r.adjusted_score));
            e.insert("similarity".into(), json!(round_to(r.score, 4)));
            e.insert("estimated_tokens".into(), estimate.into());
            if let Some(p) = nonempty(&r.project) {
                e.insert("project".into(), p.into());
            }
            if r.result_type != "memory" {
                e.insert("result_type".into(), r.result_type.into());
            }
            if r.weak_match {
                e.insert("weak_match".into(), true.into());
            }
            if tags_truthy(&r.tags) {
                e.insert("tags".into(), r.tags.clone());
            }
            if r.reinstate_candidate {
                e.insert("reinstate_candidate".into(), true.into());
            }
            if let Some(l) = nonempty(&r.licence) {
                e.insert("licence".into(), l.into());
            }
            if let Some(p) = nonempty(&r.provenance) {
                e.insert("provenance".into(), p.into());
            }
            if r.result_type != "abandoned_warning" {
                e.insert("trust".into(), r.trust.as_str().into());
            }
            if let Some(caveat) = r.caveat {
                e.insert("caveat".into(), caveat.into());
            }
            if !r.replaces.is_empty() {
                let keys: Vec<Value> = r.replaces.iter().map(|x| x["key"].clone()).collect();
                e.insert("replaces".into(), keys.into());
            }
            insert_intervals(&mut e, r);
            index_tokens += snippet.chars().count() / 4 + 10;
            output.push(Value::Object(e));
        }

        let mut payload = Map::new();
        let notice_for_licence = licence_notice(&output);
        payload.insert("results".into(), Value::Array(output));
        payload.insert(
            "token_estimate".into(),
            json!({"index": index_tokens, "full": full_tokens}),
        );
        if let Some(n) = notice_for_licence {
            payload.insert("licence_notice".into(), n);
        }
        if let Some(n) = notice {
            payload.insert("domain_filter".into(), n);
        } else if let Some(d) = domain_filter.filter(|d| !d.is_empty() && !projects.is_empty()) {
            payload.insert(
                "domain_filter".into(),
                json!({"domain_filter": d.as_list(), "applied": true, "projects": projects}),
            );
        }
        Ok(Value::Object(payload))
    }

    pub fn recall_detail(&self, keys: &[String]) -> Result<Value> {
        let keys: Vec<String> = keys
            .iter()
            .take(MAX_TOP_K as usize)
            .filter(|k| k.starts_with("mem:"))
            .cloned()
            .collect();
        if keys.is_empty() {
            return Ok(json!([]));
        }
        let rows = self.store.get_multi(&keys)?;
        let mut output = Vec::new();
        for (key, row) in keys.iter().zip(rows) {
            let Some(data) = row else {
                output.push(json!({"key": key, "status": "not_found"}));
                continue;
            };
            let namespace = key.split(':').nth(1).unwrap_or("unknown");
            let mut e = Map::new();
            e.insert("key".into(), key.as_str().into());
            e.insert(
                "content".into(),
                data.get("content").map_or("", String::as_str).into(),
            );
            e.insert("namespace".into(), namespace.into());
            e.insert(
                "state".into(),
                data.get("state").map_or("active", String::as_str).into(),
            );
            // By key is how to look at a rejected or superseded memory
            // (#24), so it says what it is.
            e.insert("trust".into(), omnimem_store::trust_of(&data).into());
            if let Some(caveat) = crate::propose::caveat(&data) {
                e.insert("caveat".into(), caveat.into());
            }
            if let Some(winner) = data.get("superseded_by").filter(|w| !w.is_empty()) {
                e.insert("superseded_by".into(), winner.as_str().into());
            }
            crate::validity::insert_times(&mut e, &data);
            if let Some(p) = data.get("project").filter(|p| !p.is_empty()) {
                e.insert("project".into(), p.as_str().into());
            }
            if let Some(tags) = data
                .get("tags")
                .filter(|t| !t.is_empty())
                .and_then(|t| serde_json::from_str::<Value>(t).ok())
                .filter(tags_truthy)
            {
                e.insert("tags".into(), tags);
            }
            if let Some(url) = data.get("source_url").filter(|u| !u.is_empty()) {
                e.insert("source_url".into(), url.as_str().into());
            }
            e.extend(classification_fields(&data, namespace, Some(key)));
            for name in ["breakthrough", "lesson"] {
                if let Some(v) = data.get(name).filter(|v| !v.is_empty()) {
                    e.insert(name.into(), v.as_str().into());
                }
            }
            if let Some(effort) = data
                .get("effort_score")
                .filter(|v| !v.is_empty())
                .and_then(|v| v.trim().parse::<f64>().ok())
            {
                e.insert("effort_score".into(), (effort as i64).into());
            }
            if let Some(outcome) = data.get("outcome").filter(|v| !v.is_empty()) {
                e.insert("outcome".into(), outcome.as_str().into());
            }
            output.push(Value::Object(e));
        }
        Ok(Value::Array(output))
    }

    /// Recall with the default namespaces, for the key-or-query lifecycle
    /// tools. Only real memories that the query closely matches are targets:
    /// an abandoned warning carries the key of the memory that logged it and
    /// a reinstate candidate a synthetic score, and neither was chosen by
    /// similarity to the query.
    ///
    /// An exact identifier in the query (an email, a key, a code, a name
    /// in a CJK script) is also near-exact text, however little else of the
    /// memory the query repeats: every memory containing one as a whole
    /// token is a target too, ignoring case. So "alice@acme.io" reaches
    /// "Customer ALICE@ACME.IO subscribed" but not "alice@acme.io.uk".
    ///
    /// Also returns the nearest miss from the same recall, for the reply to
    /// give when nothing is acted on, so that reply doesn't run (and log) a
    /// second recall of the same query.
    fn query_targets(&self, query: &str) -> Result<(Vec<QueryTarget>, Option<Value>)> {
        let hits = self.query_hits(query)?;
        let nearest = nearest_miss(&hits);
        let mut targets: Vec<QueryTarget> = hits
            .into_iter()
            .filter(|r| !r.reinstate_candidate && r.score > QUERY_TARGET_MIN_SCORE)
            .map(|r| QueryTarget {
                key: r.key,
                state: r.state,
                content: r.content,
            })
            .collect();
        // Every identifier the query names must be in the memory, so
        // "case_id 12345" doesn't also reach "case_id 123456" through the
        // shared "case_id". The rarest-looking (longest) one finds the rows.
        let mut idents = query_identifiers(query);
        idents.sort_by_key(|i| std::cmp::Reverse(i.chars().count()));
        if let Some(first) = idents.first() {
            for key in self
                .store
                .keys_containing(&WRITABLE, first, MAX_IDENTIFIER_TARGETS)?
            {
                if targets.iter().any(|t| t.key == key) {
                    continue;
                }
                let Some(row) = self.store.get(&key)?.filter(|d| !d.is_empty()) else {
                    continue;
                };
                let content = row.get("content").cloned().unwrap_or_default();
                if !idents.iter().all(|i| contains_token(&content, i)) {
                    continue;
                }
                targets.push(QueryTarget {
                    key,
                    state: row.get("state").cloned().unwrap_or_else(|| "active".into()),
                    content,
                });
            }
        }
        Ok((targets, nearest))
    }

    /// The top recall hits for a query with abandoned warnings removed: they
    /// are not memories, whatever key they carry.
    fn query_hits(&self, query: &str) -> Result<Vec<RecallResult>> {
        Ok(self
            .recall_results(query, None, Some(3), &[], None, None)?
            .into_iter()
            .filter(|r| r.result_type != "abandoned_warning")
            .collect())
    }

    /// `{"affected": [...]}`, with the nearest miss when a query matched
    /// nothing (`nearest` is `None` for a key).
    fn affected_reply(affected: Vec<Value>, nearest: Option<Value>) -> Value {
        let mut reply = json!({"affected": affected});
        if reply["affected"].as_array().is_some_and(Vec::is_empty)
            && let Some(nearest) = nearest
        {
            reply["nearest"] = nearest;
        }
        reply
    }

    pub fn deprioritise(
        &self,
        key_or_query: &str,
        reason: &str,
        hints: Option<&[String]>,
    ) -> Result<Value> {
        validate_text("reason", reason, MAX_SHORT_TEXT)?;
        let hints = hints
            .filter(|h| !h.is_empty())
            .map(validate_reinstate_hints)
            .transpose()?;
        let mut affected = Vec::new();
        let mut nearest = None;
        if key_or_query.starts_with("mem:") {
            validate_writable_key(key_or_query, "deprioritise")?;
            affected.push(Value::Object(self.transition(
                key_or_query,
                MemoryState::Deprioritised,
                Some(reason),
            )?));
            if let Some(hints) = &hints {
                self.add_reinstate_hints(key_or_query, hints)?;
            }
        } else {
            let (targets, miss) = self.query_targets(key_or_query)?;
            nearest = miss;
            for r in targets {
                if r.state == "active" {
                    // A fact whose source matched first has already gone
                    // with it, so its own transition is refused.
                    match self.transition(&r.key, MemoryState::Deprioritised, Some(reason)) {
                        Ok(t) => affected.push(Value::Object(t)),
                        Err(EngineError::Invalid(e)) => {
                            warn!(key = %r.key, error = %e, "cannot deprioritise");
                            continue;
                        }
                        Err(e) => return Err(e),
                    }
                    if let Some(hints) = &hints {
                        self.add_reinstate_hints(&r.key, hints)?;
                    }
                }
            }
        }
        Ok(Self::affected_reply(affected, nearest))
    }

    pub fn archive(&self, key_or_query: &str, reason: Option<&str>) -> Result<Value> {
        if let Some(reason) = reason {
            validate_text("reason", reason, MAX_SHORT_TEXT)?;
        }
        let mut affected = Vec::new();
        let mut nearest = None;
        if key_or_query.starts_with("mem:") {
            validate_writable_key(key_or_query, "archive")?;
            affected.push(Value::Object(self.transition(
                key_or_query,
                MemoryState::Archived,
                reason,
            )?));
        } else {
            let (targets, miss) = self.query_targets(key_or_query)?;
            nearest = miss;
            for r in targets {
                match self.transition(&r.key, MemoryState::Archived, reason) {
                    Ok(t) => affected.push(Value::Object(t)),
                    Err(EngineError::Invalid(e)) => {
                        warn!(key = %r.key, error = %e, "cannot archive");
                    }
                    Err(e) => return Err(e),
                }
            }
        }
        Ok(Self::affected_reply(affected, nearest))
    }

    fn clear_deprioritisation(&self, key: &str) -> Result<()> {
        let fields = Fields::from([
            ("deprioritised_reason".to_owned(), String::new()),
            ("surface_score".to_owned(), "1.0".to_owned()),
        ]);
        Ok(self.store.set_fields(key, &fields)?)
    }

    pub fn reinstate(&self, key_or_query: &str) -> Result<Value> {
        let mut affected = Vec::new();
        if key_or_query.starts_with("mem:") {
            validate_writable_key(key_or_query, "reinstate")?;
            let t = self.transition(key_or_query, MemoryState::Active, None)?;
            self.clear_deprioritisation(key_or_query)?;
            affected.push(Value::Object(t));
        } else {
            // A reinstate candidate is what this tool exists to bring back,
            // so hint matches count alongside close similarity.
            for r in self.query_hits(key_or_query)? {
                if matches!(r.state.as_str(), "deprioritised" | "archived")
                    && (r.reinstate_candidate || r.score > QUERY_TARGET_MIN_SCORE)
                {
                    match self.transition(&r.key, MemoryState::Active, None) {
                        Ok(t) => {
                            self.clear_deprioritisation(&r.key)?;
                            affected.push(Value::Object(t));
                        }
                        Err(EngineError::Invalid(e)) => {
                            warn!(key = %r.key, error = %e, "cannot reinstate");
                        }
                        Err(e) => return Err(e),
                    }
                }
            }
        }
        Ok(json!({"affected": affected}))
    }

    pub fn forget(&self, key_or_query: &str, confirm: bool) -> Result<Value> {
        let mut targets: Vec<(String, String)> = Vec::new();
        let mut nearest = None;
        if key_or_query.starts_with("mem:") {
            validate_writable_key(key_or_query, "forget")?;
            if let Some(data) = self.store.get(key_or_query)?.filter(|d| !d.is_empty()) {
                let content = data.get("content").map_or("", String::as_str);
                targets.push((key_or_query.to_owned(), take_chars(content, 80)));
            }
        } else {
            let (found, miss) = self.query_targets(key_or_query)?;
            nearest = miss;
            for r in found {
                targets.push((r.key.clone(), take_chars(&r.content, 80)));
            }
        }
        if targets.is_empty() {
            let mut reply = json!({"status": "not_found"});
            if let Some(nearest) = nearest {
                reply["nearest"] = nearest;
            }
            return Ok(reply);
        }
        if !confirm {
            let preview: Vec<Value> = targets
                .iter()
                .map(|(k, c)| json!({"key": k, "content": c}))
                .collect();
            return Ok(json!({
                "status": "preview",
                "targets": preview,
                "hint": "Nothing deleted yet. Call forget again with confirm=true to delete these, or deprioritise to stop them surfacing instead.",
            }));
        }
        let mut deleted = Vec::new();
        let _audit = audit_op(Op::new("forget").at(AuditLevel::Lifecycle));
        for (key, _) in &targets {
            if self.transition(key, MemoryState::Deleted, None).is_err() {
                self.store.delete(key)?;
            }
            deleted.push(key.clone());
        }
        self.invalidate_abandoned_cache();
        Ok(json!({"status": "deleted", "deleted_keys": deleted}))
    }

    pub fn suppress_topic(&self, topic: &str, reason: Option<&str>) -> Result<Value> {
        let trimmed = topic.trim();
        if trimmed.is_empty() {
            return Err(invalid("Topic cannot be empty"));
        }
        // A one- or two-character topic matches inside almost every word and
        // would hide most of the store from recall.
        if trimmed.chars().count() < MIN_TOPIC_CHARS {
            return Err(invalid(format!(
                "Topic too short (min {MIN_TOPIC_CHARS} characters)"
            )));
        }
        if trimmed.chars().count() > MAX_TOPIC_CHARS {
            return Err(invalid(format!(
                "Topic too long (max {MAX_TOPIC_CHARS} characters)"
            )));
        }
        if trimmed.chars().any(char::is_control) {
            return Err(invalid("Topic contains control characters"));
        }
        if let Some(reason) = reason {
            validate_text("reason", reason, MAX_SHORT_TEXT)?;
        }
        let topic_key = trimmed.to_lowercase();
        let _audit = audit_op(Op::new("suppress").at(AuditLevel::Lifecycle).reason(reason));
        self.store
            .set_add(SUPPRESSED_KEY, std::slice::from_ref(&topic_key))?;
        // A new reason replaces the old one; suppressing again without one
        // leaves what was said before standing.
        if let Some(reason) = reason.filter(|r| !r.is_empty()) {
            self.store.hash_set(
                SUPPRESSED_REASONS_KEY,
                &Fields::from([(topic_key, reason.to_owned())]),
            )?;
        }
        info!(topic, "suppressed topic");
        let mut m = Map::new();
        m.insert("topic".into(), topic.into());
        m.insert("reason".into(), reason.map_or(Value::Null, Value::from));
        Ok(compact(m))
    }

    pub fn unsuppress_topic(&self, topic: &str) -> Result<Value> {
        let topic_key = topic.to_lowercase();
        let _audit = audit_op(Op::new("unsuppress").at(AuditLevel::Lifecycle));
        self.store
            .set_remove(SUPPRESSED_KEY, std::slice::from_ref(&topic_key))?;
        self.store
            .hash_delete_fields(SUPPRESSED_REASONS_KEY, &[topic_key.as_str()])?;
        Ok(json!({"topic": topic}))
    }

    pub fn list_suppressions(&self) -> Result<Value> {
        let topics = self.suppressed_topics()?;
        let mut m = Map::new();
        // Added in 7.0.6, and only when a topic has a reason, so the 6.x
        // shape is untouched until one is given. Keyed by the topics listed.
        let reasons = self
            .store
            .hash_get_all(SUPPRESSED_REASONS_KEY)?
            .unwrap_or_default();
        let reasons: Map<String, Value> = reasons
            .into_iter()
            .filter(|(topic, reason)| topics.contains(topic) && !reason.is_empty())
            .map(|(topic, reason)| (topic, reason.into()))
            .collect();
        m.insert("suppressed_topics".into(), json!(topics));
        if !reasons.is_empty() {
            m.insert("reasons".into(), reasons.into());
        }
        Ok(Value::Object(m))
    }

    pub fn find_duplicates(
        &self,
        namespace: &str,
        threshold: Option<f64>,
        project_filter: Option<&str>,
    ) -> Result<Value> {
        validate_namespace(namespace)?;
        let project_filter = project_filter.filter(|p| !p.is_empty());
        validate_project_name(project_filter)?;
        let ns: Namespace = namespace.parse().map_err(|e| invalid(format!("{e}")))?;
        let clusters = self.find_all_duplicates(ns, threshold, project_filter)?;
        Ok(json!({"namespace": namespace, "clusters": clusters}))
    }

    /// Store and model status. 6.x reported Valkey connectivity and index
    /// drift; there is no separate index to drift from the data any more.
    pub fn health(&self) -> Result<Value> {
        let mut records = Map::new();
        let mut vectors = Map::new();
        for (ns, count) in self.store.count_all_records()? {
            records.insert(ns.as_str().into(), count.into());
            vectors.insert(ns.as_str().into(), self.store.vector_count(ns).into());
        }
        Ok(json!({
            "database_connected": true,
            "records": records,
            "vectors": vectors,
            "model_loaded": true,
            "uptime_seconds": round_to(self.started.elapsed().as_secs_f64(), 1),
        }))
    }

    pub fn queue_status(&self) -> Result<Value> {
        Ok(json!({"pending": self.store.enrichment_pending()?}))
    }

    fn backup_path(&self, filename: &str) -> std::result::Result<PathBuf, String> {
        if filename.is_empty() {
            return Err("Filename cannot be empty".into());
        }
        if !SAFE_FILENAME_RE.is_match(filename) {
            return Err("Invalid filename. Only alphanumeric characters, underscores, hyphens, and dots are allowed, and the file must end in .json".into());
        }
        if filename.len() > 255 {
            return Err("Filename too long (max 255 characters)".into());
        }
        Ok(self.config.backup_dir.join(filename))
    }

    /// `dump_to_file` as the MCP tool runs it: memories only, the 6.x shape.
    pub fn dump_to_file(&self, filename: Option<&str>) -> Result<Value> {
        self.dump_to_file_with_feeds(filename, false)
    }

    /// A backup, carrying the reading list too when `include_feeds` is set
    /// and the engine knows where `feeds.yml` is. A reading list that can't
    /// be read fails the backup rather than quietly leaving it out.
    pub fn dump_to_file_with_feeds(
        &self,
        filename: Option<&str>,
        include_feeds: bool,
    ) -> Result<Value> {
        self.dump_to_file_with(filename, include_feeds, false)
    }

    /// [`Engine::dump_to_file_with_feeds`], and the audit log too when
    /// `include_audit` is set. Only asked for, never by default: the log can
    /// be large and at the `full` level it holds memory text.
    pub fn dump_to_file_with(
        &self,
        filename: Option<&str>,
        include_feeds: bool,
        include_audit: bool,
    ) -> Result<Value> {
        let filename = filename.map_or_else(
            || {
                format!(
                    "memory_backup_{}.json",
                    Local::now().format("%Y%m%d_%H%M%S")
                )
            },
            str::to_owned,
        );
        let path = match self.backup_path(&filename) {
            Ok(p) => p,
            Err(message) => return Ok(json!({"status": "error", "message": message})),
        };
        let mut dump = self.store.dump()?;
        if include_feeds && let Some(feeds_path) = &self.config.feeds_path {
            match crate::feeds_file::load(feeds_path) {
                Ok(feeds) => dump.feeds = Some(feeds.into_iter().map(Value::Object).collect()),
                Err(problem) => {
                    warn!(error = %problem, "could not read the reading list for a backup");
                    return Ok(json!({"status": "error", "message": problem}));
                }
            }
        }
        if include_audit {
            dump.audit = Some(self.store.export_audit()?);
        }
        if let Err(e) = omnimem_store::write_backup(&path, &dump) {
            warn!(error = %e, "failed to write backup file");
            return Ok(json!({"status": "error", "message": "Failed to write backup file"}));
        }
        info!(path = %path.display(), keys = dump.data.len(), "backup written");
        let mut result = json!({
            "filename": filename,
            "path": path.display().to_string(),
            "total_keys": dump.data.len(),
        });
        if let Some(feeds) = &dump.feeds {
            result["feeds"] = json!(feeds.len());
        }
        if let Some(audit) = &dump.audit {
            result["audit"] = json!(audit.len());
        }
        Ok(result)
    }

    pub fn restore_from_file(&self, filename: &str, dry_run: bool) -> Result<Value> {
        let error = |message: &str| Ok(json!({"status": "error", "message": message}));
        let path = match self.backup_path(filename) {
            Ok(p) => p,
            Err(message) => return error(&message),
        };
        let Ok(meta) = fs::metadata(&path) else {
            return error("Backup file not found");
        };
        if meta.len() > MAX_BACKUP_FILE_SIZE {
            return error(&format!(
                "Backup file too large ({} MB). Maximum is {} MB.",
                meta.len() / 1024 / 1024,
                MAX_BACKUP_FILE_SIZE / 1024 / 1024
            ));
        }
        let Ok(raw) = fs::read_to_string(&path) else {
            return error("Failed to read backup file");
        };
        let Ok(value) = serde_json::from_str::<Value>(&raw) else {
            return error("Invalid JSON");
        };
        if !value.is_object() {
            return error("Invalid backup format");
        }
        if value.get("data").is_some_and(|d| !d.is_object()) {
            return error("Invalid backup data format");
        }
        if value
            .get("feeds")
            .is_some_and(|f| !f.is_array() && !f.is_null())
        {
            return error("Invalid backup feeds format");
        }
        if value
            .get("audit")
            .is_some_and(|a| !a.is_array() && !a.is_null())
        {
            return error("Invalid backup audit format");
        }
        if value
            .get("daydream")
            .is_some_and(|d| !d.is_object() && !d.is_null())
        {
            return error("Invalid backup daydream format");
        }
        let backup = BackupFile::from_value(value).unwrap_or(BackupFile {
            metadata: Value::Null,
            data: Map::new(),
            feeds: None,
            audit: None,
            daydream: None,
        });
        if let Some(bad) = backup
            .data
            .keys()
            .find(|k| !BACKUP_PREFIXES.iter().any(|p| k.starts_with(p)))
        {
            return error(&format!(
                "Backup contains invalid key prefix: {}",
                take_chars(bad, 50)
            ));
        }
        if dry_run {
            let metadata = if backup.metadata.is_null() {
                json!({})
            } else {
                backup.metadata.clone()
            };
            let mut result = json!({
                "status": "dry_run",
                "total_keys_in_backup": backup.data.len(),
                "metadata": metadata,
            });
            if let Some(feeds) = &backup.feeds {
                result["feeds_in_backup"] = json!(feeds.len());
            }
            if let Some(audit) = &backup.audit {
                result["audit_in_backup"] = json!(audit.len());
            }
            if let Some(daydream) = &backup.daydream {
                let count = |name: &str| {
                    daydream
                        .get(name)
                        .and_then(Value::as_array)
                        .map_or(0, Vec::len)
                };
                result["daydream_in_backup"] = json!({
                    "sessions": count("sessions"),
                    "sources": count("sources"),
                    "scrub_rules": count("scrub_rules"),
                });
            }
            return Ok(result);
        }
        let report =
            match self
                .store
                .restore_backup(&backup, Some(self.embedder.as_ref()), &mut |_, _| {})
            {
                Ok(r) => r,
                Err(e) => {
                    warn!(error = %e, "restore failed");
                    return error("Restore operation failed");
                }
            };
        if let Err(e) = crate::projects::migrate_project_domains(&self.store) {
            tracing::warn!(error = %e, "could not seed project domains after restore");
        }
        self.invalidate_abandoned_cache();
        self.invalidate_domain_cache();
        let mut result = json!({
            "status": "restored",
            "restored_keys": report.memories + report.other_records + report.sets,
            "skipped_keys": report.skipped_older + report.skipped_invalid + report.skipped_expired,
            "re_embedded": report.embedded,
            "filename": filename,
        });
        // #39: said only when it happened, so an ordinary restore's result
        // is the 6.x one.
        if report.trust_kept > 0 {
            result["trust_kept"] = report.trust_kept.into();
        }
        if report.trust_capped > 0 {
            result["trust_capped"] = report.trust_capped.into();
        }
        // Only a backup that carries feeds adds anything here, so a 6.x
        // backup's result is exactly what 6.x returned.
        if let Some(feeds) = &backup.feeds {
            result["feeds"] = self.restore_feeds(feeds);
        }
        if let Some(rows) = &backup.audit {
            // Rows already in the log are skipped, so restoring twice, or
            // onto the store the backup came from, adds nothing.
            match self.store.merge_audit(rows) {
                Ok((added, skipped)) => {
                    result["audit"] = json!({"added": added, "already_present": skipped});
                }
                Err(e) => {
                    warn!(error = %e, "could not restore the audit log");
                    result["audit"] = json!({"error": "could not restore the audit log"});
                }
            }
        }
        if let Some(section) = &backup.daydream {
            // Through the gate: a backup is a file, and nothing in it is
            // taken as already scrubbed. Only a backup that carries the
            // section adds anything here.
            let restored = self.scrub_gate().and_then(|gate| {
                Ok(self.store.restore_daydream(
                    section,
                    &gate,
                    self.config.transcript_retention_days,
                )?)
            });
            match restored {
                Ok(report) => result["daydream"] = json!(report),
                Err(e) => {
                    warn!(error = %e, "could not restore the session log index");
                    result["daydream"] =
                        json!({"error": "could not restore the session log index"});
                }
            }
        }
        Ok(result)
    }

    /// Merge a backup's feeds into the reading list (see
    /// [`crate::feeds_file::merge`]) and mirror the list for the skill
    /// compiler. The memories are already restored, so a problem here is
    /// reported in the result rather than failing the restore.
    fn restore_feeds(&self, feeds: &[Value]) -> Value {
        let Some(path) = &self.config.feeds_path else {
            return json!({"status": "skipped", "in_backup": feeds.len(),
                "message": "This install has no reading list to restore feeds into"});
        };
        let existing = match crate::feeds_file::load(path) {
            Ok(existing) => existing,
            Err(problem) => {
                warn!(error = %problem, "could not read the reading list to restore feeds");
                return json!({"status": "error", "in_backup": feeds.len(), "message": problem});
            }
        };
        let (merged, merge) = crate::feeds_file::merge(&existing, feeds);
        if merge.added > 0 {
            if let Err(problem) = crate::feeds_file::save(path, &merged) {
                warn!(error = %problem, "could not write the restored feeds");
                return json!({"status": "error", "in_backup": feeds.len(), "message": problem});
            }
            let values: Vec<Value> = merged.into_iter().map(Value::Object).collect();
            if let Err(e) = self.sync_feed_influences(&values) {
                warn!(error = %e, "could not mirror feed influence after a restore");
            }
            info!(added = merge.added, "restored feeds into the reading list");
        }
        let mut result = json!(merge);
        result["status"] = json!("restored");
        result
    }

    pub fn list_backups(&self) -> Result<Value> {
        let dir: &Path = &self.config.backup_dir;
        let Ok(entries) = fs::read_dir(dir) else {
            return Ok(json!({"backups": []}));
        };
        let mut backups: Vec<(String, Value)> = entries
            .filter_map(std::result::Result::ok)
            .filter(|e| e.path().extension().is_some_and(|x| x == "json") && e.path().is_file())
            .filter_map(|e| {
                let meta = e.metadata().ok()?;
                let created = meta
                    .modified()
                    .ok()
                    .map(|t| {
                        DateTime::<Utc>::from(t)
                            .format("%Y-%m-%dT%H:%M:%SZ")
                            .to_string()
                    })
                    .unwrap_or_default();
                Some((
                    created.clone(),
                    json!({
                        "filename": e.file_name().to_string_lossy(),
                        "size_kb": round_to(meta.len() as f64 / 1024.0, 2),
                        "created_at": created,
                    }),
                ))
            })
            .collect();
        backups.sort_by(|a, b| b.0.cmp(&a.0));
        Ok(json!({"backups": backups.into_iter().map(|(_, v)| v).collect::<Vec<_>>()}))
    }
}

/// The `classification` object an enrichment job carries: licence fields
/// then provenance, as 6.x's payload dict was ordered.
fn classification_payload(licence: &Fields, provenance: &str) -> Value {
    let mut m = Map::new();
    m.insert("licence".into(), licence["licence"].as_str().into());
    if let Some(note) = licence.get("licence_note") {
        m.insert("licence_note".into(), note.as_str().into());
    }
    m.insert("provenance".into(), provenance.into());
    Value::Object(m)
}

#[cfg(test)]
mod identifier_tests {
    use super::{contains_token, query_identifiers};

    #[test]
    fn identifiers_are_emails_keys_codes_and_cjk_names() {
        assert_eq!(query_identifiers("alice@acme.io"), ["alice@acme.io"]);
        assert_eq!(
            query_identifiers("purge api_key_v1_abc123."),
            ["api_key_v1_abc123"]
        );
        assert_eq!(query_identifiers("verification code 12345"), ["12345"]);
        assert_eq!(query_identifiers("customer Zhang Wei aka 张伟"), ["张伟"]);
        assert!(query_identifiers("my 2024 plans for the garden").is_empty());
        assert_eq!(query_identifiers("+1-555-123-4567"), ["1-555-123-4567"]);
        assert_eq!(query_identifiers("case 2024-1001"), ["2024-1001"]);
        assert!(query_identifiers("everything about Frank the engineer").is_empty());
    }

    #[test]
    fn a_token_match_respects_identifier_boundaries() {
        assert!(contains_token(
            "Customer ALICE@ACME.IO subscribed.",
            "alice@acme.io"
        ));
        assert!(contains_token("Ends with alice@acme.io.", "alice@acme.io"));
        assert!(!contains_token(
            "Customer alice.smith@acme.io",
            "alice@acme.io"
        ));
        assert!(!contains_token(
            "User bob@example.com.uk sent",
            "bob@example.com"
        ));
        assert!(!contains_token("key api_key_v10 rotated", "api_key_v1"));
        assert!(contains_token("Customer 张伟 placed an order", "张伟"));
        assert!(contains_token(
            "Phone +1-555-123-4567 on file",
            "1-555-123-4567"
        ));
        assert!(!contains_token(
            "Case number 2024-10012 opened",
            "2024-1001"
        ));
    }

    #[test]
    fn names_in_kana_hangul_and_compatibility_ideographs_are_identifiers() {
        assert_eq!(query_identifiers("forget 김철수"), ["김철수"]);
        assert_eq!(query_identifiers("たなか さん"), ["たなか", "さん"]);
        assert_eq!(
            query_identifiers("customer \u{F900}\u{F901}"),
            ["\u{F900}\u{F901}"]
        );
        // One character is not a name, and a mixed token is not a CJK one.
        assert!(query_identifiers("the 金 account").is_empty());
        assert!(query_identifiers("ab김철").is_empty());
        // Each identifier once, however often the query repeats it.
        assert_eq!(
            query_identifiers("api_key api_key and API_KEY"),
            ["api_key"]
        );
        assert!(query_identifiers("a@b").is_empty(), "too short to be one");
    }

    #[test]
    fn a_token_is_found_at_the_end_of_the_text_and_past_a_near_miss() {
        assert!(contains_token("write to alice@acme.io", "alice@acme.io"));
        assert!(contains_token(
            "malice@acme.io is not alice@acme.io",
            "alice@acme.io"
        ));
        assert!(contains_token(
            "alice@acme.io.uk moved, alice@acme.io stayed.",
            "alice@acme.io"
        ));
        assert!(!contains_token("only malice@acme.io here", "alice@acme.io"));
        // A CJK name has no word boundaries to respect.
        assert!(contains_token("顧客張偉さんからの注文", "張偉"));
        assert!(!contains_token("nothing of the sort", "張偉"));
    }
}
