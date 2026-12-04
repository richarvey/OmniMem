//! What a write or a recall says beside its text.
//!
//! `remember`, `remember_document`, `recall` and `recall_index` each take
//! their text and one of these, so a caller names what it sets and leaves the
//! rest to `Default`: `RememberOptions { mode: Some("raw"),
//! ..Default::default() }` rather than eight positional arguments of which
//! five are `None`. The defaults are the MCP tools' own (an episodic memory,
//! five results), except that `recall_index`'s tool asks for ten.

use crate::tools::DomainFilter;
use crate::validity::AsOf;

/// How `remember` stores one memory.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct RememberOptions<'a> {
    /// The project it belongs to.
    pub project: Option<&'a str>,
    pub tags: Option<&'a [String]>,
    /// `episodic` (the default), `knowledge`, `preference` or `project`.
    pub namespace: &'a str,
    /// Store it even when a near-duplicate exists.
    pub force: bool,
    /// `full` or `raw`; `None` is `INGEST_MODE`.
    pub mode: Option<&'a str>,
    /// `None` decides from the namespace.
    pub licence: Option<&'a str>,
    /// `None` decides from the namespace.
    pub provenance: Option<&'a str>,
    /// When the claim became true, if not now (#27): a date, a timestamp or
    /// a phrase, read by [`crate::validity::parse_instant`].
    pub valid_from: Option<&'a str>,
    /// When the claim stopped being true, if it has.
    pub valid_to: Option<&'a str>,
}

impl Default for RememberOptions<'_> {
    fn default() -> Self {
        Self {
            project: None,
            tags: None,
            namespace: "episodic",
            force: false,
            mode: None,
            licence: None,
            provenance: None,
            valid_from: None,
            valid_to: None,
        }
    }
}

/// How `remember_document` splits and stores a document. Every chunk gets
/// the same project, tags, namespace and classification.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct DocumentOptions<'a> {
    /// `paragraphs` (the default), `sentences`, `turn_pairs` or
    /// `fixed_tokens`.
    pub chunk_strategy: &'a str,
    /// Words per chunk for `fixed_tokens`.
    pub chunk_size: Option<i64>,
    pub project: Option<&'a str>,
    pub tags: Option<&'a [String]>,
    pub namespace: &'a str,
    pub mode: Option<&'a str>,
    pub licence: Option<&'a str>,
    pub provenance: Option<&'a str>,
}

impl Default for DocumentOptions<'_> {
    fn default() -> Self {
        Self {
            chunk_strategy: "paragraphs",
            chunk_size: None,
            project: None,
            tags: None,
            namespace: "episodic",
            mode: None,
            licence: None,
            provenance: None,
        }
    }
}

/// What `recall` and `recall_index` search, and how many results they keep.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct RecallOptions<'a> {
    /// A ceiling, clamped to 1 through `MAX_TOP_K`, never a quota.
    pub top_k: i64,
    /// `None` searches every namespace.
    pub namespaces: Option<&'a [String]>,
    /// Only this project's memories.
    pub project_filter: Option<&'a str>,
    /// `None` is `QUERY_EXPANSION`.
    pub expand_queries: Option<bool>,
    /// Every project declaring one of these kinds of work.
    pub domain_filter: Option<&'a DomainFilter>,
    /// A point in valid time, record time or both (#28); the default is now.
    pub as_of: AsOf,
}

impl Default for RecallOptions<'_> {
    fn default() -> Self {
        Self {
            top_k: 5,
            namespaces: None,
            project_filter: None,
            expand_queries: None,
            domain_filter: None,
            as_of: AsOf::default(),
        }
    }
}
