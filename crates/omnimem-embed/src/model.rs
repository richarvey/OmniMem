//! Configuration and model file resolution.

use std::env;
use std::fs;
use std::path::{Path, PathBuf};

use serde_json::Value;
use tracing::{info, warn};

use crate::download::{self, Downloader, Fetched};
use crate::engine::Pooling;
use crate::error::EmbedError;

pub const DEFAULT_MODEL: &str = "all-MiniLM-L6-v2";
pub const DEFAULT_ONNX_FILE: &str = "onnx/model.onnx";
/// The sentence-transformers/all-MiniLM-L6-v2 commit the 6.7 numbers were
/// measured against, and the one `reference_vectors.json` was generated from.
pub const DEFAULT_MODEL_REVISION: &str = "1110a243fdf4706b3f48f1d95db1a4f5529b4d41";
pub const DEFAULT_MAX_SEQ_LENGTH: usize = 256;
/// Two special tokens plus at least one token of text.
const MIN_SEQ_LENGTH: usize = 3;

pub(crate) const TOKENIZER_FILE: &str = "tokenizer.json";
const SBERT_CONFIG_FILE: &str = "sentence_bert_config.json";
const POOLING_CONFIG_FILE: &str = "1_Pooling/config.json";
const MODEL_CONFIG_FILE: &str = "config.json";

/// What to load. Mirrors the 6.x environment variables.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct EmbedConfig {
    /// `EMBEDDING_MODEL`: a repo name (bare names live under
    /// `sentence-transformers/`), `owner/name`, or a local directory.
    pub model: String,
    /// `EMBEDDING_ONNX_FILE`
    pub onnx_file: String,
    /// `EMBEDDING_MODEL_REVISION`. `None` means the repo's `main`, except
    /// for the default model, which is pinned.
    pub revision: Option<String>,
    /// `EMBEDDING_MAX_SEQ_LENGTH`; `None` reads the model's own.
    pub max_seq_length: Option<usize>,
    /// `EMBEDDING_THREADS`; `None` leaves ONNX Runtime's default.
    pub threads: Option<usize>,
    /// `EMBEDDING_QUERY_PREFIX`: put before every search query, with a
    /// space between (bge's instruction, e5's `query:`).
    pub query_prefix: Option<String>,
    /// `EMBEDDING_PASSAGE_PREFIX`: put before every text that is stored
    /// (e5's `passage:`). Changing it means re-embedding.
    pub passage_prefix: Option<String>,
}

impl Default for EmbedConfig {
    fn default() -> Self {
        Self {
            model: DEFAULT_MODEL.to_owned(),
            onnx_file: DEFAULT_ONNX_FILE.to_owned(),
            revision: None,
            max_seq_length: None,
            threads: None,
            query_prefix: None,
            passage_prefix: None,
        }
    }
}

impl EmbedConfig {
    pub fn from_env() -> Self {
        let text = |name: &str| {
            omnimem_core::env::var(name)
                .map(|v| v.trim().to_owned())
                .filter(|v| !v.is_empty())
        };
        let number = |name: &str| {
            text(name).and_then(|raw| {
                if let Ok(n) = raw.parse::<usize>() {
                    Some(n)
                } else {
                    warn!("{name}={raw:?} is not a whole number; ignoring it");
                    None
                }
            })
        };
        Self {
            model: text("EMBEDDING_MODEL").unwrap_or_else(|| DEFAULT_MODEL.to_owned()),
            onnx_file: text("EMBEDDING_ONNX_FILE").unwrap_or_else(|| DEFAULT_ONNX_FILE.to_owned()),
            revision: text("EMBEDDING_MODEL_REVISION"),
            max_seq_length: number("EMBEDDING_MAX_SEQ_LENGTH"),
            threads: number("EMBEDDING_THREADS"),
            query_prefix: text("EMBEDDING_QUERY_PREFIX"),
            passage_prefix: text("EMBEDDING_PASSAGE_PREFIX"),
        }
    }

