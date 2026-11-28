//! The Rust engine must produce the vectors the Python 6.7 engine does.
//!
//! `fixtures/reference_vectors.json` is written by `generate_reference.py`
//! from the Python ONNX engine. Matching it means a store built by 6.7 needs
//! no re-embedding after import, and the recall floor, dedup threshold and
//! skill clustering threshold all carry over unchanged.
//!
//! The model is read from the Hugging Face cache at the pinned revision. When
//! it isn't there the tests say so and pass, rather than fail on a machine
//! that has never run OmniMem.

use std::path::PathBuf;

use omnimem_embed::{
    DEFAULT_MODEL, DEFAULT_MODEL_REVISION, DEFAULT_ONNX_FILE, EmbedConfig, Embedder, Pooling,
};
use serde_json::Value;

/// Two float32 pipelines on different ONNX Runtime builds agree to about
/// 1e-6; anything that changes tokenisation or pooling moves components by
/// orders of magnitude more.
const COMPONENT_TOLERANCE: f32 = 1e-4;

fn fixture() -> Value {
    let path =
        PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures/reference_vectors.json");
    serde_json::from_str(&std::fs::read_to_string(path).expect("fixture present"))
        .expect("fixture is JSON")
}

fn engine() -> Option<Embedder> {
    let config = EmbedConfig::default();
    match Embedder::load(&config) {
        Ok(engine) => Some(engine),
        Err(err) if err.is_model_unavailable() => {
            eprintln!("skipping: {err}");
            None
        }
        Err(err) => panic!("model present but failed to load: {err}"),
    }
}

fn as_vector(value: &Value) -> Vec<f32> {
    value
        .as_array()
        .expect("vector array")
        .iter()
        .map(|x| x.as_f64().expect("number") as f32)
        .collect()
}

fn assert_close(actual: &[f32], expected: &[f32], label: &str) {
    assert_eq!(actual.len(), expected.len(), "{label}: dimension");
    let worst = actual
        .iter()
        .zip(expected)
        .map(|(a, e)| (a - e).abs())
        .fold(0.0f32, f32::max);
    assert!(
        worst <= COMPONENT_TOLERANCE,
        "{label}: worst component diff {worst}"
    );
    let cosine: f32 = actual.iter().zip(expected).map(|(a, e)| a * e).sum();
    assert!(cosine > 0.99999, "{label}: cosine {cosine}");
}

#[test]
fn engine_reports_the_models_configuration() {
    let Some(engine) = engine() else { return };
    let fx = fixture();
    assert_eq!(
        engine.dimension(),
        fx["dimension"].as_u64().unwrap() as usize
    );
    assert_eq!(
        engine.max_seq_length(),
        fx["max_seq_length"].as_u64().unwrap() as usize
    );
    assert_eq!(engine.pooling(), Pooling::Mean);
}

#[test]
fn single_texts_match_the_python_engine() {
    let Some(engine) = engine() else { return };
    for item in fixture()["singles"].as_array().unwrap() {
        let text = item["text"].as_str().unwrap();
        let actual = engine.embed(text).unwrap();
        let norm: f32 = actual.iter().map(|x| x * x).sum::<f32>().sqrt();
        assert!((norm - 1.0).abs() < 1e-5, "{text:?}: norm {norm}");
        assert_close(&actual, &as_vector(&item["vector"]), &format!("{text:?}"));
    }
}

#[test]
fn a_mixed_length_batch_matches_python_and_its_own_singles() {
    let Some(engine) = engine() else { return };
    let fx = fixture();
    let texts: Vec<&str> = fx["batch"]["texts"]
        .as_array()
        .unwrap()
        .iter()
        .map(|t| t.as_str().unwrap())
        .collect();
    let expected = fx["batch"]["vectors"].as_array().unwrap();
    let batch = engine.embed_batch(&texts).unwrap();
    assert_eq!(batch.len(), texts.len());
    for ((text, actual), want) in texts.iter().zip(&batch).zip(expected) {
        assert_close(actual, &as_vector(want), &format!("batch {text:?}"));
        // Padding to the longest member must not leak into mean pooling.
        assert_close(
            actual,
            &engine.embed(text).unwrap(),
            &format!("batch vs single {text:?}"),
        );
    }
}

#[test]
fn an_empty_batch_is_empty() {
    let Some(engine) = engine() else { return };
    assert!(engine.embed_batch(&[]).unwrap().is_empty());
}

/// The pinned snapshot in the Hugging Face cache, when it is already there.
fn cached_snapshot() -> Option<PathBuf> {
    let set = |name: &str| std::env::var_os(name).filter(|v| !v.is_empty());
    let hub = set("HF_HUB_CACHE")
        .map(PathBuf::from)
        .or_else(|| set("HF_HOME").map(|home| PathBuf::from(home).join("hub")))
        .or_else(|| {
            set("XDG_CACHE_HOME")
                .map(PathBuf::from)
                .or_else(|| set("HOME").map(|home| PathBuf::from(home).join(".cache")))
                .map(|cache| cache.join("huggingface").join("hub"))
        })?;
    let snapshot = hub
        .join(format!("models--sentence-transformers--{DEFAULT_MODEL}"))
        .join("snapshots")
        .join(DEFAULT_MODEL_REVISION);
    if !snapshot.join(DEFAULT_ONNX_FILE).is_file() || !snapshot.join("tokenizer.json").is_file() {
        eprintln!("skipping: the embedding model is not in the Hugging Face cache");
        return None;
    }
    Some(snapshot)
}

/// The default model with settings of the test's own, only when the cache
/// already holds it: these tests never fetch it.
fn cached_engine(config: &EmbedConfig) -> Option<Embedder> {
    cached_snapshot()?;
    Some(Embedder::load(config).expect("the cached model loads"))
}

