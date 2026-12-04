//! The core tools' refusals and edge cases: validation wording, lifecycle
//! calls made by query, domain filter notices, and what a backup or a restore
//! answers when a file is not what it should be. A real store (SQLite in
//! memory) and the bag-of-words embedder `tools.rs` uses.

use std::fs;
use std::path::PathBuf;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};

use omnimem_core::{EmbeddingError, TextEmbedder, VECTOR_DIM};
use omnimem_engine::{
    DocumentOptions, DomainFilter, Engine, EngineConfig, EngineError, RecallOptions,
    RememberOptions,
};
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

fn engine() -> Engine {
    engine_with(EngineConfig::default())
}

fn engine_with(config: EngineConfig) -> Engine {
    Engine::new(
        Arc::new(Store::open_in_memory().unwrap()),
        Arc::new(Words),
        config,
    )
}

/// A memory written straight into the store; `extra` overrides the defaults.
fn put(e: &Engine, key: &str, content: &str, extra: &[(&str, &str)]) {
    let now = omnimem_engine::pyfmt::now_str();
    let mut f: Fields = [
        ("content", content),
        ("state", "active"),
        ("surface_score", "1.0"),
        ("experience_weight", "1.0"),
        ("created_at", now.as_str()),
        ("updated_at", now.as_str()),
    ]
    .iter()
    .map(|(k, v)| ((*k).to_owned(), (*v).to_owned()))
    .collect();
    f.extend(
        extra
            .iter()
            .map(|(k, v)| ((*k).to_owned(), (*v).to_owned())),
    );
    e.store().upsert(key, &f, Some(&vector(content))).unwrap();
}

fn field(e: &Engine, key: &str, name: &str) -> Option<String> {
    e.store()
        .get(key)
        .unwrap()
        .and_then(|f| f.get(name).cloned())
}

fn invalid(result: Result<Value, EngineError>) -> String {
    match result {
        Err(EngineError::Invalid(message)) => message,
        other => panic!("expected a validation error, got {other:?}"),
    }
}

fn keys(results: &Value) -> Vec<String> {
    results
        .as_array()
        .unwrap()
        .iter()
        .filter_map(|r| r.get("key").and_then(Value::as_str).map(str::to_owned))
        .collect()
}

/// A folder of this test's own under the system's temporary one, removed
/// when the test ends however it ends.
struct Scratch(PathBuf);

impl Scratch {
    fn new(name: &str) -> Self {
        let dir = std::env::temp_dir().join(format!(
            "omnimem-engine-toolscov-{name}-{}",
            std::process::id()
        ));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir).unwrap();
        Self(dir)
    }

    fn backups(&self) -> PathBuf {
        self.0.join("backups")
    }

    /// An engine whose backups go in this folder.
    fn engine(&self) -> Engine {
        engine_with(EngineConfig {
            backup_dir: self.backups(),
            ..EngineConfig::default()
        })
    }

    /// A file in the backups folder, as if someone had put it there.
    fn backup(&self, name: &str, contents: &[u8]) {
        fs::create_dir_all(self.backups()).unwrap();
        fs::write(self.backups().join(name), contents).unwrap();
    }
}

