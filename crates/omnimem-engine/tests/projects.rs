//! Project tools and the tools around them (classification, the audit
//! tools, the briefing and the maintenance pass): what each refuses, what it
//! answers when there is nothing to do, and what the store holds afterwards.
//! A real store (SQLite in memory) and a bag-of-words embedder.

use std::sync::Arc;

use omnimem_core::{EmbeddingError, Namespace, TextEmbedder, VECTOR_DIM};
use omnimem_engine::{DomainFilter, Engine, EngineConfig, EngineError, RecallOptions};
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

fn keys(list: &Value) -> Vec<&str> {
    list.as_array()
        .unwrap()
        .iter()
        .map(|entry| entry["key"].as_str().unwrap())
        .collect()
}

const BAD_NAME: &str = "Project name contains invalid characters. Only alphanumeric, hyphens, underscores, dots, and spaces are allowed.";

// -- project context -----------------------------------------------------------

#[test]
fn every_project_tool_refuses_a_name_that_is_not_one() {
    let e = engine();
    let long = "p".repeat(201);
    for (name, message) in [
        ("a/b", BAD_NAME),
        ("mem:project:x", BAD_NAME),
        ("", "Project name must be 1-200 characters"),
        (long.as_str(), "Project name must be 1-200 characters"),
    ] {
        for result in [
            e.set_project_context(name, "d", "s", "g", "c", None, None),
            e.get_project_context(name),
            e.compile_project_domains(name, false),
            e.update_project_state(name, "state", None),
            e.delete_project(name, false, false),
            e.deprioritise_project(name, false, None, false),
            e.reinstate_project(name, false, false),
            e.compile_project_context(name, false),
        ] {
            assert_eq!(invalid(result), message, "{name:?}");
        }
    }
    // A briefing for no project is fine; for a bad one it is refused.
    assert_eq!(invalid(e.briefing(Some("a/b"), false)), BAD_NAME);
    assert!(e.briefing(Some(""), false).is_ok());
}

#[test]
fn project_context_text_is_capped_field_by_field() {
    let e = engine();
    let short = "s".repeat(2001);
    let long = "l".repeat(10_001);
    let set = |description: &str, stack: &str, goals: &str, state: &str, notes: Option<&str>| {
        invalid(e.set_project_context("alpha", description, stack, goals, state, notes, None))
    };
    assert_eq!(
        set(&short, "s", "g", "c", None),
        "description too long (2001 chars). Maximum is 2000."
    );
    assert_eq!(
        set("d", &short, "g", "c", None),
        "stack too long (2001 chars). Maximum is 2000."
    );
    assert_eq!(
        set("d", "s", &long, "c", None),
        "goals too long (10001 chars). Maximum is 10000."
    );
    assert_eq!(
        set("d", "s", "g", &long, None),
        "current_state too long (10001 chars). Maximum is 10000."
    );
    assert_eq!(
        set("d", "s", "g", "c", Some(&long)),
        "notes too long (10001 chars). Maximum is 10000."
    );
    assert!(e.store().get("mem:project:alpha").unwrap().is_none());

    e.set_project_context("alpha", "d", "s", "g", "c", None, None)
        .unwrap();
    assert_eq!(
        invalid(e.update_project_state("alpha", &long, None)),
        "current_state too long (10001 chars). Maximum is 10000."
    );
    assert_eq!(
        invalid(e.update_project_state("alpha", "fine", Some(&long))),
        "notes too long (10001 chars). Maximum is 10000."
    );
    assert_eq!(
        invalid(e.deprioritise_project("alpha", true, Some(&short), true)),
        "reason too long (2001 chars). Maximum is 2000."
    );
    assert_eq!(
        field(&e, "mem:project:alpha", "current_state").as_deref(),
        Some("c")
    );
}

#[test]
fn a_saved_context_says_which_domains_were_aliases_and_which_were_refused() {
    let e = engine();
    let saved = e
        .set_project_context(
            "alpha",
            "a memory server",
            "python",
            "ship v7",
            "porting",
            Some(""),
            Some(&DomainFilter::One(
                "py, Docker, not a domain!, docker".into(),
            )),
        )
        .unwrap();
    assert_eq!(
        saved,
        json!({
            "project_name": "alpha",
            "domains": ["python", "docker"],
            "resolved_aliases": {"py": "python"},
            "rejected_domains": ["not a domain!"],
        })
    );
    let stored = e.store().get("mem:project:alpha").unwrap().unwrap();
    assert_eq!(stored["domains"], "python,docker");
    assert_eq!(stored["licence"], "own");
    assert_eq!(stored["provenance"], "asserted");
    assert_eq!(stored["content"], "a memory server");
    assert!(!stored.contains_key("notes"), "an empty note is no note");

    // A new project given no domains has none, and the reply leaves them out.
    let bare = e
        .set_project_context("beta", "d", "", "", "", Some("remember the tea"), None)
        .unwrap();
    assert_eq!(bare, json!({"project_name": "beta"}));
    assert_eq!(field(&e, "mem:project:beta", "domains"), None);
    assert_eq!(
        e.get_project_context("beta").unwrap(),
        json!({
            "status": "found",
            "project_name": "beta",
            "description": "d",
            "notes": "remember the tea",
            "state": "active",
            "updated_at": field(&e, "mem:project:beta", "updated_at"),
        }),
        "empty fields are left out of what is read back"
    );
    assert_eq!(
        e.get_project_context("gamma").unwrap(),
        json!({"status": "not_found"})
    );
}

#[test]
fn updating_a_projects_state_keeps_its_notes_unless_new_ones_are_given() {
    let e = engine();
    e.set_project_context("alpha", "d", "s", "g", "start", Some("first note"), None)
        .unwrap();
    assert_eq!(
        e.update_project_state("alpha", "phase two", None).unwrap(),
        json!({"project_name": "alpha"})
    );
    assert_eq!(
        field(&e, "mem:project:alpha", "notes").as_deref(),
        Some("first note")
    );
    e.update_project_state("alpha", "phase three", Some(""))
        .unwrap();
    assert_eq!(field(&e, "mem:project:alpha", "notes").as_deref(), Some(""));
    assert_eq!(
        field(&e, "mem:project:alpha", "current_state").as_deref(),
        Some("phase three")
    );
}