    /// The prefixes a model's card asks for, when no prefix is set: a hint
    /// for the log, never applied on its own, since a passage prefix changes
    /// every stored vector.
    pub fn suggested_prefixes(&self) -> Option<&'static str> {
        let repo = self.repo().to_ascii_lowercase();
        if self.query_prefix.is_some() || self.passage_prefix.is_some() {
            None
        } else if repo.contains("bge-") && repo.contains("-en") {
            Some(
                "EMBEDDING_QUERY_PREFIX=\"Represent this sentence for searching relevant passages:\"",
            )
        } else if repo.contains("e5-") {
            Some("EMBEDDING_QUERY_PREFIX=query: and EMBEDDING_PASSAGE_PREFIX=passage:")
        } else {
            None
        }
    }

    /// `all-MiniLM-L6-v2` becomes `sentence-transformers/all-MiniLM-L6-v2`;
    /// a name with an owner, or a local directory, is used as given.
    pub fn repo(&self) -> String {
        let model = self.model.trim();
        if Path::new(model).is_dir() || model.contains('/') {
            model.to_owned()
        } else {
            format!("sentence-transformers/{model}")
        }
    }

    /// The revision actually fetched: the explicit one, else the pin for
    /// the default model, else `main`.
    pub fn effective_revision(&self) -> String {
        if let Some(rev) = &self.revision {
            return rev.clone();
        }
        let default_repo = Self::default().repo();
        if self.repo() == default_repo {
            DEFAULT_MODEL_REVISION.to_owned()
        } else {
            "main".to_owned()
        }
    }
}

/// Where a model's files live on disk.
pub(crate) struct ModelFiles {
    repo: String,
    root: PathBuf,
}

impl ModelFiles {
    /// A local directory, the cached snapshot, or a fresh download of the
    /// files the engine reads. Downloading needs the network and is skipped
    /// under `HF_HUB_OFFLINE`.
    pub(crate) fn locate(config: &EmbedConfig) -> Result<Self, EmbedError> {
        let repo = config.repo();
        if Path::new(&repo).is_dir() {
            return Ok(Self {
                root: PathBuf::from(&repo),
                repo,
            });
        }
        let revision = config.effective_revision();
        // The revision is joined into cache paths and hub URLs below, so it
        // is checked before either sees it.
        download::check_revision(&revision)?;
        if let Some(snapshot) = hf_snapshot_dir(&repo, &revision) {
            return Ok(Self {
                repo,
                root: snapshot,
            });
        }
        if download::offline() {
            return Err(EmbedError::ModelUnavailable {
                repo,
                file: config.onnx_file.clone(),
                detail: format!(
                    "revision {revision} is not in the Hugging Face cache at {} and HF_HUB_OFFLINE is set",
                    hub_cache_dir().display()
                ),
            });
        }

        let downloader = Downloader::from_env(hub_cache_dir())?;
        let commit = downloader.resolve_commit(&repo, &revision)?;
        info!(%repo, %revision, %commit, "model not cached; downloading");
        for file in [config.onnx_file.as_str(), TOKENIZER_FILE] {
            if matches!(downloader.fetch(&repo, &commit, file)?, Fetched::Absent) {
                return Err(EmbedError::ModelUnavailable {
                    repo,
                    file: file.to_owned(),
                    detail: "the repository has no such file".to_owned(),
                });
            }
        }
        for file in [POOLING_CONFIG_FILE, SBERT_CONFIG_FILE, MODEL_CONFIG_FILE] {
            downloader.fetch(&repo, &commit, file)?;
        }
        let root = hub_cache_dir()
            .join(format!("models--{}", repo.replace('/', "--")))
            .join("snapshots")
            .join(&commit);
        Ok(Self { repo, root })
    }

    pub(crate) fn repo(&self) -> &str {
        &self.repo
    }

    /// The commit this snapshot is, when it lives in the hub cache.
    fn snapshot_commit(&self) -> Option<String> {
        let parent = self.root.parent()?;
        (parent.file_name()? == "snapshots")
            .then(|| {
                self.root
                    .file_name()
                    .map(|n| n.to_string_lossy().into_owned())
            })
            .flatten()
    }

    /// A file the engine can't run without. A cached snapshot missing it
    /// (one filled by the pre-6.7 torch backend holds the weights but not the
    /// ONNX graph) fetches it, unless offline.
    pub(crate) fn required(&self, file: &str) -> Result<PathBuf, EmbedError> {
        let path = self.root.join(file);
        if path.is_file() {
            return Ok(path);
        }
        if let Some(commit) = self.snapshot_commit()
            && !download::offline()
        {
            let downloader = Downloader::from_env(hub_cache_dir())?;
            if let Fetched::Present(fetched) = downloader.fetch(&self.repo, &commit, file)? {
                return Ok(fetched);
            }
        }
        Err(EmbedError::ModelUnavailable {
            repo: self.repo.clone(),
            file: file.to_owned(),
            detail: format!("{} does not exist", path.display()),
        })
    }

    /// A repo config file, or `None` when the repo lacks it or it's unreadable.
    fn optional_json(&self, file: &str) -> Option<Value> {
        let path = self.root.join(file);
        let raw = fs::read_to_string(&path).ok()?;
        match serde_json::from_str::<Value>(&raw) {
            Ok(value) if value.is_object() => Some(value),
            _ => {
                warn!("unreadable {file} for {}; ignoring it", self.repo);
                None
            }
        }
    }

