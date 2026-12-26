//! Phase 5: fact extraction, enrichment, query expansion and contradiction
//! tier 2 against a scripted model, on a real in-memory store.

use std::collections::VecDeque;
use std::sync::atomic::AtomicBool;
use std::sync::{Arc, Mutex};

use omnimem_core::{EmbeddingError, LanguageModel, LlmError, TextEmbedder, VECTOR_DIM};
use omnimem_engine::{DocumentOptions, Engine, EngineConfig, RecallOptions, RememberOptions};
use omnimem_store::{Fields, Store};
use serde_json::{Value, json};

struct Words;

fn vector(text: &str) -> Vec<f32> {
    let mut v = vec![0.0f32; VECTOR_DIM];
    for word in text.split_whitespace() {
        let word: String = word
            .chars()
            .filter(|c| c.is_alphanumeric())
            .collect::<String>()
            .to_lowercase();
        if word.is_empty() {
            continue;
        }
        let mut h: u64 = 0xcbf2_9ce4_8422_2325;
        for b in word.bytes() {
            h ^= u64::from(b);
            h = h.wrapping_mul(0x0100_0000_01b3);
        }
        v[(h % VECTOR_DIM as u64) as usize] += 1.0;
    }
    let n = v.iter().map(|x| x * x).sum::<f32>().sqrt();
    if n > 0.0 {
        for x in &mut v {
            *x /= n;
        }
    } else {
        v[0] = 1.0;
    }
    v
}

impl TextEmbedder for Words {
    fn dimension(&self) -> usize {
        VECTOR_DIM
    }
    fn embed_texts(&self, texts: &[&str]) -> Result<Vec<Vec<f32>>, EmbeddingError> {
        Ok(texts.iter().map(|t| vector(t)).collect())
    }
}

/// Replies in order; records every call.
#[derive(Default)]
struct Scripted {
    replies: Mutex<VecDeque<Result<String, String>>>,
    calls: Mutex<Vec<(String, String, u32)>>,
    before_reply: Mutex<Option<Box<dyn FnOnce() + Send>>>,
}

impl Scripted {
    fn reply(&self, text: &str) {
        self.replies.lock().unwrap().push_back(Ok(text.to_owned()));
    }
    fn fail(&self, message: &str) {
        self.replies
            .lock()
            .unwrap()
            .push_back(Err(message.to_owned()));
    }
    fn calls(&self) -> Vec<(String, String, u32)> {
        self.calls.lock().unwrap().clone()
    }
}

impl LanguageModel for Scripted {
    fn complete(&self, model: &str, prompt: &str, max_tokens: u32) -> Result<String, LlmError> {
        self.calls
            .lock()
            .unwrap()
            .push((model.to_owned(), prompt.to_owned(), max_tokens));
        if let Some(action) = self.before_reply.lock().unwrap().take() {
            action();
        }
        match self.replies.lock().unwrap().pop_front() {
            Some(Ok(text)) => Ok(text),
            Some(Err(message)) => Err(message.into()),
            None => Err("no reply scripted".into()),
        }
    }
}

fn engine_with(config: EngineConfig, model: Option<Arc<Scripted>>) -> Engine {
    let engine = Engine::new(
        Arc::new(Store::open_in_memory().unwrap()),
        Arc::new(Words),
        config,
    );
    match model {
        Some(m) => engine.with_llm(m),
        None => engine,
    }
}

fn scripted() -> (Engine, Arc<Scripted>) {
    let model = Arc::new(Scripted::default());
    (
        engine_with(EngineConfig::default(), Some(model.clone())),
        model,
    )
}

fn memories(e: &Engine, prefix: &str) -> Vec<Fields> {
    let keys = e.store().scan_prefix(prefix).unwrap();
    e.store()
        .get_multi(&keys)
        .unwrap()
        .into_iter()
        .flatten()
        .collect()
}

fn local_midnight(y: i32, m: u32, d: u32) -> String {
    py_float_at(y, m, d, 0, 0, 0)
}