#[test]
fn projects_are_listed_by_name_with_their_loose_entries_counted() {
    let e = engine();
    let long = "a long description ".repeat(10);
    put(
        &e,
        "mem:project:Zeta",
        "z",
        &[
            ("project_name", "Zeta"),
            ("description", long.as_str()),
            ("stack", "rust"),
            ("domains", "rust"),
            ("state", "deprioritised"),
        ],
    );
    put(
        &e,
        "mem:project:alpha",
        "a",
        &[("project_name", "alpha"), ("goals", "ship")],
    );
    // Two entries in the project namespace that are not anyone's context.
    put(&e, "mem:project:01NOTE", "a note", &[("project", "alpha")]);
    put(&e, "mem:project:orphan", "nameless", &[]);

    let all = e.list_projects(None).unwrap();
    assert_eq!(
        all,
        json!({"projects": [
            {"project_name": "alpha", "description": "", "state": "active", "memory_count": 1},
            {"project_name": "orphan", "description": "", "state": "active", "memory_count": 1},
            {
                "project_name": "Zeta",
                "description": long.chars().take(80).collect::<String>(),
                "state": "deprioritised",
                "memory_count": 0,
                "domains": ["rust"],
            },
        ]})
    );

    let rust = e.list_projects(Some("Rust")).unwrap();
    assert_eq!(rust["domain"], "rust");
    assert_eq!(rust["projects"].as_array().unwrap().len(), 1);
    assert!(rust.get("note").is_none());
    let none = e.list_projects(Some("golang")).unwrap();
    assert_eq!(none["projects"], json!([]));
    assert_eq!(
        none["note"],
        format!(
            "No project declares the domain '{}'. Run compile_project_domains(project_name) to \
             suggest domains for a project from its stack and memories.",
            none["domain"].as_str().unwrap()
        )
    );
    assert_eq!(
        e.list_projects(Some("")).unwrap(),
        all,
        "an empty filter is none"
    );
    for bad in ["not a domain!", ",", "  "] {
        assert_eq!(
            invalid(e.list_projects(Some(bad))),
            format!(
                "Invalid domain filter: '{bad}'. Use 1-64 characters of lowercase letters, \
                 digits, hyphens, underscores or dots."
            )
        );
    }
}

// -- domain suggestion -----------------------------------------------------------