    /// The pooling mode from `1_Pooling/config.json`.
    pub(crate) fn pooling(&self) -> Result<Pooling, EmbedError> {
        let Some(config) = self.optional_json(POOLING_CONFIG_FILE) else {
            warn!(
                "no {POOLING_CONFIG_FILE} for {}; assuming mean pooling",
                self.repo
            );
            return Ok(Pooling::Mean);
        };
        let known = [
            (Pooling::Mean, "pooling_mode_mean_tokens"),
            (Pooling::Cls, "pooling_mode_cls_token"),
            (Pooling::Max, "pooling_mode_max_tokens"),
        ];
        let on = |key: &str| config.get(key).is_some_and(truthy);
        let enabled: Vec<Pooling> = known
            .iter()
            .filter(|(_, key)| on(key))
            .map(|(mode, _)| *mode)
            .collect();
        let mut others: Vec<String> = config
            .as_object()
            .into_iter()
            .flatten()
            .filter(|(key, value)| {
                key.starts_with("pooling_mode_")
                    && truthy(value)
                    && !known.iter().any(|(_, k)| k == key)
            })
            .map(|(key, _)| key.clone())
            .collect();
        others.sort();
        if enabled.len() != 1 || !others.is_empty() {
            let described = if !others.is_empty() {
                format!("{others:?}")
            } else if enabled.is_empty() {
                "no pooling mode at all".to_owned()
            } else {
                format!("{enabled:?}")
            };
            return Err(EmbedError::UnsupportedPooling {
                repo: self.repo.clone(),
                described,
            });
        }
        Ok(enabled[0])
    }

    /// The token cap: the override or the model's own, at least three, and
    /// no more than the graph's position table.
    pub(crate) fn max_seq_length(&self, requested: Option<usize>) -> usize {
        let mut value = match requested {
            Some(n) => n,
            None => self
                .optional_json(SBERT_CONFIG_FILE)
                .and_then(|c| c.get("max_seq_length").and_then(Value::as_u64))
                .map_or(DEFAULT_MAX_SEQ_LENGTH, |n| n as usize),
        };
        if value < MIN_SEQ_LENGTH {
            warn!(
                "max_seq_length {value} is below {MIN_SEQ_LENGTH}; using {DEFAULT_MAX_SEQ_LENGTH}"
            );
            value = DEFAULT_MAX_SEQ_LENGTH;
        }
        let positions = self
            .optional_json(MODEL_CONFIG_FILE)
            .and_then(|c| c.get("max_position_embeddings").and_then(Value::as_u64))
            .unwrap_or(0) as usize;
        if positions > 0 && value > positions {
            warn!("max_seq_length {value} exceeds the model's {positions} positions; clamping");
            value = positions;
        }
        value
    }
}

/// JSON truthiness as Python's `if config.get(key)` sees it.
fn truthy(value: &Value) -> bool {
    match value {
        Value::Null => false,
        Value::Bool(b) => *b,
        Value::Number(n) => n.as_f64().is_some_and(|f| f != 0.0),
        Value::String(s) => !s.is_empty(),
        Value::Array(a) => !a.is_empty(),
        Value::Object(o) => !o.is_empty(),
    }
}

/// The Hugging Face hub cache: `HF_HUB_CACHE`, else `HF_HOME/hub`, else
/// `XDG_CACHE_HOME/huggingface/hub`, else `~/.cache/huggingface/hub`. The two
/// `HF_` settings can come from a settings file, so they're read through
/// `omnimem_core::env`; the other two are the platform's own.
pub(crate) fn hub_cache_dir() -> PathBuf {
    if let Some(dir) = omnimem_core::env::var("HF_HUB_CACHE").filter(|v| !v.is_empty()) {
        return PathBuf::from(dir);
    }
    if let Some(home) = omnimem_core::env::var("HF_HOME").filter(|v| !v.is_empty()) {
        return PathBuf::from(home).join("hub");
    }
    let cache = env::var_os("XDG_CACHE_HOME")
        .filter(|v| !v.is_empty())
        .map(PathBuf::from)
        .or_else(|| env::var_os("HOME").map(|h| PathBuf::from(h).join(".cache")))
        .unwrap_or_else(|| PathBuf::from(".cache"));
    cache.join("huggingface").join("hub")
}