impl Drop for Scratch {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

/// `count` paragraphs with no word in common, so none is a duplicate.
fn paragraphs(count: usize) -> String {
    (0..count)
        .map(|i| format!("alpha{i} bravo{i} charlie{i}"))
        .collect::<Vec<_>>()
        .join("\n\n")
}

fn document(e: &Engine, content: &str, strategy: &str, mode: Option<&str>) -> Value {
    e.remember_document(
        content,
        &DocumentOptions {
            chunk_strategy: strategy,
            mode,
            ..DocumentOptions::default()
        },
    )
    .unwrap()
}

// -- remember_document ---------------------------------------------------------

#[test]
fn documents_refuse_what_they_cannot_chunk() {
    let e = engine();
    let doc = |content: &str, strategy: &str, namespace: &str, size, mode| {
        invalid(e.remember_document(
            content,
            &DocumentOptions {
                chunk_strategy: strategy,
                namespace,
                chunk_size: size,
                mode,
                ..DocumentOptions::default()
            },
        ))
    };
    assert_eq!(
        doc("some text", "pages", "episodic", None, None),
        "Invalid chunk_strategy 'pages'. Must be one of: fixed_tokens, paragraphs, sentences, turn_pairs"
    );
    assert_eq!(
        doc("some text", "fixed_tokens", "episodic", Some(5), None),
        "chunk_size must be >= 20"
    );
    assert_eq!(
        doc("some text", "paragraphs", "episodic", None, Some("fast")),
        "Invalid mode 'fast'. Must be 'full' or 'raw'."
    );
    assert_eq!(
        doc("some text", "paragraphs", "skill", None, None),
        "Invalid namespace 'skill'. Must be one of: episodic, knowledge, preference, project"
    );
    assert_eq!(
        doc("   ", "paragraphs", "episodic", None, None),
        "Content cannot be empty"
    );
    assert_eq!(
        doc(
            &paragraphs(201),
            "paragraphs",
            "episodic",
            None,
            Some("raw")
        ),
        "Document splits into 201 chunks. Maximum is 200; raise chunk_size or split the document."
    );
    assert_eq!(
        e.health().unwrap()["records"]["episodic"],
        json!(0),
        "a refused document stores none of its chunks"
    );
}

#[test]
fn a_document_of_nothing_but_speaker_labels_stores_nothing() {
    let e = engine();
    assert_eq!(
        document(&e, "User:\nAssistant:", "turn_pairs", None),
        json!({"doc_id": null, "keys": [], "chunks_stored": 0})
    );
    assert_eq!(e.queue_status().unwrap(), json!({"pending": 0}));
}

#[test]
fn a_document_past_the_enrichment_cap_is_stored_and_says_why_it_was_not_enriched() {
    let e = engine();
    let out = document(&e, &paragraphs(51), "paragraphs", None);
    assert_eq!(out["chunks_stored"], json!(51));
    assert_eq!(out["chunks_total"], json!(51));
    assert_eq!(out["duplicates_skipped"], json!(0));
    assert_eq!(out["mode"], "full");
    assert_eq!(out["enrichment"], "none");
    assert_eq!(
        out["note"],
        "Stored without enrichment: 51 chunks is above the 50 that one document may queue. \
         Raise chunk_size or split the document to have it enriched."
    );
    assert_eq!(e.queue_status().unwrap(), json!({"pending": 0}));

    // Raw mode never enriches, so it has nothing to explain.
    let raw = document(&engine(), &paragraphs(51), "paragraphs", Some("raw"));
    assert_eq!(raw["enrichment"], "none");
    assert!(raw.get("note").is_none());
}

#[test]
fn batch_mode_queues_one_job_for_a_whole_document() {
    let batch = engine_with(EngineConfig {
        enrichment_batch_mode: true,
        ..EngineConfig::default()
    });
    let out = document(&batch, &paragraphs(3), "paragraphs", None);
    assert_eq!(out["enrichment"], "batch_queued");
    assert_eq!(out["chunks_stored"], json!(3));
    assert_eq!(batch.queue_status().unwrap(), json!({"pending": 1}));

    let each = engine();
    let out = document(&each, &paragraphs(3), "paragraphs", None);
    assert_eq!(out["enrichment"], "queued");
    assert_eq!(each.queue_status().unwrap(), json!({"pending": 3}));

    // Knowledge is never enriched, whatever the mode.
    let knowledge = batch
        .remember_document(
            &paragraphs(2),
            &DocumentOptions {
                project: Some("omnimem"),
                namespace: "knowledge",
                ..DocumentOptions::default()
            },
        )
        .unwrap();
    assert_eq!(knowledge["enrichment"], "none");
    assert_eq!(knowledge["licence"], "unknown");
    let key = knowledge["keys"][0].as_str().unwrap();
    assert_eq!(field(&batch, key, "project").as_deref(), Some("omnimem"));
    assert_eq!(field(&batch, key, "chunk_index").as_deref(), Some("0"));
    assert_eq!(
        field(&batch, key, "doc_id"),
        knowledge["doc_id"].as_str().map(str::to_owned)
    );
}

#[test]
fn the_ingest_mode_setting_decides_when_a_call_names_no_mode() {
    let raw = engine_with(EngineConfig {
        ingest_mode: " RAW ".to_owned(),
        ..EngineConfig::default()
    });
    let out = document(&raw, &paragraphs(2), "paragraphs", None);
    assert_eq!(out["mode"], "raw");
    assert_eq!(out["enrichment"], "none");
    assert_eq!(raw.queue_status().unwrap(), json!({"pending": 0}));
    let stored = raw
        .remember("one memory", &RememberOptions::default())
        .unwrap();
    assert!(stored.get("enrichment").is_none());

    let wrong = engine_with(EngineConfig {
        ingest_mode: "sometimes".to_owned(),
        ..EngineConfig::default()
    });
    assert_eq!(
        invalid(wrong.remember("one memory", &RememberOptions::default())),
        "Invalid mode 'sometimes'. Must be 'full' or 'raw'."
    );
}

// -- recall scope ----------------------------------------------------------------

/// Two projects with declared domains and a memory each, plus one memory in
/// a project that declares nothing.
fn routed() -> Engine {
    let e = engine();
    put(
        &e,
        "mem:project:omnimem",
        "semantic memory server",
        &[("project_name", "omnimem"), ("domains", "python,docker")],
    );
    put(
        &e,
        "mem:project:site",
        "the public website",
        &[("project_name", "site"), ("domains", "hugo")],
    );
    put(
        &e,
        "mem:episodic:py",
        "python packaging with uv",
        &[("project", "omnimem")],
    );
    put(
        &e,
        "mem:episodic:hugo",
        "python packaging with uv for the site",
        &[("project", "site")],
    );
    put(
        &e,
        "mem:episodic:elsewhere",
        "python packaging with uv tips",
        &[("project", "other")],
    );
    e
}

const QUERY: &str = "python packaging with uv";

fn many(domains: &[&str]) -> DomainFilter {
    DomainFilter::Many(domains.iter().map(|d| (*d).to_owned()).collect())
}

#[test]
fn a_project_outside_the_domains_asked_for_matches_nothing_and_says_so() {
    let e = routed();
    let one = e
        .recall(
            QUERY,
            &RecallOptions {
                project_filter: Some("other"),
                domain_filter: Some(&DomainFilter::One("python".into())),
                ..RecallOptions::default()
            },
        )
        .unwrap();
    assert_eq!(
        one,
        json!([{
            "result_type": "domain_filter_notice",
            "domain_filter": ["python"],
            "project_filter": "other",
            "applied": true,
            "projects": [],
            "note": "Project 'other' does not declare this domain, so nothing matches both filters.",
        }])
    );

    let several = e
        .recall(
            QUERY,
            &RecallOptions {
                project_filter: Some("other"),
                domain_filter: Some(&many(&["python", "hugo"])),
                ..RecallOptions::default()
            },
        )
        .unwrap();
    assert_eq!(several.as_array().unwrap().len(), 1);
    assert_eq!(
        several[0]["note"],
        "Project 'other' does not declare any of these domains, so nothing matches both filters."
    );

    // A project that does declare the domain is searched as usual.
    let declared = e
        .recall(
            QUERY,
            &RecallOptions {
                project_filter: Some("omnimem"),
                domain_filter: Some(&many(&["python", "hugo"])),
                ..RecallOptions::default()
            },
        )
        .unwrap();
    assert_eq!(keys(&declared), ["mem:episodic:py"]);
}

#[test]
fn domains_no_project_declares_are_reported_whether_or_not_others_matched() {
    let e = routed();
    let none = e
        .recall(
            QUERY,
            &RecallOptions {
                domain_filter: Some(&many(&["rust", "elixir"])),
                ..RecallOptions::default()
            },
        )
        .unwrap();
    assert_eq!(none[0]["result_type"], "domain_filter_notice");
    assert_eq!(none[0]["applied"], false);
    assert_eq!(none[0]["unmatched_domains"], json!(["rust", "elixir"]));
    assert_eq!(
        none[0]["note"],
        "No project declares any of these domains, so the domain filter was not applied and these \
         results span every project. Run compile_project_domains(project_name) or \
         list_projects(domain=...) to see what is declared."
    );
    assert_eq!(keys(&none).len(), 3, "every project is searched");

    let one = e
        .recall(
            QUERY,
            &RecallOptions {
                domain_filter: Some(&many(&["rust"])),
                ..RecallOptions::default()
            },
        )
        .unwrap();
    assert!(
        one[0]["note"]
            .as_str()
            .unwrap()
            .starts_with("No project declares this domain,")
    );

    let some = e
        .recall(
            QUERY,
            &RecallOptions {
                domain_filter: Some(&many(&["python", "rust"])),
                ..RecallOptions::default()
            },
        )
        .unwrap();
    assert_eq!(
        some[0],
        json!({
            "result_type": "domain_filter_notice",
            "domain_filter": ["python", "rust"],
            "unmatched_domains": ["rust"],
            "applied": true,
            "projects": ["omnimem"],
            "note": "Filtered on the domains that matched; no project declares rust.",
        })
    );
    assert_eq!(keys(&some), ["mem:episodic:py"]);

    // An empty filter is no filter, and says nothing.
    let unfiltered = e
        .recall(
            QUERY,
            &RecallOptions {
                domain_filter: Some(&DomainFilter::One(String::new())),
                ..RecallOptions::default()
            },
        )
        .unwrap();
    assert_eq!(keys(&unfiltered).len(), 3);
    assert!(unfiltered[0].get("result_type").is_none());
    let unfiltered = e
        .recall(
            QUERY,
            &RecallOptions {
                domain_filter: Some(&many(&[])),
                ..RecallOptions::default()
            },
        )
        .unwrap();
    assert_eq!(keys(&unfiltered).len(), 3);
}

#[test]
fn recall_index_reports_the_domain_filter_beside_its_results() {
    let e = routed();
    let index = |project: Option<&str>, filter: &DomainFilter| {
        e.recall_index(
            QUERY,
            100,
            &RecallOptions {
                project_filter: project,
                domain_filter: Some(filter),
                ..RecallOptions::default()
            },
        )
        .unwrap()
    };

    let empty = index(Some("other"), &DomainFilter::One("python".into()));
    assert_eq!(empty["results"], json!([]));
    assert_eq!(empty["token_estimate"], json!({"index": 0, "full": 0}));
    assert_eq!(empty["domain_filter"]["projects"], json!([]));
    assert_eq!(
        empty["domain_filter"]["note"],
        "Project 'other' does not declare this domain, so nothing matches both filters."
    );

    let one = index(None, &DomainFilter::One("python".into()));
    assert_eq!(keys(&one["results"]), ["mem:episodic:py"]);
    assert_eq!(
        one["domain_filter"],
        json!({"domain_filter": ["python"], "applied": true, "projects": ["omnimem"]})
    );

    let both = index(None, &many(&["python", "hugo"]));
    assert_eq!(
        both["domain_filter"],
        json!({
            "domain_filter": ["python", "hugo"],
            "applied": true,
            "projects": ["omnimem", "site"],
        })
    );
    assert_eq!(keys(&both["results"]).len(), 2);

    let partial = index(None, &many(&["python", "rust"]));
    assert_eq!(
        partial["domain_filter"]["unmatched_domains"],
        json!(["rust"])
    );
    assert_eq!(partial["domain_filter"]["applied"], true);

    let unmatched = index(None, &many(&["rust"]));
    assert_eq!(unmatched["domain_filter"]["applied"], false);
    assert_eq!(keys(&unmatched["results"]).len(), 3);

    // No filter, no `domain_filter` key at all.
    let plain = e
        .recall_index(QUERY, 100, &RecallOptions::default())
        .unwrap();
    assert!(plain.get("domain_filter").is_none());
}

#[test]
fn recall_index_clamps_what_it_is_asked_for_and_flags_unknown_licences() {
    let e = engine();
    let long = "word ".repeat(200);
    put(&e, "mem:episodic:long", long.trim(), &[]);
    put(
        &e,
        "mem:knowledge:article",
        "word word word from an article",
        &[
            ("licence", "unknown"),
            ("provenance", "retrieved"),
            ("project", "reading"),
        ],
    );
    let snippet = |length: i64| {
        let out = e
            .recall_index(
                "word word word",
                length,
                &RecallOptions {
                    top_k: 10,
                    ..RecallOptions::default()
                },
            )
            .unwrap();
        let long = out["results"]
            .as_array()
            .unwrap()
            .iter()
            .find(|r| r["key"] == "mem:episodic:long")
            .unwrap()
            .clone();
        long["snippet"].as_str().unwrap().chars().count()
    };
    assert_eq!(snippet(1), 53, "never shorter than 50, plus the ellipsis");
    assert_eq!(snippet(9999), 503, "never longer than 500");

    let top = e
        .recall_index(
            "word word word",
            100,
            &RecallOptions {
                top_k: 0,
                ..RecallOptions::default()
            },
        )
        .unwrap();
    assert_eq!(
        top["results"].as_array().unwrap().len(),
        1,
        "top_k is at least 1"
    );

    let out = e
        .recall_index(
            "word word word",
            100,
            &RecallOptions {
                top_k: 10,
                ..RecallOptions::default()
            },
        )
        .unwrap();
    let article = out["results"]
        .as_array()
        .unwrap()
        .iter()
        .find(|r| r["key"] == "mem:knowledge:article")
        .unwrap();
    assert_eq!(article["licence"], "unknown");
    assert_eq!(article["provenance"], "retrieved");
    assert_eq!(article["project"], "reading");
    assert_eq!(article["trust"], "accepted");
    assert_eq!(
        out["licence_notice"]["unclassified"],
        json!(["mem:knowledge:article"])
    );
    assert!(
        out["licence_notice"]["note"]
            .as_str()
            .unwrap()
            .starts_with("1 result above has no recorded redistribution licence.")
    );
}

#[test]
fn recall_validates_its_namespaces_and_project_before_searching() {
    let e = engine();
    let namespaces = vec!["episodic".to_owned(), "skill".to_owned()];
    assert_eq!(
        invalid(e.recall(
            "anything",
            &RecallOptions {
                namespaces: Some(&namespaces),
                ..RecallOptions::default()
            },
        )),
        "Invalid namespace 'skill'. Must be one of: episodic, knowledge, preference, project"
    );
    assert_eq!(
        invalid(e.recall_index(
            "anything",
            100,
            &RecallOptions {
                namespaces: Some(&namespaces),
                ..RecallOptions::default()
            },
        )),
        "Invalid namespace 'skill'. Must be one of: episodic, knowledge, preference, project"
    );
    assert_eq!(
        invalid(e.recall(
            "anything",
            &RecallOptions {
                project_filter: Some("bad/name"),
                ..RecallOptions::default()
            },
        )),
        "Project name contains invalid characters. Only alphanumeric, hyphens, underscores, dots, and spaces are allowed."
    );
    let long = "p".repeat(201);
    assert_eq!(
        invalid(e.recall_index(
            "anything",
            100,
            &RecallOptions {
                project_filter: Some(&long),
                ..RecallOptions::default()
            },
        )),
        "Project name must be 1-200 characters"
    );
    // An empty project filter is no filter.
    assert_eq!(
        e.recall(
            "anything",
            &RecallOptions {
                project_filter: Some(""),
                ..RecallOptions::default()
            },
        )
        .unwrap(),
        json!([])
    );
}

// -- recall_detail -------------------------------------------------------------

#[test]
fn recall_detail_reads_only_memory_keys_and_says_which_are_missing() {
    let e = engine();
    assert_eq!(
        e.recall_detail(&["log:recall:1".to_owned(), "nope".to_owned()])
            .unwrap(),
        json!([])
    );
    assert_eq!(e.recall_detail(&[]).unwrap(), json!([]));

    put(
        &e,
        "mem:knowledge:full",
        "the article said so",
        &[
            ("project", "reading"),
            ("tags", "[]"),
            ("source_url", "https://example.org/a"),
            ("superseded_by", "mem:knowledge:newer"),
            ("lesson", "read the changelog"),
            ("outcome", "succeeded"),
            ("effort_score", "4.0"),
            ("licence", "open"),
            ("licence_note", "CC-BY-4.0"),
        ],
    );
    let detail = e
        .recall_detail(&[
            "mem:knowledge:full".to_owned(),
            "skip me".to_owned(),
            "mem:episodic:gone".to_owned(),
        ])
        .unwrap();
    assert_eq!(detail.as_array().unwrap().len(), 2);
    let full = &detail[0];
    assert_eq!(full["namespace"], "knowledge");
    assert_eq!(full["state"], "active");
    assert_eq!(full["trust"], "accepted");
    assert_eq!(full["project"], "reading");
    assert_eq!(full["source_url"], "https://example.org/a");
    assert_eq!(full["superseded_by"], "mem:knowledge:newer");
    assert_eq!(full["lesson"], "read the changelog");
    assert_eq!(full["outcome"], "succeeded");
    assert_eq!(full["effort_score"], json!(4));
    assert_eq!(full["licence"], "open");
    assert_eq!(full["licence_note"], "CC-BY-4.0");
    assert!(full.get("tags").is_none(), "an empty tag list is left out");
    assert!(full.get("breakthrough").is_none());
    assert_eq!(
        detail[1],
        json!({"key": "mem:episodic:gone", "status": "not_found"})
    );

    // No more than a recall's worth of keys is read in one call.
    let many: Vec<String> = (0..60).map(|i| format!("mem:episodic:m{i}")).collect();
    assert_eq!(
        e.recall_detail(&many).unwrap().as_array().unwrap().len(),
        50
    );
}

// -- lifecycle by key and by query ----------------------------------------------

#[test]
fn lifecycle_tools_refuse_keys_they_may_not_change() {
    let e = engine();
    const ONLY: &str = "Only episodic, knowledge, preference, project memories can be changed.";
    assert_eq!(
        invalid(e.deprioritise("mem:skill:gen:python-local", "noise", None)),
        format!("Cannot deprioritise 'skill' entries. {ONLY}")
    );
    assert_eq!(
        invalid(e.archive("mem:skill:gen:python-local", None)),
        format!("Cannot archive 'skill' entries. {ONLY}")
    );
    assert_eq!(
        invalid(e.reinstate("mem:bogus:1")),
        format!("Cannot reinstate 'bogus' entries. {ONLY}")
    );
    assert_eq!(
        invalid(e.forget("mem:skill:gen:python-local", true)),
        format!("Cannot forget 'skill' entries. {ONLY}")
    );
    assert_eq!(invalid(e.archive("mem:", None)), "Invalid memory key: mem:");
    assert_eq!(
        invalid(e.reinstate("mem:episodic:")),
        "Invalid memory key: mem:episodic:"
    );
    let long = format!("mem:{}", "x".repeat(100));
    assert_eq!(
        invalid(e.forget(&long, false)),
        format!("Invalid memory key: mem:{}", "x".repeat(46)),
        "the key is cut to 50 characters in the message"
    );
    assert_eq!(
        invalid(e.deprioritise("mem:episodic:missing", "noise", None)),
        "Memory key not found: mem:episodic:missing"
    );
}

#[test]
fn reasons_and_hints_are_checked_before_anything_changes() {
    let e = engine();
    put(&e, "mem:episodic:a", "a memory to keep", &[]);
    let long = "r".repeat(2001);
    for result in [
        e.deprioritise("mem:episodic:a", &long, None),
        e.archive("mem:episodic:a", Some(&long)),
        e.suppress_topic("docker", Some(&long)),
    ] {
        assert_eq!(
            invalid(result),
            "reason too long (2001 chars). Maximum is 2000."
        );
    }
    let hints = |h: &str| vec![h.to_owned()];
    assert_eq!(
        invalid(e.deprioritise("mem:episodic:a", "noise", Some(&hints("ab")))),
        "Reinstate hint must be 3-200 characters"
    );
    assert_eq!(
        invalid(e.deprioritise("mem:episodic:a", "noise", Some(&hints("abc\u{7}def")))),
        "Reinstate hint contains control characters"
    );
    assert_eq!(
        field(&e, "mem:episodic:a", "state").as_deref(),
        Some("active")
    );
    assert_eq!(
        e.list_suppressions().unwrap()["suppressed_topics"],
        json!([])
    );

    // An empty hint list is no hints, and a hint is stored trimmed.
    e.deprioritise("mem:episodic:a", "noise", Some(&[]))
        .unwrap();
    assert_eq!(field(&e, "mem:episodic:a", "reinstate_hints"), None);
    e.reinstate("mem:episodic:a").unwrap();
    e.deprioritise("mem:episodic:a", "noise", Some(&hints("  kubernetes  ")))
        .unwrap();
    assert_eq!(
        field(&e, "mem:episodic:a", "reinstate_hints").as_deref(),
        Some(r#"["kubernetes"]"#)
    );
}

/// A memory the query matches exactly, and a fact extracted from it that
/// the query's identifier reaches too.
fn source_and_fact(e: &Engine) {
    put(e, "mem:episodic:src", "ticket ab12345 closed", &[]);
    put(
        e,
        "mem:knowledge:fact",
        "ops closed ticket ab12345 after a long wait on tuesday",
        &[("enriched_from", "mem:episodic:src")],
    );
}

#[test]
fn deprioritising_by_query_takes_a_fact_with_its_source_and_only_once() {
    let e = engine();
    source_and_fact(&e);
    // Both are targets: the source by its words, the fact by the identifier.
    let preview = e.forget("ticket ab12345 closed", false).unwrap();
    assert_eq!(
        keys(&preview["targets"]),
        ["mem:episodic:src", "mem:knowledge:fact"]
    );
    let hints = vec!["ticket".to_owned()];
    let out = e
        .deprioritise("ticket ab12345 closed", "resolved long ago", Some(&hints))
        .unwrap();
    let affected = out["affected"].as_array().unwrap();
    assert_eq!(affected.len(), 1, "{out}");
    assert_eq!(affected[0]["key"], "mem:episodic:src");
    assert_eq!(affected[0]["previous_state"], "active");
    assert_eq!(affected[0]["new_state"], "deprioritised");
    assert_eq!(affected[0]["derived_facts"], json!(1));
    assert!(out.get("nearest").is_none());

    assert_eq!(
        field(&e, "mem:episodic:src", "deprioritised_reason").as_deref(),
        Some("resolved long ago")
    );
    assert_eq!(
        field(&e, "mem:episodic:src", "reinstate_hints").as_deref(),
        Some(r#"["ticket"]"#)
    );
    assert_eq!(
        field(&e, "mem:knowledge:fact", "state").as_deref(),
        Some("deprioritised")
    );
    assert_eq!(
        field(&e, "mem:knowledge:fact", "retired_with").as_deref(),
        Some("mem:episodic:src")
    );
    assert_eq!(
        field(&e, "mem:knowledge:fact", "reinstate_hints"),
        None,
        "the hints belong to the memory that was asked about"
    );

    // Reinstating by query brings both back.
    let back = e.reinstate("ticket ab12345 closed").unwrap();
    assert_eq!(keys(&back["affected"]), ["mem:episodic:src"]);
    assert_eq!(back["affected"][0]["new_state"], "active");
    assert_eq!(
        field(&e, "mem:episodic:src", "deprioritised_reason").as_deref(),
        Some("")
    );
    assert_eq!(
        field(&e, "mem:episodic:src", "surface_score").as_deref(),
        Some("1.0")
    );
    assert_eq!(
        field(&e, "mem:knowledge:fact", "state").as_deref(),
        Some("active")
    );
}

#[test]
fn archiving_by_query_takes_a_fact_with_its_source_and_only_once() {
    let e = engine();
    source_and_fact(&e);
    let out = e
        .archive("ticket ab12345 closed", Some("the ticket system is gone"))
        .unwrap();
    assert_eq!(keys(&out["affected"]), ["mem:episodic:src"]);
    assert_eq!(out["affected"][0]["new_state"], "archived");
    assert_eq!(out["affected"][0]["derived_facts"], json!(1));
    assert_eq!(
        field(&e, "mem:episodic:src", "archived_reason").as_deref(),
        Some("the ticket system is gone")
    );
    assert_eq!(
        field(&e, "mem:knowledge:fact", "state").as_deref(),
        Some("archived")
    );

    // Nothing is left to archive, and nothing is close enough to name.
    let again = e.archive("ticket ab12345 closed", None).unwrap();
    assert_eq!(again["affected"], json!([]));
}

#[test]
fn reinstating_by_query_skips_a_fact_its_source_already_brought_back() {
    let e = engine();
    put(&e, "mem:episodic:src", "tailscale exit node flaky", &[]);
    // Linked by its document id alone, so recall shows it beside its source.
    put(
        &e,
        "mem:knowledge:fact",
        "tailscale exit node flaky today",
        &[("source_doc_id", "mem:episodic:src")],
    );
    let down = e
        .deprioritise("mem:episodic:src", "fixed upstream", None)
        .unwrap();
    assert_eq!(down["affected"][0]["derived_facts"], json!(1));

    // Both come back from the recall the tool runs, the source first.
    let hits = e
        .recall(
            "tailscale exit node flaky",
            &RecallOptions {
                top_k: 3,
                ..RecallOptions::default()
            },
        )
        .unwrap();
    assert_eq!(keys(&hits), ["mem:episodic:src", "mem:knowledge:fact"]);
    assert_eq!(hits[1]["state"], "deprioritised");

    let back = e.reinstate("tailscale exit node flaky").unwrap();
    assert_eq!(keys(&back["affected"]), ["mem:episodic:src"]);
    assert_eq!(back["affected"][0]["derived_facts"], json!(1));
    for key in ["mem:episodic:src", "mem:knowledge:fact"] {
        assert_eq!(field(&e, key, "state").as_deref(), Some("active"), "{key}");
    }

    // A loosely related query reinstates nothing.
    e.deprioritise("mem:episodic:src", "fixed upstream", None)
        .unwrap();
    assert_eq!(
        e.reinstate("the node was flaky on a tuesday in march")
            .unwrap(),
        json!({"affected": []})
    );
    assert_eq!(
        field(&e, "mem:episodic:src", "state").as_deref(),
        Some("deprioritised")
    );
}

#[test]
fn a_query_that_matches_nothing_closely_names_the_nearest_memory_instead() {
    let e = engine();
    put(
        &e,
        "mem:episodic:near",
        "the staging database runs postgres sixteen",
        &[],
    );
    let expect_nearest = |reply: &Value| {
        let nearest = &reply["nearest"];
        assert_eq!(nearest["key"], "mem:episodic:near", "{reply}");
        assert_eq!(
            nearest["content"],
            "the staging database runs postgres sixteen"
        );
        assert_eq!(nearest["needed"], json!(0.85));
        assert!(nearest["similarity"].as_f64().unwrap() < 0.85);
        assert!(
            nearest["hint"]
                .as_str()
                .unwrap()
                .starts_with("Nothing was close enough to act on by query.")
        );
    };
    let query = "which postgres does the staging database run";
    let out = e.deprioritise(query, "noise", None).unwrap();
    assert_eq!(out["affected"], json!([]));
    expect_nearest(&out);
    let out = e.archive(query, None).unwrap();
    assert_eq!(out["affected"], json!([]));
    expect_nearest(&out);
    let out = e.forget(query, true).unwrap();
    assert_eq!(out["status"], "not_found");
    expect_nearest(&out);
    assert_eq!(
        field(&e, "mem:episodic:near", "state").as_deref(),
        Some("active")
    );

    // A key that isn't there has no nearest anything.
    assert_eq!(
        e.forget("mem:episodic:missing", true).unwrap(),
        json!({"status": "not_found"})
    );
}

#[test]
fn forget_by_query_reaches_every_memory_naming_the_identifier() {
    let e = engine();
    put(
        &e,
        "mem:episodic:one",
        "customer ALICE@ACME.IO subscribed to the newsletter",
        &[],
    );
    put(
        &e,
        "mem:preference:two",
        "send invoices for alice@acme.io by post",
        &[],
    );
    put(
        &e,
        "mem:episodic:other",
        "customer alice@acme.io.uk asked about pricing",
        &[],
    );
    let preview = e.forget("alice@acme.io", false).unwrap();
    assert_eq!(preview["status"], "preview");
    let mut targets = keys(&preview["targets"]);
    targets.sort();
    assert_eq!(targets, ["mem:episodic:one", "mem:preference:two"]);

    let done = e.forget("alice@acme.io", true).unwrap();
    assert_eq!(done["status"], "deleted");
    assert_eq!(done["deleted_keys"].as_array().unwrap().len(), 2);
    assert!(e.store().get("mem:episodic:one").unwrap().is_none());
    assert!(e.store().get("mem:preference:two").unwrap().is_none());
    assert!(
        e.store().get("mem:episodic:other").unwrap().is_some(),
        "another address that merely starts the same is left alone"
    );
}

#[test]
fn forget_deletes_a_memory_whose_state_no_transition_accepts() {
    let e = engine();
    put(
        &e,
        "mem:episodic:odd",
        "a row from an old import",
        &[("state", "bogus")],
    );
    assert_eq!(
        invalid(e.archive("mem:episodic:odd", None)),
        "'bogus' is not a valid MemoryState"
    );
    assert_eq!(
        e.forget("mem:episodic:odd", true).unwrap(),
        json!({"status": "deleted", "deleted_keys": ["mem:episodic:odd"]})
    );
    assert!(e.store().get("mem:episodic:odd").unwrap().is_none());
}

// -- suppression -----------------------------------------------------------------

#[test]
fn a_topic_must_be_something_that_can_sensibly_be_matched() {
    let e = engine();
    for (topic, message) in [
        ("", "Topic cannot be empty"),
        ("   ", "Topic cannot be empty"),
        ("ab", "Topic too short (min 3 characters)"),
        (" ab ", "Topic too short (min 3 characters)"),
        ("bad\u{0}topic", "Topic contains control characters"),
    ] {
        assert_eq!(invalid(e.suppress_topic(topic, None)), message, "{topic:?}");
    }
    assert_eq!(
        invalid(e.suppress_topic(&"t".repeat(201), None)),
        "Topic too long (max 200 characters)"
    );
    assert_eq!(
        e.list_suppressions().unwrap(),
        json!({"suppressed_topics": []})
    );

    // Stored trimmed and lowercased; the reply repeats what was asked.
    assert_eq!(
        e.suppress_topic(" Kubernetes ", None).unwrap(),
        json!({"topic": " Kubernetes "})
    );
    assert_eq!(
        e.list_suppressions().unwrap(),
        json!({"suppressed_topics": ["kubernetes"]})
    );
    assert_eq!(
        e.unsuppress_topic("KUBERNETES").unwrap(),
        json!({"topic": "KUBERNETES"})
    );
    assert_eq!(
        e.list_suppressions().unwrap(),
        json!({"suppressed_topics": []})
    );
}

#[test]
fn find_duplicates_validates_its_scope() {
    let e = engine();
    assert_eq!(
        invalid(e.find_duplicates("skill", None, None)),
        "Invalid namespace 'skill'. Must be one of: episodic, knowledge, preference, project"
    );
    assert_eq!(
        invalid(e.find_duplicates("episodic", None, Some("a/b"))),
        "Project name contains invalid characters. Only alphanumeric, hyphens, underscores, dots, and spaces are allowed."
    );
    assert_eq!(
        e.find_duplicates("preference", Some(0.9), Some(""))
            .unwrap(),
        json!({"namespace": "preference", "clusters": []})
    );
}

// -- backups -----------------------------------------------------------------------

const BAD_FILENAME: &str = "Invalid filename. Only alphanumeric characters, underscores, hyphens, and dots are allowed, and the file must end in .json";

fn error(message: &str) -> Value {
    json!({"status": "error", "message": message})
}

#[test]
fn backup_filenames_are_checked_before_anything_is_read_or_written() {
    let scratch = Scratch::new("names");
    let e = scratch.engine();
    put(&e, "mem:episodic:b", "backed up memory", &[]);
    let long = format!("{}.json", "a".repeat(251));
    for (name, message) in [
        ("", "Filename cannot be empty"),
        ("notes.txt", BAD_FILENAME),
        ("../escape.json", BAD_FILENAME),
        (".hidden.json", BAD_FILENAME),
        ("sub/dir.json", BAD_FILENAME),
        (long.as_str(), "Filename too long (max 255 characters)"),
    ] {
        assert_eq!(
            e.dump_to_file(Some(name)).unwrap(),
            error(message),
            "{name}"
        );
        assert_eq!(
            e.restore_from_file(name, false).unwrap(),
            error(message),
            "{name}"
        );
    }
    assert!(!scratch.backups().exists(), "nothing was written");
    assert_eq!(e.list_backups().unwrap(), json!({"backups": []}));
}

#[test]
fn a_backup_is_named_for_the_moment_and_never_written_over() {
    let scratch = Scratch::new("overwrite");
    let e = scratch.engine();
    put(&e, "mem:episodic:b", "backed up memory", &[]);

    let dated = e.dump_to_file(None).unwrap();
    let name = dated["filename"].as_str().unwrap();
    let stamp = name
        .strip_prefix("memory_backup_")
        .and_then(|rest| rest.strip_suffix(".json"))
        .unwrap_or_else(|| panic!("unexpected name {name}"));
    assert_eq!(stamp.len(), 15, "YYYYmmdd_HHMMSS: {stamp}");
    assert!(stamp.chars().enumerate().all(|(i, c)| if i == 8 {
        c == '_'
    } else {
        c.is_ascii_digit()
    }));
    assert_eq!(
        dated["path"],
        scratch.backups().join(name).display().to_string()
    );
    assert_eq!(dated["total_keys"], json!(1));

    e.dump_to_file(Some("kept.json")).unwrap();
    let first = fs::read(scratch.backups().join("kept.json")).unwrap();
    put(&e, "mem:episodic:c", "written after the backup", &[]);
    assert_eq!(
        e.dump_to_file(Some("kept.json")).unwrap(),
        error("Failed to write backup file")
    );
    assert_eq!(
        fs::read(scratch.backups().join("kept.json")).unwrap(),
        first,
        "the copy already on disk is untouched"
    );

    // Only backups are listed: not other files, nor a folder named like one.
    fs::write(scratch.backups().join("notes.txt"), "not a backup").unwrap();
    fs::create_dir(scratch.backups().join("folder.json")).unwrap();
    let listed = e.list_backups().unwrap();
    let mut names: Vec<&str> = listed["backups"]
        .as_array()
        .unwrap()
        .iter()
        .map(|b| b["filename"].as_str().unwrap())
        .collect();
    names.sort_unstable();
    let mut expected = vec!["kept.json", name];
    expected.sort_unstable();
    assert_eq!(names, expected);
    for backup in listed["backups"].as_array().unwrap() {
        assert!(backup["size_kb"].as_f64().unwrap() > 0.0);
        let created = backup["created_at"].as_str().unwrap();
        assert_eq!(created.len(), 20, "{created}");
        assert!(created.ends_with('Z'));
    }
}

#[test]
fn a_backup_carries_the_audit_log_only_when_asked_and_a_restore_merges_it_once() {
    let scratch = Scratch::new("audit");
    let e = scratch.engine();
    put(&e, "mem:episodic:b", "backed up memory", &[]);
    e.archive("mem:episodic:b", Some("kept for the record"))
        .unwrap();

    let plain = e.dump_to_file(Some("plain.json")).unwrap();
    assert!(plain.get("audit").is_none());
    let with = e
        .dump_to_file_with(Some("with_audit.json"), false, true)
        .unwrap();
    let rows = with["audit"].as_u64().unwrap();
    assert!(rows >= 1, "the archive was logged: {with}");
    assert!(with.get("feeds").is_none());

    let dry = e.restore_from_file("with_audit.json", true).unwrap();
    assert_eq!(dry["status"], "dry_run");
    assert_eq!(dry["audit_in_backup"], json!(rows));
    assert!(dry.get("feeds_in_backup").is_none());
    assert!(dry.get("daydream_in_backup").is_none());

    let same = e.restore_from_file("with_audit.json", false).unwrap();
    assert_eq!(
        same["audit"],
        json!({"added": 0, "already_present": rows}),
        "restoring onto the store the backup came from adds nothing"
    );

    let other = scratch.engine();
    let fresh = other.restore_from_file("with_audit.json", false).unwrap();
    assert_eq!(fresh["status"], "restored");
    assert_eq!(fresh["audit"]["added"], json!(rows));
    assert_eq!(fresh["audit"]["already_present"], json!(0));
    assert!(
        other
            .restore_from_file("plain.json", false)
            .unwrap()
            .get("audit")
            .is_none()
    );
}

#[test]
fn a_restore_says_what_is_wrong_with_a_file_it_cannot_use() {
    let scratch = Scratch::new("refusals");
    let e = scratch.engine();
    scratch.backup("binary.json", &[0xff, 0xfe, 0x00]);
    scratch.backup("broken.json", b"{not json");
    scratch.backup("list.json", b"[]");
    scratch.backup("data.json", br#"{"data": []}"#);
    scratch.backup("feeds.json", br#"{"data": {}, "feeds": "all of them"}"#);
    scratch.backup("audit.json", br#"{"data": {}, "audit": {}}"#);
    scratch.backup("daydream.json", br#"{"data": {}, "daydream": []}"#);
    scratch.backup("prefix.json", br#"{"data": {"evil:key": {"a": "b"}}}"#);
    let long_key = format!("config:{}", "k".repeat(80));
    scratch.backup(
        "longprefix.json",
        json!({"data": {long_key.as_str(): {}}})
            .to_string()
            .as_bytes(),
    );
    for (name, message) in [
        ("missing.json", "Backup file not found".to_owned()),
        ("binary.json", "Failed to read backup file".to_owned()),
        ("broken.json", "Invalid JSON".to_owned()),
        ("list.json", "Invalid backup format".to_owned()),
        ("data.json", "Invalid backup data format".to_owned()),
        ("feeds.json", "Invalid backup feeds format".to_owned()),
        ("audit.json", "Invalid backup audit format".to_owned()),
        ("daydream.json", "Invalid backup daydream format".to_owned()),
        (
            "prefix.json",
            "Backup contains invalid key prefix: evil:key".to_owned(),
        ),
        (
            "longprefix.json",
            format!(
                "Backup contains invalid key prefix: config:{}",
                "k".repeat(43)
            ),
        ),
    ] {
        for dry_run in [true, false] {
            assert_eq!(
                e.restore_from_file(name, dry_run).unwrap(),
                error(&message),
                "{name}"
            );
        }
    }
    assert_eq!(e.health().unwrap()["records"]["episodic"], json!(0));
}

#[test]
fn a_backup_past_the_size_cap_is_refused_unread() {
    let scratch = Scratch::new("huge");
    let e = scratch.engine();
    fs::create_dir_all(scratch.backups()).unwrap();
    // A sparse file: the length is all that is checked, and all that exists.
    let file = fs::File::create(scratch.backups().join("huge.json")).unwrap();
    file.set_len(100 * 1024 * 1024 + 1).unwrap();
    drop(file);
    assert_eq!(
        e.restore_from_file("huge.json", false).unwrap(),
        error("Backup file too large (100 MB). Maximum is 100 MB.")
    );
}

#[test]
fn a_dry_run_counts_what_a_backup_holds_without_restoring_it() {
    let scratch = Scratch::new("dryrun");
    let e = scratch.engine();

    // No `data` at all reads as an empty backup, as 6.x read it.
    scratch.backup("empty.json", b"{}");
    assert_eq!(
        e.restore_from_file("empty.json", true).unwrap(),
        json!({"status": "dry_run", "total_keys_in_backup": 0, "metadata": {}})
    );
    assert_eq!(
        e.restore_from_file("empty.json", false).unwrap(),
        json!({
            "status": "restored",
            "restored_keys": 0,
            "skipped_keys": 0,
            "re_embedded": 0,
            "filename": "empty.json",
        })
    );

    scratch.backup(
        "nulls.json",
        br#"{"metadata": {"version": "6.7.2"}, "data": {"mem:episodic:a": {"content": "x"}},
            "feeds": null, "audit": null, "daydream": null}"#,
    );
    assert_eq!(
        e.restore_from_file("nulls.json", true).unwrap(),
        json!({
            "status": "dry_run",
            "total_keys_in_backup": 1,
            "metadata": {"version": "6.7.2"},
        })
    );

    scratch.backup(
        "sections.json",
        br#"{"data": {}, "feeds": [{"url": "https://a.example/rss"}], "audit": [],
            "daydream": {"sessions": [{}, {}], "sources": [{}], "scrub_rules": "none"}}"#,
    );
    assert_eq!(
        e.restore_from_file("sections.json", true).unwrap(),
        json!({
            "status": "dry_run",
            "total_keys_in_backup": 0,
            "metadata": {},
            "feeds_in_backup": 1,
            "audit_in_backup": 0,
            "daydream_in_backup": {"sessions": 2, "sources": 1, "scrub_rules": 0},
        })
    );
    assert!(e.store().get("mem:episodic:a").unwrap().is_none());
}

#[test]
fn a_restore_never_raises_trust_and_says_when_it_held_it_back() {
    let scratch = Scratch::new("trust");
    let e = scratch.engine();
    put(
        &e,
        "mem:episodic:held",
        "the deploy key lives in the vault",
        &[("trust", "rejected"), ("updated_at", "1700000000.0")],
    );
    scratch.backup(
        "trust.json",
        json!({"data": {
            "mem:episodic:held": {
                "content": "the deploy key lives in the vault",
                "state": "active",
                "trust": "accepted",
                "updated_at": "1800000000.0",
            },
            "mem:knowledge:fact": {
                "content": "the vault is hashicorp vault",
                "state": "active",
                "trust": "accepted",
                "enriched_from": "mem:episodic:held",
                "updated_at": "1800000000.0",
            },
            "mem:episodic:plain": {
                "content": "an ordinary memory",
                "state": "active",
                "updated_at": "1800000000.0",
            },
        }})
        .to_string()
        .as_bytes(),
    );
    let out = e.restore_from_file("trust.json", false).unwrap();
    assert_eq!(out["status"], "restored");
    assert_eq!(out["restored_keys"], json!(3));
    assert_eq!(out["trust_kept"], json!(1));
    assert_eq!(out["trust_capped"], json!(1));
    assert_eq!(
        field(&e, "mem:episodic:held", "trust").as_deref(),
        Some("rejected"),
        "a file cannot undo a person's rejection"
    );
    assert_eq!(
        field(&e, "mem:knowledge:fact", "trust").as_deref(),
        Some("candidate"),
        "a new extracted fact waits for a person"
    );

    // An ordinary restore's result is the 6.x one, with neither count.
    let other = scratch.engine();
    scratch.backup(
        "plain.json",
        br#"{"data": {"mem:episodic:plain": {"content": "an ordinary memory", "updated_at": "1800000000.0"}}}"#,
    );
    assert_eq!(
        other.restore_from_file("plain.json", false).unwrap(),
        json!({
            "status": "restored",
            "restored_keys": 1,
            "skipped_keys": 0,
            "re_embedded": 1,
            "filename": "plain.json",
        })
    );
}

#[test]
fn restored_feeds_report_a_reading_list_that_is_missing_or_cannot_be_used() {
    let scratch = Scratch::new("feeds");
    let backup =
        br#"{"data": {"mem:episodic:a": {"content": "kept", "updated_at": "1800000000.0"}},
        "feeds": [{"url": "https://a.example/rss", "name": "A"}]}"#;
    scratch.backup("feeds.json", backup);
    let with_list = |path: PathBuf| {
        engine_with(EngineConfig {
            backup_dir: scratch.backups(),
            feeds_path: Some(path),
            ..EngineConfig::default()
        })
    };

    // No reading list on this install: the memories still arrive.
    let none = scratch.engine();
    let out = none.restore_from_file("feeds.json", false).unwrap();
    assert_eq!(out["status"], "restored");
    assert_eq!(
        out["feeds"],
        json!({
            "status": "skipped",
            "in_backup": 1,
            "message": "This install has no reading list to restore feeds into",
        })
    );
    assert!(none.store().get("mem:episodic:a").unwrap().is_some());

    // A list that doesn't parse is left as it is.
    let broken = scratch.0.join("broken.yml");
    fs::write(&broken, "feeds: [unclosed").unwrap();
    let out = with_list(broken.clone())
        .restore_from_file("feeds.json", false)
        .unwrap();
    assert_eq!(out["status"], "restored");
    assert_eq!(out["feeds"]["status"], "error");
    assert_eq!(out["feeds"]["in_backup"], json!(1));
    assert!(
        out["feeds"]["message"]
            .as_str()
            .unwrap()
            .contains("is not valid YAML"),
        "{out}"
    );
    assert_eq!(fs::read_to_string(&broken).unwrap(), "feeds: [unclosed");

    // A list that can't be written: its partial file's name is taken.
    let blocked = scratch.0.join("blocked").join("feeds.yml");
    fs::create_dir_all(blocked.with_extension("yml.partial")).unwrap();
    let out = with_list(blocked.clone())
        .restore_from_file("feeds.json", false)
        .unwrap();
    assert_eq!(out["status"], "restored");
    assert_eq!(out["feeds"]["status"], "error");
    assert!(
        out["feeds"]["message"]
            .as_str()
            .unwrap()
            .starts_with("could not write "),
        "{out}"
    );
    assert!(!blocked.exists());

    // And one that can: the feed is added, and a second restore adds nothing.
    let good = scratch.0.join("good").join("feeds.yml");
    let target = with_list(good.clone());
    let out = target.restore_from_file("feeds.json", false).unwrap();
    assert_eq!(out["feeds"]["status"], "restored");
    assert_eq!(out["feeds"]["added"], json!(1));
    let again = target.restore_from_file("feeds.json", false).unwrap();
    assert_eq!(again["feeds"]["status"], "restored");
    assert_eq!(again["feeds"]["added"], json!(0));
    assert_eq!(again["feeds"]["already_present"], json!(1));
    assert_eq!(omnimem_engine::feeds_file::load(&good).unwrap().len(), 1);
}

#[test]
fn a_backup_fails_rather_than_leave_out_a_reading_list_it_cannot_read() {
    let scratch = Scratch::new("feedsdump");
    let list = scratch.0.join("feeds.yml");
    fs::write(&list, "feeds: [unclosed").unwrap();
    let e = engine_with(EngineConfig {
        backup_dir: scratch.backups(),
        feeds_path: Some(list),
        ..EngineConfig::default()
    });
    put(&e, "mem:episodic:b", "backed up memory", &[]);
    let out = e
        .dump_to_file_with_feeds(Some("with_feeds.json"), true)
        .unwrap();
    assert_eq!(out["status"], "error");
    assert!(
        out["message"]
            .as_str()
            .unwrap()
            .contains("is not valid YAML"),
        "{out}"
    );
    assert!(!scratch.backups().join("with_feeds.json").exists());

    // Not asked for, the list is never opened.
    let out = e.dump_to_file(Some("memories.json")).unwrap();
    assert_eq!(out["total_keys"], json!(1));
    assert!(out.get("feeds").is_none());
}

/// Embeds like `Words` until it is told to fail.
struct Flaky(AtomicBool);

impl TextEmbedder for Flaky {
    fn dimension(&self) -> usize {
        VECTOR_DIM
    }
    fn embed_texts(&self, texts: &[&str]) -> Result<Vec<Vec<f32>>, EmbeddingError> {
        if self.0.load(Ordering::SeqCst) {
            return Err("the model went away".into());
        }
        Ok(texts.iter().map(|t| vector(t)).collect())
    }
}

#[test]
fn a_restore_that_cannot_embed_reports_a_failure_not_a_restore() {
    let scratch = Scratch::new("embedfail");
    scratch.backup(
        "one.json",
        br#"{"data": {"mem:episodic:a": {"content": "needs a vector", "updated_at": "1800000000.0"}}}"#,
    );
    let embedder = Arc::new(Flaky(AtomicBool::new(true)));
    let e = Engine::new(
        Arc::new(Store::open_in_memory().unwrap()),
        embedder.clone(),
        EngineConfig {
            backup_dir: scratch.backups(),
            ..EngineConfig::default()
        },
    );
    assert_eq!(
        e.restore_from_file("one.json", false).unwrap(),
        error("Restore operation failed")
    );

    embedder.0.store(false, Ordering::SeqCst);
    let out = e.restore_from_file("one.json", false).unwrap();
    assert_eq!(out["status"], "restored");
    assert_eq!(
        keys(
            &e.recall("needs a vector", &RecallOptions::default())
                .unwrap()
        ),
        ["mem:episodic:a"]
    );
}

// -- content and what a hit carries ------------------------------------------------

#[test]
fn content_past_the_cap_is_refused_with_its_length() {
    let e = engine();
    let long = "c".repeat(50_001);
    assert_eq!(
        invalid(e.remember(
            &long,
            &RememberOptions {
                mode: Some("raw"),
                ..RememberOptions::default()
            },
        )),
        "Content too long (50001 chars). Maximum is 50000."
    );
    assert_eq!(
        invalid(e.remember_document(
            &long,
            &DocumentOptions {
                mode: Some("raw"),
                ..DocumentOptions::default()
            },
        )),
        "Content too long (50001 chars). Maximum is 50000."
    );
    // The cap counts characters, not bytes, and is inclusive.
    let exactly = "é".repeat(50_000);
    let stored = e
        .remember(
            &exactly,
            &RememberOptions {
                mode: Some("raw"),
                ..RememberOptions::default()
            },
        )
        .unwrap();
    assert!(stored["key"].as_str().unwrap().starts_with("mem:episodic:"));
}

#[test]
fn a_hit_carries_where_it_came_from_and_when_it_happened() {
    let e = engine();
    put(
        &e,
        "mem:knowledge:article",
        "the kernel release notes for october",
        &[
            ("source_url", "https://kernel.example/notes"),
            ("event_date", "1760000000.0"),
            ("licence", "open"),
            ("licence_note", "CC BY 4.0"),
            ("provenance", "retrieved"),
        ],
    );
    let out = e
        .recall("kernel release notes", &RecallOptions::default())
        .unwrap();
    assert_eq!(out.as_array().unwrap().len(), 1, "no licence notice: {out}");
    let hit = &out[0];
    assert_eq!(hit["key"], "mem:knowledge:article");
    assert_eq!(hit["source_url"], "https://kernel.example/notes");
    assert_eq!(hit["event_date"], json!(1_760_000_000.0));
    assert_eq!(hit["licence"], "open");
    assert_eq!(hit["licence_note"], "CC BY 4.0");
    assert_eq!(hit["provenance"], "retrieved");
    assert_eq!(hit["trust"], "accepted");
}

#[test]
fn recall_index_marks_warnings_candidates_and_unaccepted_suggestions() {
    let e = engine();
    put(
        &e,
        "mem:episodic:alpine",
        "tried a small base image",
        &[(
            "abandoned_approaches",
            r#"[{"name": "Alpine", "type": "approach", "reason": "no musl wheels"}]"#,
        )],
    );
    put(&e, "mem:episodic:old", "file watching with inotify", &[]);
    e.deprioritise(
        "mem:episodic:old",
        "docker mounts",
        Some(&["alpine".to_owned()]),
    )
    .unwrap();
    put(
        &e,
        "mem:episodic:suggested",
        "alpine images keep failing the wheel build",
        &[("trust", "candidate"), ("origin", "daydream")],
    );

    let out = e
        .recall_index(
            "should we use alpine images",
            100,
            &RecallOptions {
                top_k: 10,
                ..RecallOptions::default()
            },
        )
        .unwrap();
    let results = out["results"].as_array().unwrap();
    let of = |key: &str, result_type: Option<&str>| {
        results
            .iter()
            .find(|r| {
                r["key"] == key && r.get("result_type").and_then(Value::as_str) == result_type
            })
            .unwrap_or_else(|| panic!("no {key} in {out}"))
    };
    let warning = of("mem:episodic:alpine", Some("abandoned_warning"));
    assert!(
        warning["snippet"]
            .as_str()
            .unwrap()
            .starts_with("Abandoned approach: Alpine")
    );
    assert!(
        warning.get("trust").is_none(),
        "a warning is the graveyard's, not a memory to believe or not"
    );
    let candidate = of("mem:episodic:old", None);
    assert_eq!(candidate["reinstate_candidate"], true);
    assert_eq!(candidate["score"], json!(0.6));
    let suggested = of("mem:episodic:suggested", None);
    assert_eq!(suggested["trust"], "candidate");
    let caveat = suggested["caveat"].as_str().unwrap();
    assert!(!caveat.is_empty());

    // The full recall says the same of each.
    let full = e
        .recall(
            "should we use alpine images",
            &RecallOptions {
                top_k: 10,
                ..RecallOptions::default()
            },
        )
        .unwrap();
    let hit = full
        .as_array()
        .unwrap()
        .iter()
        .find(|r| r["key"] == "mem:episodic:suggested")
        .unwrap();
    assert_eq!(hit["caveat"], caveat);
}