#[test]
fn domains_are_suggested_from_the_stack_and_from_tags_however_they_were_stored() {
    let e = engine();
    put(
        &e,
        "mem:project:beta",
        "desc",
        &[
            ("project_name", "beta"),
            ("stack", "Rust, sqlite and various, etc"),
            ("domains", "sqlite"),
        ],
    );
    // Tags as a JSON list with odd members, as a comma string, and absent.
    put(
        &e,
        "mem:episodic:01A",
        "one",
        &[
            ("project", "beta"),
            ("tags", r#"["rust", "docker", "", null, false, 7]"#),
        ],
    );
    put(
        &e,
        "mem:episodic:01B",
        "two",
        &[("project", "beta"), ("tags", "docker, rust , ,")],
    );
    put(
        &e,
        "mem:episodic:01C",
        "three",
        &[("project", "beta"), ("tags", r#"{"not": "a list"}"#)],
    );
    put(
        &e,
        "mem:episodic:01D",
        "four",
        &[("project", "beta"), ("tags", "")],
    );
    put(&e, "mem:episodic:01E", "five", &[("project", "beta")]);
    put(
        &e,
        "mem:episodic:01F",
        "archived work says nothing",
        &[
            ("project", "beta"),
            ("tags", r#"["hugo", "hugo"]"#),
            ("state", "archived"),
        ],
    );
    put(
        &e,
        "mem:episodic:01G",
        "another project's tags",
        &[("project", "other"), ("tags", r#"["hugo", "hugo"]"#)],
    );

    let suggestion = e.suggest_domains_for_project("beta", 10).unwrap();
    assert_eq!(suggestion.existing, ["sqlite"]);
    assert_eq!(suggestion.suggested, ["rust", "docker"]);
    assert_eq!(suggestion.merged, ["sqlite", "rust", "docker"]);
    assert_eq!(
        suggestion.evidence,
        [
            (
                "rust".to_owned(),
                vec!["stack".to_owned(), "tagged on 2 memories".to_owned()]
            ),
            ("docker".to_owned(), vec!["tagged on 2 memories".to_owned()]),
        ],
        "stopwords, single uses, archived memories and other projects give no evidence"
    );
    assert_eq!(
        e.suggest_domains_for_project("beta", 1).unwrap().suggested,
        ["rust"],
        "no more than asked for"
    );
    // A project nobody has described has nothing to go on.
    let unknown = e.suggest_domains_for_project("nobody", 10).unwrap();
    assert!(unknown.existing.is_empty() && unknown.suggested.is_empty());
}

#[test]
fn compiling_domains_says_what_to_do_next() {
    let e = engine();
    put(
        &e,
        "mem:project:beta",
        "desc",
        &[
            ("project_name", "beta"),
            ("stack", "rust"),
            ("domains", "rust"),
        ],
    );
    put(
        &e,
        "mem:project:site",
        "desc",
        &[
            ("project_name", "site"),
            ("stack", "hugo"),
            ("domains", "hugo,rust"),
        ],
    );
    let settled = e.compile_project_domains("beta", true).unwrap();
    assert_eq!(
        settled,
        json!({
            "status": "compiled",
            "project_name": "beta",
            "existing_domains": ["rust"],
            "suggested_domains": [],
            "merged_domains": ["rust"],
            "note": "Nothing new to suggest. Domains are read from the project's stack field and \
                     from tags that recur across its memories — set them by hand with \
                     set_project_context(domains=[...]) if neither carries the signal.",
            "domains_in_use": {"rust": 2, "hugo": 1},
        }),
        "nothing to save, so nothing is"
    );

    e.store()
        .set_field("mem:project:beta", "stack", "rust, docker")
        .unwrap();
    let draft = e.compile_project_domains("beta", false).unwrap();
    assert_eq!(draft["suggested_domains"], json!(["docker"]));
    assert_eq!(draft["evidence"], json!({"docker": ["stack"]}));
    assert_eq!(
        draft["note"],
        "Call again with auto_save=True to store these."
    );
    assert!(draft.get("auto_saved").is_none());
    assert_eq!(
        field(&e, "mem:project:beta", "domains").as_deref(),
        Some("rust")
    );

    let saved = e.compile_project_domains("beta", true).unwrap();
    assert_eq!(saved["auto_saved"], true);
    assert!(saved.get("note").is_none());
    assert_eq!(
        saved["domains_in_use"],
        json!({"rust": 2, "docker": 1, "hugo": 1})
    );
    assert_eq!(
        e.compile_project_domains("nobody", true).unwrap(),
        json!({
            "status": "not_found",
            "project_name": "nobody",
            "note": "No project context stored. Create one with set_project_context() or compile_project_context() first.",
        })
    );
}

#[test]
fn the_domain_migration_leaves_alone_what_it_has_nothing_to_read_from() {
    let e = engine();
    put(
        &e,
        "mem:project:set",
        "desc",
        &[
            ("project_name", "set"),
            ("stack", "rust"),
            ("domains", "hugo"),
        ],
    );
    put(
        &e,
        "mem:project:01NOTE",
        "a loose note",
        &[("project", "set")],
    );
    put(
        &e,
        "mem:project:blank",
        "desc",
        &[("project_name", "blank"), ("stack", ""), ("goals", "")],
    );
    put(
        &e,
        "mem:project:words",
        "desc",
        &[
            ("project_name", "words"),
            ("stack", "various and etc, Python/Docker"),
        ],
    );
    assert_eq!(e.migrate_project_domains().unwrap(), (1, 0));
    assert_eq!(
        field(&e, "mem:project:set", "domains").as_deref(),
        Some("hugo")
    );
    assert_eq!(field(&e, "mem:project:01NOTE", "domains"), None);
    assert_eq!(field(&e, "mem:project:blank", "domains"), None);
    assert_eq!(
        field(&e, "mem:project:words", "domains").as_deref(),
        Some("python,docker")
    );
    // The seeded domains route a recall straight away.
    assert_eq!(
        e.list_projects(Some("docker")).unwrap()["projects"][0]["project_name"],
        "words"
    );
}

// -- bulk tools ------------------------------------------------------------------

/// A project with its context, two active memories in different namespaces
/// and one already archived.
fn gamma() -> Engine {
    let e = engine();
    put(
        &e,
        "mem:project:gamma",
        "desc",
        &[("project_name", "gamma"), ("goals", "g")],
    );
    put(&e, "mem:episodic:01A", "one", &[("project", "gamma")]);
    put(
        &e,
        "mem:episodic:01B",
        "two",
        &[
            ("project", "gamma"),
            ("state", "archived"),
            ("archived_reason", "shelved"),
        ],
    );
    put(&e, "mem:knowledge:01C", "three", &[("project", "gamma")]);
    put(
        &e,
        "mem:episodic:other",
        "elsewhere",
        &[("project", "delta")],
    );
    e
}

#[test]
fn bulk_tools_say_not_found_for_a_project_with_no_memories() {
    let e = gamma();
    assert_eq!(
        e.delete_project("nobody", true, true).unwrap(),
        json!({"status": "not_found", "project_name": "nobody"})
    );
    assert_eq!(
        e.deprioritise_project("nobody", true, None, true).unwrap(),
        json!({"status": "not_found", "project_name": "nobody"})
    );
    assert_eq!(
        e.reinstate_project("nobody", true, true).unwrap(),
        json!({"status": "not_found", "project_name": "nobody"})
    );
}

#[test]
fn deprioritising_a_project_counts_what_changes_and_what_was_already_inactive() {
    let e = gamma();
    let preview = e
        .deprioritise_project("gamma", false, Some("paused"), true)
        .unwrap();
    assert_eq!(
        preview,
        json!({
            "status": "preview",
            "project_name": "gamma",
            "would_deprioritise": {"episodic": 1, "project": 1, "knowledge": 1},
            "total": 3,
            "already_inactive": {"archived": 1},
            "note": "Call again with confirm=True to deprioritise.",
        })
    );
    assert_eq!(
        field(&e, "mem:episodic:01A", "state").as_deref(),
        Some("active")
    );

    let applied = e
        .deprioritise_project("gamma", true, Some("paused"), true)
        .unwrap();
    assert_eq!(
        applied,
        json!({
            "status": "deprioritised",
            "project_name": "gamma",
            "deprioritised": {"episodic": 1, "project": 1, "knowledge": 1},
            "total": 3,
            "already_inactive": {"archived": 1},
        })
    );
    for key in ["mem:episodic:01A", "mem:knowledge:01C", "mem:project:gamma"] {
        assert_eq!(
            field(&e, key, "state").as_deref(),
            Some("deprioritised"),
            "{key}"
        );
        assert_eq!(field(&e, key, "surface_score").as_deref(), Some("0.2"));
        assert_eq!(
            field(&e, key, "deprioritised_reason").as_deref(),
            Some("paused")
        );
    }
    assert_eq!(
        field(&e, "mem:episodic:other", "state").as_deref(),
        Some("active"),
        "another project's memory is untouched"
    );

    // A second call has nothing left to move.
    assert_eq!(
        e.deprioritise_project("gamma", true, None, true).unwrap(),
        json!({
            "status": "nothing_to_change",
            "project_name": "gamma",
            "already_inactive": {"deprioritised": 3, "archived": 1},
        })
    );
}

#[test]
fn reinstating_a_project_previews_then_brings_back_archived_memories_too() {
    let e = gamma();
    assert_eq!(
        e.reinstate_project("gamma", true, false).unwrap(),
        json!({
            "status": "reinstated",
            "project_name": "gamma",
            "reinstated": {"episodic": 1},
            "total": 1,
            "already_active": {"active": 2},
        }),
        "only the archived memory had anywhere to come back from"
    );
    assert_eq!(
        field(&e, "mem:episodic:01B", "archived_reason").as_deref(),
        Some("")
    );
    assert_eq!(
        e.reinstate_project("gamma", true, true).unwrap(),
        json!({
            "status": "nothing_to_change",
            "project_name": "gamma",
            "already_active": {"active": 4},
        })
    );

    e.deprioritise_project("gamma", true, None, false).unwrap();
    assert_eq!(
        field(&e, "mem:episodic:01A", "deprioritised_reason"),
        None,
        "no reason given, none stored"
    );
    let preview = e.reinstate_project("gamma", false, false).unwrap();
    assert_eq!(
        preview,
        json!({
            "status": "preview",
            "project_name": "gamma",
            "would_reinstate": {"episodic": 2, "knowledge": 1},
            "total": 3,
            "note": "Call again with confirm=True to reinstate.",
        })
    );
    assert_eq!(
        field(&e, "mem:episodic:01A", "state").as_deref(),
        Some("deprioritised")
    );
    let back = e.reinstate_project("gamma", true, false).unwrap();
    assert_eq!(back["status"], "reinstated");
    assert_eq!(back["total"], json!(3));
    assert_eq!(
        field(&e, "mem:episodic:01A", "surface_score").as_deref(),
        Some("1.0")
    );
}

#[test]
fn deleting_a_project_previews_and_keeps_the_context_unless_asked() {
    let e = gamma();
    let preview = e.delete_project("gamma", false, false).unwrap();
    assert_eq!(
        preview,
        json!({
            "status": "preview",
            "project_name": "gamma",
            "would_delete": {"episodic": 2, "knowledge": 1},
            "total": 3,
            "note": "Call again with confirm=True to delete.",
        })
    );
    assert!(e.store().get("mem:episodic:01A").unwrap().is_some());

    let deleted = e.delete_project("gamma", true, false).unwrap();
    assert_eq!(
        deleted,
        json!({
            "status": "deleted",
            "project_name": "gamma",
            "deleted": {"episodic": 2, "knowledge": 1},
            "total": 3,
        })
    );
    assert!(e.store().get("mem:episodic:01A").unwrap().is_none());
    assert!(e.store().get("mem:project:gamma").unwrap().is_some());
    assert!(e.store().get("mem:episodic:other").unwrap().is_some());

    let context = e.delete_project("gamma", true, true).unwrap();
    assert_eq!(context["deleted"], json!({"project": 1}));
    assert!(e.store().get("mem:project:gamma").unwrap().is_none());
}

// -- compile_project_context -----------------------------------------------------

#[test]
fn a_compiled_context_gathers_what_the_projects_memories_learnt() {
    let e = engine();
    put(
        &e,
        "mem:episodic:01A",
        "moved the store to sqlite",
        &[
            ("project", "delta"),
            ("updated_at", "2000.0"),
            ("tags", r#"["sqlite", "rust", ""]"#),
            ("effort_score", "4.0"),
            ("outcome", "succeeded"),
            ("breakthrough", "exact search is fast enough"),
            ("gotchas", "WAL needs a checkpoint"),
            (
                "abandoned_approaches",
                r#"[{"name": "Valkey", "type": "service", "reason": "one more thing to run"},
                    {"name": "", "reason": "no name"},
                    {"reason": "no name at all"}]"#,
            ),
        ],
    );
    put(
        &e,
        "mem:episodic:01B",
        "tried valkey again",
        &[
            ("project", "delta"),
            ("updated_at", "3000.0"),
            ("tags", r#"["rust"]"#),
            (
                "abandoned_approaches",
                r#"[{"name": "valkey", "type": "service", "reason": "said twice"},
                    {"name": "FAISS"}]"#,
            ),
        ],
    );
    put(
        &e,
        "mem:episodic:01C",
        "a suggestion nobody has accepted",
        &[
            ("project", "delta"),
            ("trust", "candidate"),
            ("origin", "daydream"),
            ("tags", r#"["hugo"]"#),
        ],
    );
    put(
        &e,
        "mem:episodic:01D",
        "an archived memory",
        &[("project", "delta"), ("state", "archived")],
    );

    let draft = e.compile_project_context("delta", false).unwrap();
    assert_eq!(draft["project_name"], "delta");
    assert_eq!(draft["memory_count"], json!(2));
    assert_eq!(draft["top_tags"], json!(["rust", "sqlite"]));
    assert_eq!(
        keys(&draft["memories"]),
        ["mem:episodic:01B", "mem:episodic:01A"],
        "newest first"
    );
    assert_eq!(draft["memories"][1]["effort_score"], json!(4));
    assert_eq!(draft["memories"][1]["outcome"], "succeeded");
    assert_eq!(draft["memories"][1]["tags"], json!(["sqlite", "rust", ""]));
    assert!(draft["memories"][0].get("effort_score").is_none());
    assert_eq!(
        draft["abandoned_approaches"],
        json!([
            {"name": "Valkey", "type": "service", "reason": "one more thing to run"},
            {"name": "FAISS", "type": "", "reason": ""},
        ]),
        "a dead end is listed once, however it was capitalised"
    );
    assert_eq!(
        draft["breakthroughs"],
        json!(["exact search is fast enough"])
    );
    assert_eq!(draft["gotchas"], json!(["WAL needs a checkpoint"]));
    assert_eq!(
        draft["domain_evidence"],
        json!({"rust": ["tagged on 2 memories"]})
    );
    assert_eq!(
        draft["draft"],
        json!({
            "stack": "rust, sqlite",
            "domains": ["rust"],
            "current_state": "tried valkey again\n---\nmoved the store to sqlite",
            "notes": "Breakthroughs: exact search is fast enough\nGotchas: WAL needs a checkpoint\n\
                      Abandoned approaches: Valkey (one more thing to run); FAISS ()",
        })
    );
    assert!(draft.get("existing_context").is_none());
    assert!(draft.get("auto_saved").is_none());
    assert!(e.store().get("mem:project:delta").unwrap().is_none());

    let saved = e.compile_project_context("delta", true).unwrap();
    assert_eq!(saved["auto_saved"], true);
    let stored = e.store().get("mem:project:delta").unwrap().unwrap();
    assert_eq!(stored["project_name"], "delta");
    assert_eq!(stored["stack"], "rust, sqlite");
    assert_eq!(stored["domains"], "rust");
    assert_eq!(stored["provenance"], "concluded");
    assert_eq!(stored["licence"], "own");
    assert_eq!(stored["state"], "active");
    assert!(stored.contains_key("created_at"));
    assert_eq!(e.store().vector_count(Namespace::Project), 1);
}

#[test]
fn recompiling_keeps_what_a_person_wrote_and_the_provenance_they_gave_it() {
    let e = engine();
    e.set_project_context(
        "delta",
        "the storage rewrite",
        "rust, sqlite",
        "one binary",
        "starting",
        Some("ask Ric"),
        Some(&DomainFilter::One("rust".into())),
    )
    .unwrap();
    let created = field(&e, "mem:project:delta", "created_at");
    put(
        &e,
        "mem:episodic:01A",
        "moved the store to sqlite",
        &[("project", "delta")],
    );

    let saved = e.compile_project_context("delta", true).unwrap();
    assert_eq!(saved["auto_saved"], true);
    assert_eq!(
        saved["existing_context"]["description"],
        "the storage rewrite"
    );
    assert_eq!(saved["existing_context"]["domains"], json!(["rust"]));
    assert_eq!(saved["existing_context"]["notes"], "ask Ric");
    assert_eq!(saved["draft"]["description"], "the storage rewrite");
    assert_eq!(saved["draft"]["stack"], "rust, sqlite");
    assert_eq!(saved["draft"]["goals"], "one binary");
    assert_eq!(saved["draft"]["current_state"], "moved the store to sqlite");
    assert_eq!(saved["draft"]["domains"], json!(["rust", "sqlite"]));

    let stored = e.store().get("mem:project:delta").unwrap().unwrap();
    assert_eq!(stored["description"], "the storage rewrite");
    assert_eq!(stored["goals"], "one binary");
    assert_eq!(stored["current_state"], "moved the store to sqlite");
    assert_eq!(stored["domains"], "rust,sqlite");
    assert_eq!(
        stored["provenance"], "asserted",
        "a person described this project, and that stands"
    );
    assert_eq!(stored.get("created_at").cloned(), created);
}

#[test]
fn a_project_with_nothing_to_compile_is_not_saved() {
    let e = engine();
    let out = e.compile_project_context("empty", true).unwrap();
    assert_eq!(
        out,
        json!({"project_name": "empty", "memory_count": 0, "draft": {}})
    );
    assert!(e.store().get("mem:project:empty").unwrap().is_none());

    // A context alone is enough to save, even with no memories behind it.
    e.set_project_context("solo", "just a description", "go", "", "", None, None)
        .unwrap();
    let out = e.compile_project_context("solo", true).unwrap();
    assert_eq!(out["auto_saved"], true);
    assert_eq!(out["memory_count"], json!(0));
    assert_eq!(out["draft"]["domains"], json!(["go"]));
    assert_eq!(
        field(&e, "mem:project:solo", "domains").as_deref(),
        Some("go")
    );
}

// -- classification ----------------------------------------------------------------

fn error(message: &str) -> Value {
    json!({"error": message})
}

#[test]
fn set_licence_needs_one_target_and_a_licence_it_knows() {
    let e = engine();
    put(&e, "mem:episodic:01A", "source", &[]);
    let key = vec!["mem:episodic:01A".to_owned()];
    const ONE: &str = "Give either keys or feed_name, not both and not neither";
    assert_eq!(e.set_licence("open", None, None, None).unwrap(), error(ONE));
    assert_eq!(
        e.set_licence("open", Some(&key), Some("news"), None)
            .unwrap(),
        error(ONE)
    );
    assert_eq!(
        e.set_licence("open", Some(&[]), Some(""), None).unwrap(),
        error(ONE),
        "an empty list and an empty name are neither"
    );
    let unknown = e
        .set_licence("whatever-i-like", Some(&key), None, None)
        .unwrap();
    assert!(
        unknown["error"]
            .as_str()
            .unwrap()
            .contains("Unrecognised licence 'whatever-i-like'"),
        "{unknown}"
    );
    let long = "n".repeat(201);
    assert_eq!(
        e.set_licence("open", Some(&key), None, Some(&long))
            .unwrap(),
        error("licence note must be 200 characters or fewer")
    );
    assert_eq!(
        e.set_licence("open", None, Some("no such feed"), None)
            .unwrap(),
        error("No knowledge articles found for feed 'no such feed'")
    );
    assert_eq!(field(&e, "mem:episodic:01A", "licence"), None);
}

#[test]
fn classification_refuses_key_lists_it_cannot_act_on() {
    let e = engine();
    let too_many: Vec<String> = (0..201).map(|i| format!("mem:episodic:k{i}")).collect();
    let skills = vec![
        "mem:episodic:01A".to_owned(),
        "mem:skill:gen:python-local".to_owned(),
    ];
    let unusable = vec!["log:recall:1".to_owned(), "not a key".to_owned()];
    for (field_name, licence) in [("licence", true), ("provenance", false)] {
        let call = |keys: &[String]| {
            if licence {
                e.set_licence("open", Some(keys), None, None).unwrap()
            } else {
                e.set_provenance("asserted", keys).unwrap()
            }
        };
        assert_eq!(
            call(&too_many),
            error("Too many keys (201); max 200 per call")
        );
        assert_eq!(
            call(&skills),
            json!({
                "error": format!("Compiled skills carry no {field_name} — classify the source memories in the skill's manifest instead"),
                "skill_keys": ["mem:skill:gen:python-local"],
            })
        );
        assert_eq!(
            call(&unusable),
            error(
                "No valid memory keys given (mem:episodic:, mem:project:, mem:knowledge: or mem:preference:)"
            )
        );
    }
    assert_eq!(
        e.set_provenance("asserted", &[]).unwrap(),
        error("keys is required")
    );
    let unknown = e
        .set_provenance("overheard", &["mem:episodic:01A".to_owned()])
        .unwrap();
    assert!(
        unknown["error"].as_str().unwrap().contains("overheard"),
        "{unknown}"
    );
}

#[test]
fn classifying_one_chunk_classifies_its_document_and_the_facts_drawn_from_it() {
    let e = engine();
    for (key, index) in [("mem:episodic:c0", "0"), ("mem:episodic:c1", "1")] {
        put(
            &e,
            key,
            &format!("chunk {index}"),
            &[
                ("doc_id", "DOC1"),
                ("chunk_index", index),
                ("updated_at", "100.0"),
            ],
        );
    }
    put(
        &e,
        "mem:knowledge:fact",
        "a fact from the document",
        &[("source_doc_id", "DOC1"), ("updated_at", "100.0")],
    );
    put(
        &e,
        "mem:preference:pref",
        "a preference from the second chunk",
        &[
            ("enriched_from", "mem:episodic:c1"),
            ("updated_at", "100.0"),
        ],
    );
    put(&e, "mem:episodic:alone", "another memory", &[]);

    let out = e
        .set_licence(
            "restricted",
            Some(&[
                "mem:episodic:c0".to_owned(),
                "mem:episodic:missing".to_owned(),
                "junk".to_owned(),
            ]),
            None,
            Some("client confidential"),
        )
        .unwrap();
    assert_eq!(
        out,
        json!({
            "licence": "restricted",
            "licence_note": "client confidential",
            "classified": 2,
            "keys": ["mem:episodic:c0", "mem:episodic:c1"],
            "cascaded_facts": ["mem:knowledge:fact", "mem:preference:pref"],
            "not_found": ["mem:episodic:missing"],
            "skipped": ["junk"],
        })
    );
    for key in [
        "mem:episodic:c0",
        "mem:episodic:c1",
        "mem:knowledge:fact",
        "mem:preference:pref",
    ] {
        assert_eq!(
            field(&e, key, "licence").as_deref(),
            Some("restricted"),
            "{key}"
        );
        assert_eq!(
            field(&e, key, "licence_note").as_deref(),
            Some("client confidential")
        );
        assert_eq!(
            field(&e, key, "updated_at").as_deref(),
            Some("100.0"),
            "reclassifying is not an update"
        );
    }
    assert_eq!(field(&e, "mem:episodic:alone", "licence"), None);

    // Provenance follows the same lineage.
    let out = e
        .set_provenance("retrieved", &["mem:episodic:c1".to_owned()])
        .unwrap();
    assert_eq!(out["provenance"], "retrieved");
    assert_eq!(out["classified"], json!(2));
    assert_eq!(
        out["cascaded_facts"],
        json!(["mem:knowledge:fact", "mem:preference:pref"])
    );
    assert_eq!(
        field(&e, "mem:knowledge:fact", "provenance").as_deref(),
        Some("retrieved")
    );

    // Nothing found is nothing classified.
    assert_eq!(
        e.set_provenance("retrieved", &["mem:episodic:missing".to_owned()])
            .unwrap(),
        json!({
            "provenance": "retrieved",
            "classified": 0,
            "not_found": ["mem:episodic:missing"],
        })
    );
}

#[test]
fn a_feeds_articles_are_classified_together_without_cascading() {
    let e = engine();
    for key in ["mem:knowledge:a1", "mem:knowledge:a2"] {
        put(&e, key, "an article", &[("feed_name", "Planet Rust")]);
    }
    put(
        &e,
        "mem:knowledge:other",
        "another feed's article",
        &[("feed_name", "Elsewhere")],
    );
    put(
        &e,
        "mem:knowledge:fact",
        "a fact drawn from an article",
        &[("enriched_from", "mem:knowledge:a1")],
    );
    let out = e
        .set_licence("cc-by-4.0", None, Some("Planet Rust"), None)
        .unwrap();
    assert_eq!(out["feed_name"], "Planet Rust");
    assert_eq!(out["licence"], "open");
    assert_eq!(out["classified"], json!(2));
    assert!(out["licence_note"].as_str().is_some_and(|n| !n.is_empty()));
    assert!(
        out["note"]
            .as_str()
            .unwrap()
            .starts_with("Existing articles only.")
    );
    assert_eq!(
        field(&e, "mem:knowledge:a2", "licence").as_deref(),
        Some("open")
    );
    assert_eq!(field(&e, "mem:knowledge:other", "licence"), None);
    assert_eq!(
        field(&e, "mem:knowledge:fact", "licence"),
        None,
        "knowledge is a leaf: nothing is derived from an article here"
    );
}

// -- audit tools -------------------------------------------------------------------

#[test]
fn the_audit_listing_clamps_its_page_and_counts_states_it_does_not_know() {
    let e = engine();
    put(&e, "mem:episodic:01A", "one", &[("project", "p")]);
    put(&e, "mem:episodic:01B", "two", &[("state", "bogus")]);
    put(
        &e,
        "mem:knowledge:01C",
        "three",
        &[("project_name", "p"), ("state", "archived")],
    );
    put(&e, "mem:preference:01D", "four", &[("trust", "candidate")]);

    assert_eq!(
        invalid(e.memory_audit(None, Some("skill"), false, 10, 0)),
        "Invalid namespace 'skill'. Must be one of: episodic, knowledge, preference, project"
    );

    let all = e.memory_audit(None, None, false, 0, -5).unwrap();
    assert_eq!(all["limit"], json!(1), "at least one a page");
    assert_eq!(all["offset"], json!(0));
    assert_eq!(all["returned"], json!(1));
    assert_eq!(all["has_more"], true);
    assert_eq!(
        all["summary"],
        json!({"active": 2, "deprioritised": 0, "archived": 1, "deleted": 0, "bogus": 1})
    );
    assert_eq!(all["total"], json!(4));
    assert_eq!(all["matching_total"], json!(3));
    assert_eq!(all["trust"], json!({"accepted": 3, "candidate": 1}));
    assert_eq!(
        e.memory_audit(None, None, false, 99_999, 0).unwrap()["limit"],
        json!(500)
    );

    let project = e.memory_audit(Some("p"), None, true, 10, 0).unwrap();
    assert_eq!(
        keys(&project["entries"]),
        ["mem:episodic:01A", "mem:knowledge:01C"]
    );
    assert_eq!(project["entries"][1]["state"], "archived");
    assert_eq!(project["entries"][1]["project"], "p");
    assert_eq!(project["has_more"], false);

    let one = e
        .memory_audit(Some(""), Some("preference"), false, 10, 0)
        .unwrap();
    assert_eq!(keys(&one["entries"]), ["mem:preference:01D"]);
    assert_eq!(one["entries"][0]["trust"], "candidate");
    let past = e
        .memory_audit(None, Some("episodic"), false, 10, 7)
        .unwrap();
    assert_eq!(past["entries"], json!([]));
    assert_eq!(past["matching_total"], json!(2));
}

#[test]
fn why_did_you_mention_falls_back_to_the_closest_logged_query() {
    let e = engine();
    assert_eq!(
        e.why_did_you_mention("anything").unwrap(),
        json!({"status": "not_found"}),
        "nothing has been recalled yet"
    );

    put(&e, "mem:episodic:01A", "docker arm64 build failure", &[]);
    e.recall("docker arm64 build failure", &RecallOptions::default())
        .unwrap();
    let why = e.why_did_you_mention("arm64 docker build trouble").unwrap();
    assert_eq!(why["status"], "found");
    assert_eq!(why["match_type"], "semantic");
    assert_eq!(why["similarity"], json!(0.75));
    assert_eq!(why["log_query"], "docker arm64 build failure");
    assert_eq!(why["result_keys"], json!(["mem:episodic:01A"]));
    assert!(why["timestamp"].as_str().is_some());

    assert_eq!(
        e.why_did_you_mention("gardening in february").unwrap(),
        json!({"status": "not_found"})
    );
}

#[test]
fn explain_memory_shows_what_a_person_decided_about_it() {
    let e = engine();
    assert_eq!(
        invalid(e.explain_memory("meta:admin:session:1")),
        "Key must start with 'mem:' or 'log:recall:' prefix"
    );
    assert_eq!(
        e.explain_memory("mem:episodic:missing").unwrap(),
        json!({"status": "not_found"})
    );

    put(
        &e,
        "mem:knowledge:old",
        "the server is at 10.0.0.4",
        &[
            ("trust", "rejected"),
            ("trust_prior", "accepted"),
            ("superseded_by", "mem:knowledge:new"),
            ("supersedes", r#"["mem:knowledge:older"]"#),
            ("source_url", "https://wiki.example/servers"),
            ("feed_name", "Wiki"),
            ("recall_count", " 7 "),
            ("tags", "not json"),
            ("project_name", "infra"),
        ],
    );
    let out = e.explain_memory("mem:knowledge:old").unwrap();
    assert_eq!(out["status"], "found");
    assert_eq!(out["trust"], "rejected");
    assert_eq!(out["trust_prior"], "accepted");
    assert_eq!(out["superseded_by"], "mem:knowledge:new");
    assert_eq!(out["supersedes"], json!(["mem:knowledge:older"]));
    assert_eq!(out["source_url"], "https://wiki.example/servers");
    assert_eq!(out["feed_name"], "Wiki");
    assert_eq!(out["recall_count"], json!(7));
    assert_eq!(out["project"], "infra");
    assert!(out.get("tags").is_none(), "unreadable tags read as none");
    assert_eq!(out["licence"], "unknown");

    // A recall log is explained as far as it goes: it has no classification.
    e.recall("server address", &RecallOptions::default())
        .unwrap();
    let log = e.store().scan_prefix("log:recall:").unwrap().remove(0);
    let out = e.explain_memory(&log).unwrap();
    assert_eq!(out["status"], "found");
    assert_eq!(out["key"], log.as_str());
    assert!(out.get("licence").is_none());
    assert_eq!(out["recall_count"], json!(0));
}

#[test]
fn reindex_embeds_what_has_no_vector_in_the_namespaces_asked_for() {
    let e = engine();
    assert_eq!(
        invalid(e.reindex(Some("bogus"))),
        "Invalid namespace 'bogus'. Must be one of: episodic, knowledge, preference, project, skill"
    );
    put(&e, "mem:episodic:has", "already searchable", &[]);
    let vectorless = |key: &str, content: &str| {
        let fields = Fields::from([
            ("content".to_owned(), content.to_owned()),
            ("state".to_owned(), "active".to_owned()),
        ]);
        e.store().upsert(key, &fields, None).unwrap();
    };
    vectorless("mem:episodic:bare", "restored without a vector");
    vectorless("mem:knowledge:bare", "an article without a vector");

    let one = e.reindex(Some("knowledge")).unwrap();
    assert_eq!(one["status"], "ok");
    assert_eq!(one["embedded"], json!(1));
    assert_eq!(
        one["reindexed"],
        json!([{
            "namespace": "knowledge",
            "before_num_docs": 0,
            "after_num_docs": 1,
            "actual_records": 1,
            "removed_phantoms": 0,
        }])
    );
    assert_eq!(e.store().vector_count(Namespace::Episodic), 1);

    let all = e.reindex(Some("")).unwrap();
    assert_eq!(all["embedded"], json!(1));
    assert_eq!(all["total_phantoms_removed"], json!(0));
    let namespaces: Vec<&str> = all["reindexed"]
        .as_array()
        .unwrap()
        .iter()
        .map(|r| r["namespace"].as_str().unwrap())
        .collect();
    assert_eq!(
        namespaces,
        ["episodic", "project", "knowledge", "preference", "skill"]
    );
    assert_eq!(all["reindexed"][0]["after_num_docs"], json!(2));
    assert_eq!(e.reindex(None).unwrap()["embedded"], json!(0));
}

// -- briefing ----------------------------------------------------------------------

#[test]
fn a_briefing_for_an_unknown_project_says_so_and_still_reports() {
    let e = engine();
    put(
        &e,
        "mem:episodic:01A",
        "an old note about kubernetes",
        &[("project", "p"), ("updated_at", "1000.0")],
    );
    put(
        &e,
        "mem:episodic:01B",
        "an old note about queues",
        &[("project", "p"), ("updated_at", "2000.0")],
    );
    put(
        &e,
        "mem:episodic:01C",
        "an old note nobody believes",
        &[
            ("project", "p"),
            ("updated_at", "1000.0"),
            ("trust", "rejected"),
        ],
    );
    e.suppress_topic("Kubernetes", Some("not my cluster"))
        .unwrap();

    let out = e.session_briefing(Some("p"), false).unwrap();
    assert_eq!(
        out["project_context"],
        json!({"name": "p", "note": "not_found"})
    );
    assert_eq!(
        keys(&out["stale_memories"]),
        ["mem:episodic:01B"],
        "a suppressed topic and a rejected memory stay out of the list"
    );
    assert_eq!(
        out["stale_memories"][0]["content"],
        "an old note about queues"
    );
    assert!(out["stale_memories"][0]["days_stale"].as_i64().unwrap() > 365);
    assert_eq!(out["suppressed_topics"], json!(["kubernetes"]));
    assert!(out.get("new_knowledge").is_none());
    assert!(out.get("experience_summary").is_none());
}

#[test]
fn a_briefing_lists_open_contradictions_and_memories_that_could_come_back() {
    let e = engine();
    put(
        &e,
        "mem:project:p",
        "the project as it stands",
        &[("project_name", "p")],
    );
    put(
        &e,
        "mem:episodic:01A",
        "deploys always go through staging",
        &[
            ("project", "p"),
            (
                "contradictions",
                r#"[{"key": "mem:episodic:01B", "explanation": "x"}, "not a link",
                    {"key": "mem:episodic:01Z", "resolution": {"outcome": "both_valid"}}]"#,
            ),
        ],
    );
    put(
        &e,
        "mem:episodic:01B",
        "deploys never go through staging",
        &[
            ("project", "p"),
            (
                "contradictions",
                r#"[{"key": "mem:episodic:01A", "resolution": {"outcome": "supersedes"}}]"#,
            ),
        ],
    );
    put(
        &e,
        "mem:episodic:01C",
        "the old ci runner",
        &[
            ("project", "p"),
            ("state", "deprioritised"),
            ("deprioritised_reason", "moved to forgejo"),
            ("reinstate_hints", r#"["jenkins"]"#),
        ],
    );
    put(
        &e,
        "mem:episodic:01D",
        "deprioritised with no way back",
        &[("project", "p"), ("state", "deprioritised")],
    );
    put(
        &e,
        "mem:episodic:01E",
        "another project's warning",
        &[
            ("project", "q"),
            ("contradictions", r#"[{"key": "mem:episodic:01F"}]"#),
        ],
    );

    let out = e.session_briefing(Some("p"), false).unwrap();
    assert_eq!(
        out["project_context"]["current_state"],
        "the project as it stands"
    );
    assert_eq!(
        out["contradiction_warnings"],
        json!([{
            "key": "mem:episodic:01A",
            "content": "deploys always go through staging",
            "contradicts": ["mem:episodic:01B"],
        }]),
        "a settled link no longer warns, and only links are listed"
    );
    assert_eq!(
        out["reinstate_candidates"],
        json!([{
            "key": "mem:episodic:01C",
            "content": "the old ci runner",
            "reason": "moved to forgejo",
            "reinstate_hints": ["jenkins"],
        }])
    );
    assert!(out.get("stale_memories").is_none());

    // With no project, every project's warnings are read.
    let everything = e.session_briefing(None, false).unwrap();
    assert_eq!(
        keys(&everything["contradiction_warnings"]),
        ["mem:episodic:01A", "mem:episodic:01E"]
    );
    assert!(everything.get("project_context").is_none());
}

#[test]
fn new_knowledge_is_the_weeks_believed_articles_and_no_more_than_ten() {
    let e = engine();
    for i in 0..12 {
        put(
            &e,
            &format!("mem:knowledge:n{i:02}"),
            &format!("article number {i}"),
            &[
                ("feed_name", "Planet Rust"),
                ("source_url", "https://planet.example/a"),
                ("licence", "open"),
            ],
        );
    }
    put(
        &e,
        "mem:knowledge:old",
        "last month's article",
        &[("created_at", "1000.0")],
    );
    put(
        &e,
        "mem:knowledge:undated",
        "an article with no readable date",
        &[("created_at", "yesterday")],
    );
    put(
        &e,
        "mem:knowledge:doubted",
        "an extracted fact nobody confirmed",
        &[("trust", "candidate")],
    );

    assert!(
        e.briefing(None, false)
            .unwrap()
            .get("new_knowledge")
            .is_none()
    );
    let out = e.briefing(None, true).unwrap();
    let articles = out["new_knowledge"].as_array().unwrap();
    assert_eq!(articles.len(), 10);
    assert_eq!(
        articles[0],
        json!({
            "key": "mem:knowledge:n00",
            "content": "article number 0",
            "source_url": "https://planet.example/a",
            "feed_name": "Planet Rust",
            "licence": "open",
            "provenance": "retrieved",
        })
    );
    for article in articles {
        assert!(
            article["key"]
                .as_str()
                .unwrap()
                .starts_with("mem:knowledge:n"),
            "{article}"
        );
    }
}

#[test]
fn only_a_real_briefing_runs_maintenance_and_expires_what_is_due() {
    let e = engine_with(EngineConfig {
        auto_maintenance_interval: 1,
        ..EngineConfig::default()
    });
    put(&e, "mem:project:p", "the project", &[("project_name", "p")]);
    put(
        &e,
        "mem:knowledge:due",
        "an article past its date",
        &[("feed_name", "News"), ("expires_at", "1000.0")],
    );
    put(
        &e,
        "mem:knowledge:later",
        "an article with time left",
        &[("feed_name", "News"), ("expires_at", "99999999999.0")],
    );
    put(
        &e,
        "mem:knowledge:kept",
        "a promoted article never expires",
        &[("feed_name", "News"), ("expires_at", "")],
    );
    put(
        &e,
        "mem:knowledge:odd",
        "an article with an unreadable date",
        &[("feed_name", "News"), ("expires_at", "soon")],
    );
    put(
        &e,
        "mem:knowledge:note",
        "a note that came from no feed",
        &[("expires_at", "1000.0")],
    );
    put(
        &e,
        "mem:knowledge:gone",
        "an article already archived",
        &[
            ("feed_name", "News"),
            ("expires_at", "1000.0"),
            ("state", "archived"),
        ],
    );

    // A hook's briefing never advances the schedule.
    for _ in 0..3 {
        let out = e.session_briefing(Some("p"), false).unwrap();
        assert!(out.get("auto_maintenance").is_none());
    }
    assert_eq!(
        field(&e, "mem:knowledge:due", "state").as_deref(),
        Some("active")
    );

    let out = e.briefing(Some("p"), false).unwrap();
    let report = &out["auto_maintenance"];
    assert_eq!(report["project"], "p");
    assert_eq!(report["duplicates_archived"], json!([]));
    assert_eq!(report["contradictions_found"], json!([]));
    assert_eq!(report["knowledge_expired"], json!(["mem:knowledge:due"]));
    assert!(report["ran_at"].as_str().is_some());
    assert_eq!(
        field(&e, "mem:knowledge:due", "state").as_deref(),
        Some("archived")
    );
    assert_eq!(
        field(&e, "mem:knowledge:due", "archived_reason").as_deref(),
        Some("auto-maintenance: knowledge item expired")
    );
    for key in [
        "mem:knowledge:later",
        "mem:knowledge:kept",
        "mem:knowledge:odd",
        "mem:knowledge:note",
    ] {
        assert_eq!(field(&e, key, "state").as_deref(), Some("active"), "{key}");
    }

    // Switched off, a briefing never runs it.
    let off = engine_with(EngineConfig {
        auto_maintenance_interval: 0,
        ..EngineConfig::default()
    });
    put(
        &off,
        "mem:project:p",
        "the project",
        &[("project_name", "p")],
    );
    for _ in 0..3 {
        assert!(
            off.briefing(Some("p"), false)
                .unwrap()
                .get("auto_maintenance")
                .is_none()
        );
    }
}

// -- contradiction scan ------------------------------------------------------------

#[test]
fn the_contradiction_scan_validates_its_namespace_and_reads_only_what_is_in_scope() {
    let e = engine();
    assert_eq!(
        invalid(e.check_contradictions(None, "skill", None, false)),
        "Invalid namespace 'skill'. Must be one of: episodic, knowledge, preference, project"
    );
    assert_eq!(
        e.check_contradictions(None, "preference", None, false)
            .unwrap(),
        json!({"contradictions": []})
    );

    put(
        &e,
        "mem:preference:01A",
        "always use tabs for indentation in go",
        &[("project_name", "style")],
    );
    put(
        &e,
        "mem:preference:01B",
        "never use tabs for indentation in go",
        &[("project_name", "style"), ("state", "archived")],
    );
    put(
        &e,
        "mem:preference:01C",
        "never use tabs for indentation in go code",
        &[("project", "elsewhere")],
    );
    put(&e, "mem:preference:01D", "", &[("project_name", "style")]);

    // The archived side is out of scope, and so is another project's.
    assert_eq!(
        e.check_contradictions(None, "preference", Some("style"), false)
            .unwrap(),
        json!({"contradictions": []})
    );
    assert_eq!(field(&e, "mem:preference:01A", "contradictions"), None);

    let found = e
        .check_contradictions(None, "preference", Some(""), false)
        .unwrap();
    assert_eq!(
        found["contradictions"],
        json!([{
            "key_a": "mem:preference:01C",
            "key_b": "mem:preference:01A",
            "content_a": "never use tabs for indentation in go code",
            "content_b": "always use tabs for indentation in go",
            "method": "heuristic",
        }]),
        "newest first"
    );
}

#[test]
fn a_scan_embeds_a_memory_that_has_no_vector_of_its_own() {
    let e = engine();
    put(
        &e,
        "mem:episodic:01A",
        "always use sqlite for local storage",
        &[],
    );
    let fields = Fields::from([
        (
            "content".to_owned(),
            "never use sqlite for local storage".to_owned(),
        ),
        ("state".to_owned(), "active".to_owned()),
    ]);
    e.store().upsert("mem:episodic:01B", &fields, None).unwrap();

    let found = e
        .check_contradictions(None, "episodic", None, false)
        .unwrap();
    assert_eq!(found["contradictions"].as_array().unwrap().len(), 1);
    assert_eq!(found["contradictions"][0]["key_a"], "mem:episodic:01B");
    let links: Value =
        serde_json::from_str(&field(&e, "mem:episodic:01B", "contradictions").unwrap()).unwrap();
    assert_eq!(links[0]["key"], "mem:episodic:01A");
    assert_eq!(
        links[0]["explanation"],
        omnimem_store::HEURISTIC_LINK_EXPLANATION
    );
    assert!(links[0].get("verified").is_none());
}

#[test]
fn asking_the_model_with_no_model_confirms_nothing() {
    let e = engine();
    put(
        &e,
        "mem:episodic:01A",
        "always use sqlite for local storage",
        &[],
    );
    put(
        &e,
        "mem:episodic:01B",
        "never use sqlite for local storage",
        &[],
    );
    assert_eq!(
        e.check_contradictions(Some("sqlite local storage"), "episodic", None, true)
            .unwrap(),
        json!({"contradictions": []})
    );
    for key in ["mem:episodic:01A", "mem:episodic:01B"] {
        assert_eq!(field(&e, key, "contradictions"), None, "{key}");
        assert_eq!(field(&e, key, "trust"), None, "{key}");
    }
}

#[test]
fn a_scan_reports_no_more_than_ten_pairs_at_a_time() {
    let e = engine();
    put(
        &e,
        "mem:episodic:00",
        "always use the docker image for api deploys",
        &[],
    );
    for i in 1..=12 {
        put(
            &e,
            &format!("mem:episodic:{i:02}"),
            &format!("never use the docker image for api deploys take{i}"),
            &[],
        );
    }
    let found = e
        .check_contradictions(None, "episodic", None, false)
        .unwrap();
    assert_eq!(found["contradictions"].as_array().unwrap().len(), 10);
    let links = |key: &str| -> Vec<Value> {
        serde_json::from_str(&field(&e, key, "contradictions").unwrap_or_else(|| "[]".into()))
            .unwrap()
    };
    assert_eq!(links("mem:episodic:00").len(), 10);

    // A linked pair is still open, so the next scan lists it again and
    // links nothing twice.
    let again = e
        .check_contradictions(None, "episodic", None, false)
        .unwrap();
    assert_eq!(again, found);
    assert_eq!(links("mem:episodic:00").len(), 10);
}

#[test]
fn only_the_full_audit_level_keeps_why_two_memories_were_linked() {
    let scan = |level: omnimem_engine::AuditLevel| {
        let e = engine_with(EngineConfig {
            audit_log: level,
            ..EngineConfig::default()
        });
        put(
            &e,
            "mem:episodic:01A",
            "always use sqlite for local storage",
            &[],
        );
        put(
            &e,
            "mem:episodic:01B",
            "never use sqlite for local storage",
            &[],
        );
        let found = e
            .check_contradictions(None, "episodic", None, false)
            .unwrap();
        assert_eq!(found["contradictions"].as_array().unwrap().len(), 1);
        e.store()
            .export_audit()
            .unwrap()
            .into_iter()
            .filter(|row| row["action"] == "contradiction_link")
            .collect::<Vec<Value>>()
    };
    let full = scan(omnimem_engine::AuditLevel::Full);
    assert_eq!(full.len(), 2, "one row a side: {full:?}");
    for row in &full {
        assert!(
            row.to_string()
                .contains(omnimem_store::HEURISTIC_LINK_EXPLANATION),
            "{row}"
        );
    }
    let writes = scan(omnimem_engine::AuditLevel::Writes);
    assert_eq!(writes.len(), 2);
    for row in &writes {
        assert!(!row.to_string().contains("explanation"), "{row}");
        assert!(row.to_string().contains("linked_to"), "{row}");
    }
}

#[test]
fn a_maintenance_pass_links_no_more_than_ten_new_pairs() {
    let e = engine_with(EngineConfig {
        auto_maintenance_interval: 1,
        ..EngineConfig::default()
    });
    put(&e, "mem:project:p", "the project", &[("project_name", "p")]);
    put(
        &e,
        "mem:episodic:00",
        "always use the docker image for api deploys",
        &[("project", "p")],
    );
    for i in 1..=12 {
        put(
            &e,
            &format!("mem:episodic:{i:02}"),
            &format!("never use the docker image for api deploys take{i}"),
            &[("project", "p")],
        );
    }
    let count = |out: &Value| {
        out["auto_maintenance"]["contradictions_found"]
            .as_array()
            .unwrap()
            .len()
    };
    let first = e.briefing(Some("p"), false).unwrap();
    assert_eq!(count(&first), 10);
    // The next pass counts only what is new to it: the two it had not reached.
    let second = e.briefing(Some("p"), false).unwrap();
    assert_eq!(count(&second), 2);
    assert_eq!(count(&e.briefing(Some("p"), false).unwrap()), 0);
    assert_eq!(e.open_contradictions().unwrap().len(), 12);
}