/// `models--{owner}--{name}/snapshots/{commit}`, resolving a branch name
/// through `refs/` the way `huggingface_hub` does.
fn hf_snapshot_dir(repo: &str, revision: &str) -> Option<PathBuf> {
    let base = hub_cache_dir().join(format!("models--{}", repo.replace('/', "--")));
    let direct = base.join("snapshots").join(revision);
    if direct.is_dir() {
        return Some(direct);
    }
    let commit = fs::read_to_string(base.join("refs").join(revision)).ok()?;
    let resolved = base.join("snapshots").join(commit.trim());
    resolved.is_dir().then_some(resolved)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::download::tests::{COMMIT, plain, scratch, serve, serve_logged};
    use crate::test_env::Settings;
    use std::sync::atomic::Ordering;

    #[test]
    fn known_models_suggest_their_prefixes_until_one_is_set() {
        let model = |name: &str| EmbedConfig {
            model: name.into(),
            ..EmbedConfig::default()
        };
        assert!(
            model("BAAI/bge-small-en-v1.5")
                .suggested_prefixes()
                .unwrap()
                .contains("Represent this sentence")
        );
        assert!(
            model("intfloat/e5-small-v2")
                .suggested_prefixes()
                .unwrap()
                .contains("passage:")
        );
        assert_eq!(EmbedConfig::default().suggested_prefixes(), None);
        let set = EmbedConfig {
            query_prefix: Some("query:".into()),
            ..model("intfloat/e5-small-v2")
        };
        assert_eq!(set.suggested_prefixes(), None);
    }

    #[test]
    fn bare_names_resolve_under_sentence_transformers() {
        let config = EmbedConfig {
            model: "all-MiniLM-L6-v2".into(),
            ..EmbedConfig::default()
        };
        assert_eq!(config.repo(), "sentence-transformers/all-MiniLM-L6-v2");
        let owned = EmbedConfig {
            model: "BAAI/bge-small-en".into(),
            ..EmbedConfig::default()
        };
        assert_eq!(owned.repo(), "BAAI/bge-small-en");
    }

    #[test]
    fn only_the_default_model_is_pinned() {
        assert_eq!(
            EmbedConfig::default().effective_revision(),
            DEFAULT_MODEL_REVISION
        );
        let other = EmbedConfig {
            model: "BAAI/bge-small-en".into(),
            ..EmbedConfig::default()
        };
        assert_eq!(other.effective_revision(), "main");
        let explicit = EmbedConfig {
            revision: Some("abc123".into()),
            ..EmbedConfig::default()
        };
        assert_eq!(explicit.effective_revision(), "abc123");
    }

    #[test]
    fn python_truthiness() {
        assert!(truthy(&Value::Bool(true)));
        assert!(!truthy(&Value::Bool(false)));
        assert!(!truthy(&serde_json::json!(0)));
        assert!(truthy(&serde_json::json!(1)));
        assert!(!truthy(&Value::Null));
    }

    fn scratch_model(files: &[(&str, &str)]) -> (tempdir::Dir, ModelFiles) {
        let dir = tempdir::Dir::new();
        for (name, body) in files {
            let path = dir.path().join(name);
            fs::create_dir_all(path.parent().unwrap()).unwrap();
            fs::write(path, body).unwrap();
        }
        let files = ModelFiles {
            repo: "local".into(),
            root: dir.path().to_owned(),
        };
        (dir, files)
    }

    #[test]
    fn pooling_follows_the_model_config() {
        let (_d, files) =
            scratch_model(&[(POOLING_CONFIG_FILE, r#"{"pooling_mode_cls_token": true}"#)]);
        assert_eq!(files.pooling().unwrap(), Pooling::Cls);
        let (_d, files) = scratch_model(&[]);
        assert_eq!(files.pooling().unwrap(), Pooling::Mean);
    }

    #[test]
    fn unsupported_or_ambiguous_pooling_is_refused() {
        let (_d, files) = scratch_model(&[(
            POOLING_CONFIG_FILE,
            r#"{"pooling_mode_weightedmean_tokens": true}"#,
        )]);
        assert!(matches!(
            files.pooling(),
            Err(EmbedError::UnsupportedPooling { .. })
        ));
        let (_d, files) = scratch_model(&[(
            POOLING_CONFIG_FILE,
            r#"{"pooling_mode_mean_tokens": true, "pooling_mode_max_tokens": true}"#,
        )]);
        assert!(matches!(
            files.pooling(),
            Err(EmbedError::UnsupportedPooling { .. })
        ));
    }

    #[test]
    fn max_seq_length_is_bounded() {
        let (_d, files) = scratch_model(&[
            (SBERT_CONFIG_FILE, r#"{"max_seq_length": 256}"#),
            (MODEL_CONFIG_FILE, r#"{"max_position_embeddings": 512}"#),
        ]);
        assert_eq!(files.max_seq_length(None), 256);
        assert_eq!(files.max_seq_length(Some(2)), 256);
        assert_eq!(files.max_seq_length(Some(4096)), 512);
        assert_eq!(files.max_seq_length(Some(128)), 128);
    }

    #[test]
    fn truthiness_covers_every_kind_of_value() {
        assert!(truthy(&serde_json::json!("yes")));
        assert!(!truthy(&serde_json::json!("")));
        assert!(truthy(&serde_json::json!([0])));
        assert!(!truthy(&serde_json::json!([])));
        assert!(truthy(&serde_json::json!({"a": null})));
        assert!(!truthy(&serde_json::json!({})));
        assert!(truthy(&serde_json::json!(0.5)));
        assert!(!truthy(&serde_json::json!(0.0)));
    }

    #[test]
    fn a_refused_pooling_says_what_the_model_asked_for() {
        let described = |config: &str| {
            let (_d, files) = scratch_model(&[(POOLING_CONFIG_FILE, config)]);
            match files.pooling() {
                Err(EmbedError::UnsupportedPooling { repo, described }) => {
                    assert_eq!(repo, "local");
                    described
                }
                other => panic!("expected a refusal, got {other:?}"),
            }
        };
        assert_eq!(
            described(r#"{"word_embedding_dimension": 384}"#),
            "no pooling mode at all"
        );
        assert_eq!(
            described(r#"{"pooling_mode_mean_tokens": true, "pooling_mode_max_tokens": 1}"#),
            "[Mean, Max]"
        );
        // An unknown mode is named, whatever else is on, in a fixed order.
        assert_eq!(
            described(
                r#"{"pooling_mode_weightedmean_tokens": true, "pooling_mode_lasttoken": true,
                    "pooling_mode_mean_tokens": true, "pooling_mode_mean_sqrt_len_tokens": false}"#
            ),
            r#"["pooling_mode_lasttoken", "pooling_mode_weightedmean_tokens"]"#
        );

        let (_d, files) = scratch_model(&[(POOLING_CONFIG_FILE, "{}")]);
        let error = files.pooling().unwrap_err();
        assert_eq!(
            error.to_string(),
            "local pools with no pooling mode at all, which this engine does not implement \
             (supported: mean, cls, max, one at a time)"
        );
        assert!(!error.is_model_unavailable());
    }

    #[test]
    fn a_config_file_that_cannot_be_read_is_ignored() {
        for broken in ["not json", "[1, 2]", "\"mean\"", ""] {
            let (_d, files) = scratch_model(&[
                (POOLING_CONFIG_FILE, broken),
                (SBERT_CONFIG_FILE, broken),
                (MODEL_CONFIG_FILE, broken),
            ]);
            assert_eq!(files.pooling().unwrap(), Pooling::Mean, "{broken:?}");
            assert_eq!(
                files.max_seq_length(None),
                DEFAULT_MAX_SEQ_LENGTH,
                "{broken:?}"
            );
            assert_eq!(files.max_seq_length(Some(4096)), 4096, "{broken:?}");
        }
        // A model with no sentence-transformers config has the default cap,
        // still held to its position table.
        let (_d, files) =
            scratch_model(&[(MODEL_CONFIG_FILE, r#"{"max_position_embeddings": 128}"#)]);
        assert_eq!(files.max_seq_length(None), 128);
        let (_d, files) = scratch_model(&[(SBERT_CONFIG_FILE, r#"{"max_seq_length": 1}"#)]);
        assert_eq!(files.max_seq_length(None), DEFAULT_MAX_SEQ_LENGTH);
    }

    fn model(name: &str) -> EmbedConfig {
        EmbedConfig {
            model: name.to_owned(),
            ..EmbedConfig::default()
        }
    }

    fn revision(name: &str, revision: &str) -> EmbedConfig {
        EmbedConfig {
            revision: Some(revision.to_owned()),
            ..model(name)
        }
    }

    #[test]
    fn a_local_directory_is_the_model_and_nothing_is_fetched_for_it() {
        let (dir, _) = scratch_model(&[(TOKENIZER_FILE, "{}")]);
        let name = dir.path().to_string_lossy().into_owned();
        let config = model(&name);
        assert_eq!(config.repo(), name);
        assert_eq!(config.effective_revision(), "main");

        let files = ModelFiles::locate(&config).unwrap();
        assert_eq!(files.repo(), name);
        assert_eq!(files.snapshot_commit(), None);
        assert_eq!(
            files.required(TOKENIZER_FILE).unwrap(),
            dir.path().join(TOKENIZER_FILE)
        );
        let error = files.required(DEFAULT_ONNX_FILE).unwrap_err();
        let EmbedError::ModelUnavailable { repo, file, detail } = &error else {
            panic!("expected the file to be unavailable, got {error}")
        };
        assert_eq!(repo, &name);
        assert_eq!(file, DEFAULT_ONNX_FILE);
        assert!(detail.ends_with("model.onnx does not exist"), "{detail}");
        assert!(error.is_model_unavailable());
        let message = error.to_string();
        assert!(
            message.starts_with(&format!(
                "the embedding engine needs onnx/model.onnx from {name} and could not find it"
            )),
            "{message}"
        );
        assert!(message.contains("point EMBEDDING_MODEL at a directory"));
    }

    #[test]
    fn the_environment_is_read_trimmed_and_a_bad_number_is_ignored() {
        {
            let _settings = Settings::only(&[
                ("EMBEDDING_MODEL", " BAAI/bge-small-en-v1.5 "),
                ("EMBEDDING_ONNX_FILE", "onnx/model_quantized.onnx"),
                ("EMBEDDING_MODEL_REVISION", "v1.5"),
                ("EMBEDDING_MAX_SEQ_LENGTH", " 128 "),
                ("EMBEDDING_THREADS", "lots"),
                ("EMBEDDING_QUERY_PREFIX", "query: "),
                ("EMBEDDING_PASSAGE_PREFIX", "   "),
            ]);
            assert_eq!(
                EmbedConfig::from_env(),
                EmbedConfig {
                    model: "BAAI/bge-small-en-v1.5".into(),
                    onnx_file: "onnx/model_quantized.onnx".into(),
                    revision: Some("v1.5".into()),
                    max_seq_length: Some(128),
                    threads: None,
                    query_prefix: Some("query:".into()),
                    passage_prefix: None,
                }
            );
        }
        {
            let _settings = Settings::only(&[("EMBEDDING_THREADS", "4"), ("EMBEDDING_MODEL", "")]);
            assert_eq!(
                EmbedConfig::from_env(),
                EmbedConfig {
                    threads: Some(4),
                    ..EmbedConfig::default()
                }
            );
        }
        let _settings = Settings::only(&[]);
        assert_eq!(EmbedConfig::from_env(), EmbedConfig::default());
    }

    #[test]
    fn the_hub_cache_is_where_hugging_face_would_look() {
        {
            let _settings = Settings::only(&[("HF_HUB_CACHE", "/srv/hub"), ("HF_HOME", "/srv/hf")]);
            assert_eq!(hub_cache_dir(), PathBuf::from("/srv/hub"));
        }
        {
            let _settings = Settings::only(&[("HF_HUB_CACHE", ""), ("HF_HOME", "/srv/hf")]);
            assert_eq!(hub_cache_dir(), PathBuf::from("/srv/hf/hub"));
        }
        let _settings = Settings::only(&[]);
        assert!(hub_cache_dir().ends_with("huggingface/hub"));
    }

    /// A hub cache holding `o/m` at `COMMIT`, which its `main` names.
    fn cached_model() -> (PathBuf, PathBuf) {
        let cache = scratch();
        let base = cache.join("models--o--m");
        let snapshot = base.join("snapshots").join(COMMIT);
        fs::create_dir_all(snapshot.join("onnx")).unwrap();
        fs::write(snapshot.join(DEFAULT_ONNX_FILE), b"graph").unwrap();
        fs::write(snapshot.join(TOKENIZER_FILE), b"{}").unwrap();
        fs::create_dir_all(base.join("refs")).unwrap();
        fs::write(base.join("refs/main"), format!("{COMMIT}\n")).unwrap();
        (cache, snapshot)
    }

    #[test]
    fn a_cached_snapshot_is_found_by_its_commit_or_through_a_branch() {
        let (cache, snapshot) = cached_model();
        // Nothing answers at the endpoint: a request would be an error.
        let _settings = Settings::only(&[
            ("HF_HUB_CACHE", &cache.to_string_lossy()),
            ("HF_ENDPOINT", "http://127.0.0.1:9"),
        ]);
        for config in [
            revision("o/m", COMMIT),
            model("o/m"),
            revision("o/m", "main"),
        ] {
            let files = ModelFiles::locate(&config).unwrap();
            assert_eq!(files.repo(), "o/m");
            assert_eq!(files.snapshot_commit().as_deref(), Some(COMMIT));
            assert_eq!(
                files.required(DEFAULT_ONNX_FILE).unwrap(),
                snapshot.join(DEFAULT_ONNX_FILE)
            );
        }
        let _ = fs::remove_dir_all(cache);
    }

    #[test]
    fn offline_a_model_that_is_not_cached_is_unavailable_and_nothing_is_asked() {
        let (cache, _) = cached_model();
        let (endpoint, hits) = serve(vec![]);
        let _settings = Settings::only(&[
            ("HF_HUB_CACHE", &cache.to_string_lossy()),
            ("HF_ENDPOINT", &endpoint),
            ("HF_HUB_OFFLINE", "1"),
        ]);
        // A branch the cache has no record of, and a branch whose record
        // names a snapshot that isn't there.
        fs::write(cache.join("models--o--m/refs/stale"), "0".repeat(40)).unwrap();
        for branch in ["v2", "stale"] {
            let Err(error) = ModelFiles::locate(&revision("o/m", branch)) else {
                panic!("{branch} is not cached")
            };
            let EmbedError::ModelUnavailable { repo, file, detail } = &error else {
                panic!("expected the model to be unavailable, got {error}")
            };
            assert_eq!((repo.as_str(), file.as_str()), ("o/m", DEFAULT_ONNX_FILE));
            assert_eq!(
                detail,
                &format!(
                    "revision {branch} is not in the Hugging Face cache at {} and HF_HUB_OFFLINE is set",
                    cache.display()
                )
            );
            assert!(error.is_model_unavailable());
        }
        // A cached snapshot that lacks a file stays as it is.
        let files = ModelFiles::locate(&model("o/m")).unwrap();
        assert!(matches!(
            files.required("onnx/model_quantized.onnx"),
            Err(EmbedError::ModelUnavailable { .. })
        ));
        assert_eq!(hits.load(Ordering::SeqCst), 0);
        let _ = fs::remove_dir_all(cache);
    }

    #[test]
    fn a_revision_that_is_not_a_name_is_refused_before_anything_is_looked_for() {
        let (cache, _) = cached_model();
        let (endpoint, hits) = serve(vec![]);
        let _settings = Settings::only(&[
            ("HF_HUB_CACHE", &cache.to_string_lossy()),
            ("HF_ENDPOINT", &endpoint),
        ]);
        for bad in ["../../etc", "refs/main", "a b", ""] {
            let Err(EmbedError::Download(message)) = ModelFiles::locate(&revision("o/m", bad))
            else {
                panic!("{bad:?} is not a revision")
            };
            assert!(
                message.contains("is not a branch, tag or commit name"),
                "{message}"
            );
        }
        assert_eq!(hits.load(Ordering::SeqCst), 0);
        let _ = fs::remove_dir_all(cache);
    }

    fn hub_file(file: &str, body: &str) -> (String, u16, String, Vec<u8>) {
        plain(
            format!("/o/m/resolve/{COMMIT}/{file}"),
            200,
            body.as_bytes().to_vec(),
        )
    }

    fn main_is_commit() -> (String, u16, String, Vec<u8>) {
        plain(
            "/api/models/o/m/revision/main".into(),
            200,
            format!(r#"{{"sha": "{COMMIT}"}}"#).into_bytes(),
        )
    }

    #[test]
    fn a_model_that_is_not_cached_is_fetched_into_the_hub_cache() {
        let (endpoint, hits, log) = serve_logged(vec![
            main_is_commit(),
            hub_file(DEFAULT_ONNX_FILE, "graph"),
            hub_file(TOKENIZER_FILE, "{}"),
            hub_file(POOLING_CONFIG_FILE, r#"{"pooling_mode_cls_token": true}"#),
            hub_file("onnx/model_quantized.onnx", "smaller graph"),
        ]);
        let cache = scratch();
        let _settings = Settings::only(&[
            ("HF_HUB_CACHE", &cache.to_string_lossy()),
            ("HF_ENDPOINT", &endpoint),
            ("HF_TOKEN", "hf_secret"),
        ]);
        let files = ModelFiles::locate(&model("o/m")).unwrap();
        let base = cache.join("models--o--m");
        let snapshot = base.join("snapshots").join(COMMIT);
        assert_eq!(files.snapshot_commit().as_deref(), Some(COMMIT));
        assert_eq!(
            fs::read(files.required(DEFAULT_ONNX_FILE).unwrap()).unwrap(),
            b"graph"
        );
        assert_eq!(
            files.required(TOKENIZER_FILE).unwrap(),
            snapshot.join(TOKENIZER_FILE)
        );
        assert_eq!(files.pooling().unwrap(), Pooling::Cls);
        assert_eq!(fs::read_to_string(base.join("refs/main")).unwrap(), COMMIT);
        // The config files the repository lacks are remembered as absent.
        for absent in [SBERT_CONFIG_FILE, MODEL_CONFIG_FILE] {
            assert!(base.join(".no_exist").join(COMMIT).join(absent).is_file());
        }
        assert_eq!(
            *log.lock().unwrap(),
            [
                "/api/models/o/m/revision/main token".to_owned(),
                format!("/o/m/resolve/{COMMIT}/onnx/model.onnx token"),
                format!("/o/m/resolve/{COMMIT}/tokenizer.json token"),
                format!("/o/m/resolve/{COMMIT}/1_Pooling/config.json token"),
                format!("/o/m/resolve/{COMMIT}/sentence_bert_config.json token"),
                format!("/o/m/resolve/{COMMIT}/config.json token"),
            ]
        );

        // The next start finds the snapshot and asks for nothing.
        let again = ModelFiles::locate(&model("o/m")).unwrap();
        assert_eq!(
            again.required(DEFAULT_ONNX_FILE).unwrap(),
            snapshot.join(DEFAULT_ONNX_FILE)
        );
        assert_eq!(hits.load(Ordering::SeqCst), 6);

        // A file the snapshot lacks is fetched when it is first needed.
        assert_eq!(
            fs::read(again.required("onnx/model_quantized.onnx").unwrap()).unwrap(),
            b"smaller graph"
        );
        assert_eq!(hits.load(Ordering::SeqCst), 7);
        let error = again.required("onnx/model_fp16.onnx").unwrap_err();
        assert!(
            matches!(error, EmbedError::ModelUnavailable { .. }),
            "{error}"
        );
        assert_eq!(hits.load(Ordering::SeqCst), 8);
        let _ = fs::remove_dir_all(cache);
    }

    #[test]
    fn a_repository_without_the_graph_is_unavailable_and_a_hub_error_is_not() {
        // The tokeniser is there but the ONNX export isn't.
        let (endpoint, _) = serve(vec![main_is_commit(), hub_file(TOKENIZER_FILE, "{}")]);
        let cache = scratch();
        {
            let _settings = Settings::only(&[
                ("HF_HUB_CACHE", &cache.to_string_lossy()),
                ("HF_ENDPOINT", &endpoint),
            ]);
            let Err(error) = ModelFiles::locate(&model("o/m")) else {
                panic!("the repository has no graph")
            };
            let EmbedError::ModelUnavailable { repo, file, detail } = &error else {
                panic!("expected the model to be unavailable, got {error}")
            };
            assert_eq!((repo.as_str(), file.as_str()), ("o/m", DEFAULT_ONNX_FILE));
            assert_eq!(detail, "the repository has no such file");
        }
        let _ = fs::remove_dir_all(cache);

        // The hub answering with an error says nothing about the model.
        let (endpoint, _) = serve(vec![
            main_is_commit(),
            plain(
                format!("/o/m/resolve/{COMMIT}/onnx/model.onnx"),
                503,
                b"busy".to_vec(),
            ),
        ]);
        let cache = scratch();
        let _settings = Settings::only(&[
            ("HF_HUB_CACHE", &cache.to_string_lossy()),
            ("HF_ENDPOINT", &endpoint),
        ]);
        let Err(EmbedError::Download(message)) = ModelFiles::locate(&model("o/m")) else {
            panic!("a hub error must be a download error")
        };
        assert!(message.contains("HTTP 503"), "{message}");
        let Err(EmbedError::Download(message)) = ModelFiles::locate(&revision("o/m", "v9")) else {
            panic!("a branch the hub doesn't have must be a download error")
        };
        assert!(message.contains("/api/models/o/m/revision/v9"), "{message}");
        let _ = fs::remove_dir_all(cache);
    }

    /// A self-deleting directory, to keep dev-dependencies at zero.
    mod tempdir {
        use std::path::{Path, PathBuf};
        use std::sync::atomic::{AtomicU32, Ordering};

        pub struct Dir(PathBuf);

        impl Dir {
            pub fn new() -> Self {
                static N: AtomicU32 = AtomicU32::new(0);
                let path = std::env::temp_dir().join(format!(
                    "omnimem-embed-test-{}-{}",
                    std::process::id(),
                    N.fetch_add(1, Ordering::Relaxed)
                ));
                std::fs::create_dir_all(&path).unwrap();
                Self(path)
            }
            pub fn path(&self) -> &Path {
                &self.0
            }
        }

        impl Drop for Dir {
            fn drop(&mut self) {
                let _ = std::fs::remove_dir_all(&self.0);
            }
        }
    }
}