fn cosine(a: &[f32], b: &[f32]) -> f32 {
    a.iter().zip(b).map(|(x, y)| x * y).sum()
}

#[test]
fn prefixes_go_before_queries_and_passages_and_nowhere_else() {
    let config = EmbedConfig {
        query_prefix: Some("query: ".into()),
        passage_prefix: Some("passage:".into()),
        threads: Some(1),
        ..EmbedConfig::default()
    };
    let Some(engine) = cached_engine(&config) else {
        return;
    };
    let texts = ["how are vectors stored", "sqlite"];
    let queries = engine.embed_queries(&texts).unwrap();
    let passages = engine.embed_passages(&texts).unwrap();
    let plain = engine.embed_batch(&texts).unwrap();
    for (i, text) in texts.iter().enumerate() {
        // One space between, whether or not the setting kept its own.
        assert_close(
            &queries[i],
            &engine.embed(&format!("query: {text}")).unwrap(),
            &format!("query {text:?}"),
        );
        assert_close(
            &passages[i],
            &engine.embed(&format!("passage: {text}")).unwrap(),
            &format!("passage {text:?}"),
        );
        assert!(cosine(&queries[i], &plain[i]) < 0.999, "{text:?}");
        assert!(cosine(&passages[i], &plain[i]) < 0.999, "{text:?}");
    }
    // Without a prefix the vectors are still the Python engine's, on one
    // thread as on many.
    for item in fixture()["singles"].as_array().unwrap() {
        let text = item["text"].as_str().unwrap();
        assert_close(
            &engine.embed(text).unwrap(),
            &as_vector(&item["vector"]),
            &format!("{text:?}"),
        );
    }
}

#[test]
fn the_store_embeds_passages_and_recall_embeds_queries() {
    use omnimem_core::TextEmbedder;

    let config = EmbedConfig {
        query_prefix: Some("query:".into()),
        ..EmbedConfig::default()
    };
    let Some(engine) = cached_engine(&config) else {
        return;
    };
    let embedder: &dyn TextEmbedder = &engine;
    assert_eq!(embedder.dimension(), engine.dimension());
    let texts = ["rust", "an embedding model"];
    // No passage prefix: what is stored is the text itself.
    let stored = embedder.embed_texts(&texts).unwrap();
    let queries = embedder.embed_queries(&texts).unwrap();
    let plain = engine.embed_batch(&texts).unwrap();
    let prefixed = engine
        .embed_batch(&["query: rust", "query: an embedding model"])
        .unwrap();
    assert_eq!((stored.len(), queries.len()), (2, 2));
    for i in 0..texts.len() {
        assert_close(&stored[i], &plain[i], "stored");
        assert_close(&queries[i], &prefixed[i], "query");
        assert!(cosine(&queries[i], &plain[i]) < 0.999);
    }
}

#[test]
fn a_lower_token_cap_cuts_the_text_short() {
    let config = EmbedConfig {
        max_seq_length: Some(8),
        ..EmbedConfig::default()
    };
    let Some(short) = cached_engine(&config) else {
        return;
    };
    let Some(full) = cached_engine(&EmbedConfig::default()) else {
        return;
    };
    assert_eq!(short.max_seq_length(), 8);
    // Two special tokens and the first six words: the endings never arrive.
    let one = "one two three four five six seven eight nine ten";
    let other = "one two three four five six red green blue grey";
    let cut = short.embed(one).unwrap();
    assert_close(&cut, &short.embed(other).unwrap(), "another ending");
    assert_close(
        &cut,
        &short.embed("one two three four five six").unwrap(),
        "no ending",
    );
    assert!(cosine(&full.embed(one).unwrap(), &full.embed(other).unwrap()) < 0.999);
}

/// `EMBEDDING_MODEL` as a directory: the same files, found without the hub
/// or its cache.
#[cfg(unix)]
#[test]
fn a_directory_holding_the_models_files_is_the_same_model() {
    let Some(snapshot) = cached_snapshot() else {
        return;
    };
    // Named like a model whose card asks for prefixes, which is only ever
    // a hint in the log: nothing is put before the text unless it is set.
    let dir = std::env::temp_dir().join(format!("omnimem-bge-small-en-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(dir.join("onnx")).unwrap();
    std::fs::create_dir_all(dir.join("1_Pooling")).unwrap();
    for file in [
        DEFAULT_ONNX_FILE,
        "tokenizer.json",
        "1_Pooling/config.json",
        "sentence_bert_config.json",
        "config.json",
    ] {
        if snapshot.join(file).is_file() {
            std::os::unix::fs::symlink(snapshot.join(file), dir.join(file)).unwrap();
        }
    }
    let config = EmbedConfig {
        model: dir.to_string_lossy().into_owned(),
        ..EmbedConfig::default()
    };
    assert!(config.suggested_prefixes().is_some());
    let engine = Embedder::load(&config).expect("the directory holds the model");
    let fx = fixture();
    assert_eq!(
        engine.dimension(),
        fx["dimension"].as_u64().unwrap() as usize
    );
    let texts = ["rust"];
    let stored = engine.embed_passages(&texts).unwrap();
    assert_close(&stored[0], &engine.embed("rust").unwrap(), "no prefix");
    for item in fx["singles"].as_array().unwrap() {
        let text = item["text"].as_str().unwrap();
        assert_close(
            &engine.embed(text).unwrap(),
            &as_vector(&item["vector"]),
            &format!("{text:?}"),
        );
    }
    drop(engine);
    let _ = std::fs::remove_dir_all(&dir);
}