fn local_ts(y: i32, m: u32, d: u32, hh: u32, mm: u32, ss: u32) -> f64 {
    use chrono::{Local, NaiveDate, TimeZone};
    let naive = NaiveDate::from_ymd_opt(y, m, d)
        .unwrap()
        .and_hms_opt(hh, mm, ss)
        .unwrap();
    let t = Local.from_local_datetime(&naive).earliest().unwrap();
    t.timestamp() as f64 + f64::from(t.timestamp_subsec_micros()) / 1e6
}

fn py_float_at(y: i32, m: u32, d: u32, hh: u32, mm: u32, ss: u32) -> String {
    omnimem_engine::pyfmt::py_float(local_ts(y, m, d, hh, mm, ss))
}

#[test]
fn extraction_parses_fenced_replies_and_fails_open() {
    let (e, model) = scripted();
    model.reply(
        "```json\n[{\"text\": \" Uses Rust \", \"kind\": \"PREFERENCE\"}, {\"text\": \"\"}, \
         {\"text\": \"Shipped\", \"kind\": \"other\", \"event_date\": \"2026-03-15T10:00:00Z\"}, 5]\n```",
    );
    let facts = e.extract_facts("we use rust and shipped");
    assert_eq!(facts.len(), 2);
    assert_eq!(
        (facts[0].text.as_str(), facts[0].kind, facts[0].event_date),
        ("Uses Rust", "preference", None)
    );
    assert_eq!(
        (facts[1].kind, facts[1].event_date),
        ("fact", Some(1_773_568_800.0))
    );
    let (model_name, prompt, max_tokens) = &model.calls()[0];
    assert_eq!(model_name, "claude-haiku-5-5");
    assert_eq!(*max_tokens, 2048);
    assert!(prompt.starts_with("Extract discrete, atomic facts from the following text."));
    assert!(prompt.ends_with("Text:\nwe use rust and shipped\n"));

    model.fail("overloaded");
    assert!(e.extract_facts("more").is_empty());
    model.reply("{\"text\": \"not a list\"}");
    assert!(e.extract_facts("more").is_empty());
    assert!(e.extract_facts("   ").is_empty());
    assert_eq!(
        model.calls().len(),
        3,
        "blank content never reaches the model"
    );

    let offline = engine_with(EngineConfig::default(), None);
    assert!(offline.extract_facts("anything").is_empty());
}

#[test]
fn enrichment_writes_linked_facts_that_inherit_their_source() {
    let (e, model) = scripted();
    let tags = vec!["team".to_owned()];
    let stored = e
        .remember(
            "the team moved the api to v2 and prefers tabs",
            &RememberOptions {
                project: Some("alpha"),
                tags: Some(&tags),
                licence: Some("cc-by-4.0"),
                provenance: Some("asserted"),
                ..RememberOptions::default()
            },
        )
        .unwrap();
    assert_eq!(stored["enrichment"], "queued");
    let source = stored["key"].as_str().unwrap().to_owned();
    let created_at = e.store().get(&source).unwrap().unwrap()["created_at"].clone();

    let reply = r#"[{"text": "The team prefers tabs", "kind": "preference"},
                    {"text": "The API moved to v2", "event_date": "2026-01-02"},
                    {"text": "The team has an API"}]"#;
    model.reply(reply);
    assert!(e.process_next_enrichment().unwrap());
    assert!(!e.process_next_enrichment().unwrap(), "the job was removed");

    let preferences = memories(&e, "mem:preference:");
    assert_eq!(preferences.len(), 1);
    let preference = &preferences[0];
    assert_eq!(preference["content"], "The team prefers tabs");
    assert_eq!(preference["scope"], "project");
    assert_eq!(preference["project"], "alpha");
    assert_eq!(preference["enriched_from"], source);
    assert_eq!(preference["source_doc_id"], source);
    assert_eq!(preference["surface_score"], "0.5");
    assert_eq!(preference["tags"], r#"["team"]"#);
    assert_eq!(preference["licence"], "open");
    assert_eq!(preference["licence_note"], "CC BY 4.0");
    assert_eq!(preference["provenance"], "asserted");
    assert_eq!(
        preference["event_date"], created_at,
        "no date of its own: the source's ingest time"
    );

    let knowledge = memories(&e, "mem:knowledge:");
    assert_eq!(knowledge.len(), 2);
    let dated = knowledge
        .iter()
        .find(|f| f["content"] == "The API moved to v2")
        .unwrap();
    assert_eq!(dated["event_date"], local_midnight(2026, 1, 2));

    // The same facts again are duplicates and are skipped.
    e.store()
        .enqueue_enrichment(&json!({"key": source, "project": "alpha"}))
        .unwrap();
    model.reply(reply);
    assert!(e.process_next_enrichment().unwrap());
    assert_eq!(
        memories(&e, "mem:knowledge:").len() + memories(&e, "mem:preference:").len(),
        3
    );
}

