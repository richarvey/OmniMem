//! The memory engine.
//!
//! Everything the 6.x `memory/` package and `tools/core.py` did above the
//! store: the recall pipeline and its scoring, lifecycle transitions, topic
//! suppression, dedup, the tier-1 contradiction check, chunking, temporal
//! boosts, domain routing, and the core tool behaviours. Ported to keep the
//! Python's results, including the order of fields in what a tool returns,
//! because agents already read those shapes.
//!
//! Tool methods return `serde_json::Value` shaped exactly as 6.x returned
//! its dicts. Bad input is an [`EngineError::Invalid`] whose message is what
//! the Python raised as a `ValueError`.

mod audit;
mod audit_log;
mod briefing;
mod chunking;
pub mod classification;
mod compiler;
mod config;
mod conflicts;
pub use conflicts::BulkSettle;
mod contradiction;
pub mod daydream;
mod dedup;
pub mod domains;
mod error;
mod experience;
pub mod feeds;
pub mod feeds_file;
mod gate;
mod knowledge;
mod lifecycle;
mod lineage;
mod llm;
pub mod logs;
mod maintenance;
mod options;
mod projects;
pub mod propose;
pub mod pyfmt;
mod recall;
pub mod release;
mod resolution;
mod skill_scan;
mod skill_tools;
pub mod skills;
mod tags;
mod temporal;
mod tools;
pub mod transfer;
pub mod trust;
pub mod validity;

pub use llm::ExtractedFact;

/// How much of each side a listed contradiction pair carries, and how much
/// of each copy a duplicate cluster does: the panel's templates read these
/// to know when a preview was cut.
pub const PAIR_PREVIEW_CHARS: usize = 150;
pub const CLUSTER_PREVIEW_CHARS: usize = 200;
pub use projects::{Suggestion, migrate_project_domains};

use std::collections::BTreeMap;
use std::sync::{Arc, Mutex};
use std::time::Instant;

use omnimem_core::{LanguageModel, TextEmbedder};
use omnimem_store::Store;

pub use audit_log::{change_summary, parse_when};
pub use compiler::{ProposalCheck, SkillReview};
pub use config::{
    DaydreamMode, EngineConfig, EnrichmentTrust, GraveyardScope, HumanApproval,
    audit_level_from_env, parse_transcript_retention, transcript_retention_from_env,
};
pub use dedup::DuplicateMatch;
pub use error::EngineError;
pub use experience::AbandonedWarning;
pub use gate::scrub_gate;
pub use lifecycle::MemoryState;
pub use omnimem_store::AuditLevel;
pub use options::{DocumentOptions, RecallOptions, RememberOptions};
pub use recall::{RecallResult, compute_experience_weight};
pub use resolution::{BulkAccept, Outcome, PENDING_TTL, ResolutionReview, ResolveRequest, Retire};
pub use tools::DomainFilter;
pub use validity::AsOf;

pub type Result<T, E = EngineError> = std::result::Result<T, E>;

/// Texts per embedding call. The ONNX embedder pads each batch to its
/// longest member, so a batch of a few hundred document chunks would cost
/// memory in proportion; this bounds every caller without each having to
/// chunk for itself.
const EMBED_BATCH: usize = 32;

/// A value cached with the time it was computed.
type Cached<T> = Mutex<Option<(Instant, Arc<T>)>>;

pub struct Engine {
    store: Arc<Store>,
    embedder: Arc<dyn TextEmbedder>,
    llm: Option<Arc<dyn LanguageModel>>,
    config: EngineConfig,
    abandoned: Cached<Vec<recall::AbandonedEntry>>,
    domain_map: Cached<BTreeMap<String, Vec<String>>>,
    started: Instant,
}

impl Engine {
    pub fn new(store: Arc<Store>, embedder: Arc<dyn TextEmbedder>, config: EngineConfig) -> Self {
        store.set_audit_level(config.audit_log);
        Self {
            store,
            embedder,
            config,
            llm: None,
            abandoned: Mutex::new(None),
            domain_map: Mutex::new(None),
            started: Instant::now(),
        }
    }

    pub fn store(&self) -> &Arc<Store> {
        &self.store
    }

    /// The embedder, for what writes memories without going through the
    /// engine (telepathy embeds what it receives with it).
    pub fn embedder(&self) -> &Arc<dyn TextEmbedder> {
        &self.embedder
    }

    pub fn config(&self) -> &EngineConfig {
        &self.config
    }

    /// Turn on the Claude Haiku features: fact extraction, query expansion
    /// and contradiction tier 2. Without a model they degrade as 6.x did
    /// with no API key.
    #[must_use]
    pub fn with_llm(mut self, llm: Arc<dyn LanguageModel>) -> Self {
        self.llm = Some(llm);
        self
    }

    /// The language model, when one is configured.
    pub fn llm(&self) -> Option<&Arc<dyn LanguageModel>> {
        self.llm.as_ref()
    }

    /// The language model, when there is one that can answer `model` (a
    /// model setting naming a provider with no key has none).
    pub fn llm_for(&self, model: &str) -> Option<&Arc<dyn LanguageModel>> {
        self.llm.as_ref().filter(|llm| llm.serves(model))
    }

    /// Unit vectors for `texts`, in order, from the engine's embedder.
    pub fn embed_texts(&self, texts: &[&str]) -> Result<Vec<Vec<f32>>> {
        self.embed_many(texts)
    }

    pub(crate) fn embed(&self, text: &str) -> Result<Vec<f32>> {
        self.embed_many(&[text])?
            .pop()
            .ok_or_else(|| EngineError::Embedding("the embedder returned no vector".into()))
    }

    /// A search query's vector, with the model's query prefix if it has one.
    pub(crate) fn embed_query(&self, query: &str) -> Result<Vec<f32>> {
        let mut vectors = self
            .embedder
            .embed_queries(&[query])
            .map_err(|e| EngineError::Embedding(e.to_string()))?;
        vectors
            .pop()
            .ok_or_else(|| EngineError::Embedding("the embedder returned no vector".into()))
    }

    /// Vectors for `texts`, embedded [`EMBED_BATCH`] at a time.
    pub(crate) fn embed_many(&self, texts: &[&str]) -> Result<Vec<Vec<f32>>> {
        let mut vectors = Vec::with_capacity(texts.len());
        for batch in texts.chunks(EMBED_BATCH) {
            let embedded = self
                .embedder
                .embed_texts(batch)
                .map_err(|e| EngineError::Embedding(e.to_string()))?;
            if embedded.len() != batch.len() {
                return Err(EngineError::Embedding(format!(
                    "asked for {} vectors, got {}",
                    batch.len(),
                    embedded.len()
                )));
            }
            vectors.extend(embedded);
        }
        Ok(vectors)
    }

    /// Drop the cached abandoned-approach list after a write that may change it.
    pub fn invalidate_abandoned_cache(&self) {
        *self
            .abandoned
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner) = None;
    }

    /// Drop the cached domain-to-project map after a project write.
    pub fn invalidate_domain_cache(&self) {
        *self
            .domain_map
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner) = None;
    }
}