#[test]
fn batch_enrichment_links_facts_to_the_document() {
    let model = Arc::new(Scripted::default());
    let e = engine_with(
        EngineConfig {
            enrichment_batch_mode: true,
            ..EngineConfig::default()
        },
        Some(model.clone()),
    );
    let doc = e
        .remember_document(
            "first paragraph about queues\n\nsecond paragraph about workers",
            &DocumentOptions::default(),
        )
        .unwrap();
    assert_eq!(doc["enrichment"], "batch_queued");
    assert_eq!(e.store().enrichment_pending().unwrap(), 1);
    model.reply(r#"[{"text": "Workers read from queues"}]"#);
    assert!(e.process_next_enrichment().unwrap());
    assert!(
        model.calls()[0]
            .1
            .contains("first paragraph about queues\n\nsecond paragraph about workers")
    );
    let facts = memories(&e, "mem:knowledge:");
    assert_eq!(facts.len(), 1);
    assert_eq!(facts[0]["source_doc_id"], doc["doc_id"]);
    assert_eq!(facts[0]["enriched_from"], doc["keys"][0]);
    assert_eq!(facts[0]["licence"], "own");
    assert!(!facts[0].contains_key("project"));
}

#[test]
fn document_jobs_read_only_the_remaining_stored_chunks_in_order() {
    for legacy in [false, true] {
        let model = Arc::new(Scripted::default());
        let e = engine_with(
            EngineConfig {
                enrichment_batch_mode: true,
                ..EngineConfig::default()
            },
            Some(model.clone()),
        );
        e.remember(
            "repeated",
            &RememberOptions {
                force: true,
                mode: Some("raw"),
                ..RememberOptions::default()
            },
        )
        .unwrap();
        let doc = e
            .remember_document(
                "first\n\narchived\n\nrepeated\n\nthird\n\nfourth",
                &DocumentOptions {
                    mode: Some("full"),
                    ..DocumentOptions::default()
                },
            )
            .unwrap();
        assert_eq!(doc["duplicates_skipped"], 1);
        let keys: Vec<String> = serde_json::from_value(doc["keys"].clone()).unwrap();
        let (id, mut job) = e.store().next_enrichment().unwrap().unwrap();
        assert!(
            job.get("batch_content").is_none(),
            "don't queue document text"
        );
        if legacy {
            e.store().complete_enrichment(id).unwrap();
            job["batch_content"] = json!("first\n\narchived\n\nrepeated\n\nthird\n\nfourth");
            e.store().enqueue_enrichment(&job).unwrap();
        }
        e.store().delete(&keys[0]).unwrap();
        e.store().set_field(&keys[1], "state", "archived").unwrap();
        e.store()
            .set_field(&keys[2], "content", "updated third")
            .unwrap();
        model.reply(r#"[{"text":"The live paragraphs remain"}]"#);
        assert!(e.process_next_enrichment().unwrap());
        assert!(
            model.calls()[0]
                .1
                .ends_with("Text:\nupdated third\n\nfourth\n")
        );
        let facts = memories(&e, "mem:knowledge:");
        assert_eq!(facts.len(), 1);
        assert_eq!(facts[0]["enriched_from"], keys[2]);
        assert_eq!(facts[0]["source_doc_id"], doc["doc_id"]);

        // Once all the sources are gone, even an old cached copy cannot
        // make a model request or produce another fact.
        e.store().delete_many(&keys[2..]).unwrap();
        e.store().enqueue_enrichment(&job).unwrap();
        assert!(e.process_next_enrichment().unwrap());
        assert_eq!(model.calls().len(), 1);
    }
}

#[test]
fn a_source_change_while_the_model_is_working_discards_the_reply() {
    for batch in [false, true] {
        let model = Arc::new(Scripted::default());
        let e = engine_with(
            EngineConfig {
                enrichment_batch_mode: batch,
                ..EngineConfig::default()
            },
            Some(model.clone()),
        );
        let doc = e
            .remember_document(
                "first live chunk\n\nsecond unrelated paragraph",
                &DocumentOptions {
                    mode: Some("full"),
                    ..DocumentOptions::default()
                },
            )
            .unwrap();
        let store = e.store().clone();
        let keys: Vec<String> = serde_json::from_value(doc["keys"].clone()).unwrap();
        *model.before_reply.lock().unwrap() = Some(Box::new(move || {
            if batch {
                // The anchor is unchanged. The answer can still contain
                // something from the other chunk.
                store.set_field(&keys[1], "state", "deprioritised").unwrap();
            } else {
                store.delete(&keys[0]).unwrap();
            }
        }));
        model.reply(
            r#"[{"text":"A stale fact"}, {"text":"A stale preference","kind":"preference"}]"#,
        );
        assert!(e.process_next_enrichment().unwrap());
        assert_eq!(model.calls().len(), 1);
        assert!(memories(&e, "mem:knowledge:").is_empty());
        assert!(memories(&e, "mem:preference:").is_empty());
    }
}

#[test]
fn fact_embeddings_are_batched_but_each_fact_sees_its_predecessors() {
    #[derive(Default)]
    struct CountingWords(Mutex<Vec<usize>>);
    impl TextEmbedder for CountingWords {
        fn dimension(&self) -> usize {
            VECTOR_DIM
        }
        fn embed_texts(&self, texts: &[&str]) -> Result<Vec<Vec<f32>>, EmbeddingError> {
            self.0.lock().unwrap().push(texts.len());
            Words.embed_texts(texts)
        }
    }
    let words = Arc::new(CountingWords::default());
    let model = Arc::new(Scripted::default());
    let e = Engine::new(
        Arc::new(Store::open_in_memory().unwrap()),
        words.clone(),
        EngineConfig::default(),
    )
    .with_llm(model.clone());
    let source = e
        .remember(
            "a note",
            &RememberOptions {
                mode: Some("full"),
                ..RememberOptions::default()
            },
        )
        .unwrap()["key"]
        .as_str()
        .unwrap()
        .to_owned();
    let store = e.store().clone();
    *model.before_reply.lock().unwrap() = Some(Box::new(move || {
        // A recall in flight does not change the input to extraction.
        store.bump_recall_counts(&[source], "100.0").unwrap();
    }));
    model.reply(r#"[{"text":"Oranges"}, {"text":"Oranges"}, {"text":"Comets"}]"#);
    assert!(e.process_next_enrichment().unwrap());
    assert_eq!(*words.0.lock().unwrap(), [1, 3]);
    assert_eq!(memories(&e, "mem:knowledge:").len(), 2);
}

#[test]
fn jobs_without_a_source_or_a_model_are_consumed_quietly() {
    let (e, model) = scripted();
    e.store()
        .enqueue_enrichment(&json!({"key": "mem:episodic:01GONE"}))
        .unwrap();
    e.store()
        .enqueue_enrichment(&json!("not an object"))
        .unwrap();
    assert!(e.process_next_enrichment().unwrap());
    assert!(e.process_next_enrichment().unwrap());
    assert!(model.calls().is_empty());

    let offline = engine_with(EngineConfig::default(), None);
    offline
        .remember("some content worth keeping", &RememberOptions::default())
        .unwrap();
    let stop = Arc::new(AtomicBool::new(false));
    let worker = {
        let (stop, engine) = (stop.clone(), Arc::new(offline));
        let handle_engine = engine.clone();
        (
            std::thread::spawn(move || handle_engine.run_enrichment_worker(&stop)),
            engine,
        )
    };
    for _ in 0..50 {
        if worker.1.store().enrichment_pending().unwrap() == 0 {
            break;
        }
        std::thread::sleep(std::time::Duration::from_millis(20));
    }
    stop.store(true, std::sync::atomic::Ordering::Relaxed);
    worker.0.join().unwrap();
    assert_eq!(worker.1.store().enrichment_pending().unwrap(), 0);
    assert!(memories(&worker.1, "mem:knowledge:").is_empty());
}

#[test]
fn expansion_is_cached_cleaned_and_unions_into_recall() {
    let (e, model) = scripted();
    e.remember(
        "I studied Business Administration at university",
        &RememberOptions {
            force: true,
            mode: Some("raw"),
            ..RememberOptions::default()
        },
    )
    .unwrap();
    let query = "which qualification was earned";

    let plain = e.recall(query, &RecallOptions::default()).unwrap();
    assert_eq!(
        plain,
        json!([]),
        "no shared words, nothing clears the floor"
    );
    assert!(model.calls().is_empty(), "expansion is off by default");

    model.reply("```\n[\"studied business administration university\", 7, null, \"\"]\n```");
    let expanded = e
        .recall(
            query,
            &RecallOptions {
                expand_queries: Some(true),
                ..RecallOptions::default()
            },
        )
        .unwrap();
    assert_eq!(expanded.as_array().unwrap().len(), 1);
    assert_eq!(
        expanded[0]["content"],
        "I studied Business Administration at university"
    );
    let (model_name, prompt, max_tokens) = &model.calls()[0];
    assert_eq!(
        (model_name.as_str(), *max_tokens),
        ("claude-haiku-5-5", 512)
    );
    assert!(prompt.starts_with("Generate 3 alternative phrasings"));
    assert!(prompt.ends_with("Original query: which qualification was earned\n"));

    assert_eq!(
        e.expand_query(query),
        ["studied business administration university", "7"]
    );
    assert_eq!(
        model.calls().len(),
        1,
        "the second expansion came from the cache"
    );

    model.fail("timeout");
    assert!(e.expand_query("another query").is_empty());
    model.reply(r#"["a", "b", "c", "d"]"#);
    assert_eq!(
        e.expand_query("another query"),
        ["a", "b", "c"],
        "a failure isn't cached"
    );
}

#[test]
fn tier_two_confirms_or_rejects_heuristic_matches() {
    let seed = |e: &Engine| {
        e.remember(
            "always use sqlite for local storage",
            &RememberOptions {
                project: Some("p"),
                force: true,
                mode: Some("raw"),
                ..RememberOptions::default()
            },
        )
        .unwrap();
        e.remember(
            "never use sqlite for local storage",
            &RememberOptions {
                project: Some("p"),
                force: true,
                mode: Some("raw"),
                ..RememberOptions::default()
            },
        )
        .unwrap();
    };

    let offline = engine_with(EngineConfig::default(), None);
    seed(&offline);
    assert_eq!(
        offline
            .check_contradictions(None, "episodic", None, true)
            .unwrap(),
        json!({"contradictions": []})
    );

    let (e, model) = scripted();
    seed(&e);
    model.reply(
        r#"{"is_contradiction": false, "confidence": 0.2, "explanation": "different contexts"}"#,
    );
    assert_eq!(
        e.check_contradictions(None, "episodic", None, true)
            .unwrap()["contradictions"],
        json!([])
    );

    model.reply("Sure. {\"is_contradiction\": true, \"confidence\": 0.9, \"explanation\": \"Opposite advice\"} Hope that helps");
    let confirmed = e
        .check_contradictions(None, "episodic", None, true)
        .unwrap();
    let entry = &confirmed["contradictions"][0];
    assert_eq!(entry["method"], "api_confirmed");
    assert_eq!(entry["confidence"], 0.9);
    assert_eq!(entry["explanation"], "Opposite advice");
    let (model_name, prompt, max_tokens) = &model.calls()[1];
    assert_eq!(
        (model_name.as_str(), *max_tokens),
        ("claude-haiku-5-5", 256)
    );
    assert!(prompt.contains("Memory A:\n"));
    let linked: Value = serde_json::from_str(
        &e.store()
            .get(entry["key_a"].as_str().unwrap())
            .unwrap()
            .unwrap()["contradictions"],
    )
    .unwrap();
    assert_eq!(linked[0]["explanation"], "Opposite advice");

    model.fail("overloaded");
    let (e2, model2) = scripted();
    seed(&e2);
    model2.fail("overloaded");
    assert_eq!(
        e2.check_contradictions(None, "episodic", None, true)
            .unwrap()["contradictions"],
        json!([])
    );

    let model3 = Arc::new(Scripted::default());
    let e3 = engine_with(
        EngineConfig {
            contradiction_model: "claude-sonnet-5-5".to_owned(),
            ..EngineConfig::default()
        },
        Some(model3.clone()),
    );
    seed(&e3);
    model3.reply(r#"{"is_contradiction": false, "confidence": 0.1, "explanation": "no"}"#);
    e3.check_contradictions(None, "episodic", None, true)
        .unwrap();
    assert_eq!(
        model3.calls()[0].0,
        "claude-sonnet-5-5",
        "CONTRADICTION_MODEL is used"
    );
}

#[test]
fn the_enrichment_worker_is_who_the_audit_log_names_for_the_facts_it_writes() {
    use std::sync::atomic::{AtomicBool, Ordering};

    let model = Arc::new(Scripted::default());
    let engine = Arc::new(engine_with(
        EngineConfig {
            audit_log: omnimem_store::AuditLevel::Writes,
            ..EngineConfig::default()
        },
        Some(model.clone()),
    ));
    let source = {
        let _who = omnimem_store::enter(omnimem_store::Actor::Mcp, "an-agent");
        engine
            .remember(
                "the team moved the api to v2",
                &RememberOptions {
                    project: Some("alpha"),
                    ..RememberOptions::default()
                },
            )
            .unwrap()["key"]
            .as_str()
            .unwrap()
            .to_owned()
    };
    model.reply(r#"[{"text": "The API moved to v2"}]"#);

    let stop = Arc::new(AtomicBool::new(false));
    let worker = {
        let (engine, stop) = (engine.clone(), stop.clone());
        std::thread::spawn(move || engine.run_enrichment_worker(&stop))
    };
    for _ in 0..100 {
        if !memories(&engine, "mem:knowledge:").is_empty() {
            break;
        }
        std::thread::sleep(std::time::Duration::from_millis(50));
    }
    stop.store(true, Ordering::Relaxed);
    worker.join().unwrap();

    let rows = engine
        .store()
        .audit_entries(&omnimem_store::AuditQuery::default())
        .unwrap();
    let fact = rows
        .iter()
        .find(|r| r.action == "extract_fact")
        .unwrap_or_else(|| panic!("no fact was recorded: {rows:#?}"));
    assert_eq!(fact.actor, "enrichment");
    assert_eq!(fact.client, "");
    assert_eq!(fact.to["enriched_from"], source.as_str());
    assert!(fact.to.get("content").is_none());
    let remembered = rows.iter().find(|r| r.key == source).unwrap();
    assert_eq!(
        (remembered.actor.as_str(), remembered.client.as_str()),
        ("mcp", "an-agent")
    );
}

/// TRUST_ENRICHMENT: what the worker extracts starts as a candidate a
/// person confirms, or, with `accepted`, believed from the start. Either
/// way the source note itself is untouched and accepted.
#[test]
fn trust_enrichment_decides_what_an_extraction_starts_as() {
    for (setting, expected) in [
        (omnimem_engine::EnrichmentTrust::Candidate, "candidate"),
        (omnimem_engine::EnrichmentTrust::Accepted, "accepted"),
    ] {
        let model = Arc::new(Scripted::default());
        let e = engine_with(
            EngineConfig {
                trust_enrichment: setting,
                ..EngineConfig::default()
            },
            Some(model.clone()),
        );
        let stored = e
            .remember(
                "The team prefers tabs, and the API moved to v2",
                &RememberOptions {
                    project: Some("alpha"),
                    ..RememberOptions::default()
                },
            )
            .unwrap();
        let source = stored["key"].as_str().unwrap().to_owned();
        model.reply(
            r#"[{"text": "The team prefers tabs", "kind": "preference"}, {"text": "The API moved to v2"}]"#,
        );
        assert!(e.process_next_enrichment().unwrap());
        let extracted: Vec<Fields> = memories(&e, "mem:preference:")
            .into_iter()
            .chain(memories(&e, "mem:knowledge:"))
            .collect();
        assert_eq!(extracted.len(), 2, "{extracted:?}");
        for row in &extracted {
            assert_eq!(
                omnimem_store::trust_of(row),
                expected,
                "{setting:?}: {row:?}"
            );
        }
        let note = e.store().get(&source).unwrap().unwrap();
        assert_eq!(omnimem_store::trust_of(&note), "accepted");
    }
}

#[test]
fn event_date_edge_values_parse_like_python() {
    let (e, model) = scripted();
    model.reply(
        r#"[{"text":"A","event_date":true},{"text":"B","event_date":"   "},
           {"text":"C","event_date":"2026-03-15 10:30:45"},{"text":"D","event_date":"nonsense"},
           {"text":"E","event_date":1234.5},
           {"text":"F","valid_from":"2026-05-01","valid_to":"2026-01-01"}]"#,
    );
    let facts = e.extract_facts("some content worth extracting");
    assert_eq!(facts.len(), 6, "{facts:?}");
    assert_eq!(facts[0].event_date, Some(1.0), "true is 1.0");
    assert_eq!(facts[1].event_date, None, "blank text is nothing");
    assert_eq!(
        facts[2].event_date,
        Some(local_ts(2026, 3, 15, 10, 30, 45)),
        "a naive local time with seconds"
    );
    assert_eq!(facts[3].event_date, None, "unparseable text is nothing");
    assert_eq!(
        facts[4].event_date,
        Some(1234.5),
        "a number is taken as given"
    );
    assert_eq!(
        (facts[5].valid_from, facts[5].valid_to),
        (None, None),
        "an interval that ends before it starts is dropped"
    );
}

#[test]
fn expansion_edge_cases_fail_closed() {
    let (e, model) = scripted();
    assert!(
        e.expand_query("   ").is_empty(),
        "a blank query never reaches the model"
    );
    assert!(model.calls().is_empty());

    let offline = engine_with(EngineConfig::default(), None);
    assert!(
        offline.expand_query("anything at all").is_empty(),
        "no model, no expansion"
    );

    model.reply("{\"not\": \"an array\"}");
    assert!(
        e.expand_query("a real query").is_empty(),
        "a non-array reply expands to nothing"
    );
    assert_eq!(model.calls().len(), 1);
}

#[test]
fn tier_two_replies_that_arent_a_verdict_stay_unconfirmed() {
    let (e, model) = scripted();
    e.remember(
        "always use sqlite for local storage",
        &RememberOptions {
            project: Some("p"),
            force: true,
            mode: Some("raw"),
            ..RememberOptions::default()
        },
    )
    .unwrap();
    e.remember(
        "never use sqlite for local storage",
        &RememberOptions {
            project: Some("p"),
            force: true,
            mode: Some("raw"),
            ..RememberOptions::default()
        },
    )
    .unwrap();

    model.reply("they seem compatible to me"); // no JSON object at all
    model.reply("{\"is_contradiction\": }"); // a JSON object that doesn't parse
    model.reply(
        "{\"is_contradiction\": \"yes\", \"confidence\": 9.5, \"explanation\": \"clamped\"}",
    ); // only a real true confirms
    for _ in 0..3 {
        assert_eq!(
            e.check_contradictions(None, "episodic", None, true)
                .unwrap()["contradictions"],
            json!([])
        );
    }
    assert_eq!(model.calls().len(), 3);
}

#[test]
fn a_job_whose_key_is_not_a_memory_key_is_consumed_quietly() {
    let (e, model) = scripted();
    e.store()
        .enqueue_enrichment(&json!({"key": "not a memory key"}))
        .unwrap();
    assert!(e.process_next_enrichment().unwrap());
    assert!(model.calls().is_empty());
    assert!(memories(&e, "mem:knowledge:").is_empty());
}

#[test]
fn a_preference_from_a_projectless_memory_is_global() {
    let (e, model) = scripted();
    e.remember(
        "I prefer tea over coffee",
        &RememberOptions {
            mode: Some("full"),
            ..RememberOptions::default()
        },
    )
    .unwrap();
    model.reply(r#"[{"text": "Prefers tea", "kind": "preference"}]"#);
    assert!(e.process_next_enrichment().unwrap());
    let prefs = memories(&e, "mem:preference:");
    assert_eq!(prefs.len(), 1);
    assert_eq!(prefs[0]["scope"], "global");
    assert!(!prefs[0].contains_key("project"));
}

/// A fact with no end of validity of its own takes the source's `valid_to`
/// (and `valid_from`), marked as the source's so they clear with it (#27).
#[test]
fn a_fact_without_its_own_interval_inherits_the_sources() {
    let (e, model) = scripted();
    let stored = e
        .remember(
            "the api moved to v3 in march",
            &RememberOptions {
                mode: Some("full"),
                valid_from: Some("2026-03-01"),
                valid_to: Some("2026-06-01"),
                ..RememberOptions::default()
            },
        )
        .unwrap();
    let source = stored["key"].as_str().unwrap().to_owned();
    model.reply(
        r#"[{"text": "The API is on v3"}, {"text": "The API left v2", "valid_to": "2027-01-01"}]"#,
    );
    assert!(e.process_next_enrichment().unwrap());
    let facts = memories(&e, "mem:knowledge:");
    assert_eq!(facts.len(), 2, "{facts:?}");

    let inherited = facts
        .iter()
        .find(|f| f["content"] == "The API is on v3")
        .unwrap();
    assert_eq!(inherited["valid_to"], local_midnight(2026, 6, 1));
    assert_eq!(
        inherited["valid_to_from"], source,
        "marked as the source's end"
    );
    assert_eq!(inherited["valid_from"], local_midnight(2026, 3, 1));

    let own = facts
        .iter()
        .find(|f| f["content"] == "The API left v2")
        .unwrap();
    assert_eq!(own["valid_to"], local_midnight(2027, 1, 1));
    assert!(
        !own.contains_key("valid_to_from"),
        "its own end is not the source's"
    );
}

/// Serves Anthropic's models only, as `omnimem_llm::Models` does with no
/// Mistral key.
struct NoMistralKey(Scripted);

impl LanguageModel for NoMistralKey {
    fn complete(&self, model: &str, prompt: &str, max_tokens: u32) -> Result<String, LlmError> {
        self.0.complete(model, prompt, max_tokens)
    }
    fn serves(&self, model: &str) -> bool {
        !model.starts_with("mistral:")
    }
}

#[test]
fn a_model_setting_whose_provider_has_no_key_turns_that_feature_off_without_asking() {
    let model = Arc::new(NoMistralKey(Scripted::default()));
    model.0.reply(r#"[{"text": "never read"}]"#);
    let config = EngineConfig {
        fact_extraction_model: "mistral:mistral-small-latest".to_owned(),
        ..EngineConfig::default()
    };
    let engine = Engine::new(
        Arc::new(Store::open_in_memory().unwrap()),
        Arc::new(Words),
        config,
    )
    .with_llm(model.clone());
    assert!(
        engine
            .extract_facts("Postgres 17 is the database.")
            .is_empty()
    );
    assert!(
        model.0.calls().is_empty(),
        "nothing is sent to a provider without a key"
    );
    assert!(engine.llm_for("claude-haiku-5-5").is_some());
    assert!(engine.llm_for("mistral:mistral-small-latest").is_none());
}

#[test]
fn a_mistral_model_setting_is_passed_to_the_model_as_written() {
    let model = Arc::new(Scripted::default());
    model.reply(r#"[{"text": "Postgres 17 is the database"}]"#);
    let config = EngineConfig {
        fact_extraction_model: "mistral:mistral-small-latest".to_owned(),
        ..EngineConfig::default()
    };
    let engine = engine_with(config, Some(model.clone()));
    let facts = engine.extract_facts("Postgres 17 is the database.");
    assert_eq!(facts.len(), 1);
    assert_eq!(model.calls()[0].0, "mistral:mistral-small-latest");
}
