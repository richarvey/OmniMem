//! Finding, loading and feeding skills, and the briefing's skill sections,
//! over skills written straight into the store so each test decides what a
//! skill was compiled from and when. A real store (SQLite in memory) and a
//! bag-of-words embedder: a skill is found by the words of its `content`.

use std::sync::Arc;

use omnimem_core::{EmbeddingError, TextEmbedder, VECTOR_DIM};
use omnimem_engine::skills::INVALID_DOMAIN;
use omnimem_engine::{Engine, EngineConfig, EngineError};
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

/// No auto scan, so a briefing proposes nothing of its own.
fn config() -> EngineConfig {
    EngineConfig {
        skill_scan_interval_hours: 0.0,
        ..EngineConfig::default()
    }
}

fn engine() -> Engine {
    engine_with(config())
}

fn engine_with(config: EngineConfig) -> Engine {
    Engine::new(
        Arc::new(Store::open_in_memory().unwrap()),
        Arc::new(Words),
        config,
    )
}

fn put(e: &Engine, key: &str, content: &str, extra: &[(&str, &str)]) {
    let now = omnimem_engine::pyfmt::now_str();
    let mut f: Fields = [
        ("content", content),
        ("state", "active"),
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

/// A compiled skill for `domain`, found by the words of `words`.
fn generated(e: &Engine, key: &str, domain: &str, words: &str, extra: &[(&str, &str)]) {
    let mut fields = vec![
        ("name", key.rsplit(':').next().unwrap()),
        ("domain", domain),
        ("generated", "true"),
        ("body", "# a compiled skill\n"),
    ];
    fields.extend_from_slice(extra);
    put(e, key, words, &fields);
}

/// A skill a person wrote: no `generated` flag.
fn authored(e: &Engine, key: &str, domain: &str, words: &str) {
    put(
        e,
        key,
        words,
        &[
            ("name", key.rsplit(':').next().unwrap()),
            ("domain", domain),
            ("body", "# written by hand\n"),
        ],
    );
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

fn ids(skills: &Value) -> Vec<&str> {
    skills
        .as_array()
        .unwrap()
        .iter()
        .map(|s| s["skill_id"].as_str().unwrap())
        .collect()
}

fn close(value: &Value, expected: f64) -> bool {
    (value.as_f64().unwrap() - expected).abs() < 0.001
}

// -- find_skills ---------------------------------------------------------------

/// A hand-written and a compiled python skill, one archived, and three
/// skills for other work that share the word "docker".
fn catalogue() -> Engine {
    let e = engine();
    generated(&e, "mem:skill:gen:python-local", "python", "python", &[]);
    authored(
        &e,
        "mem:skill:python-notes",
        "python",
        "python packaging notes",
    );
    generated(
        &e,
        "mem:skill:gen:python-old",
        "python",
        "python",
        &[("state", "archived")],
    );
    generated(
        &e,
        "mem:skill:gen:deploys-local",
        "deploys",
        "docker deploys staging rollout",
        &[("description", "How releases go out")],
    );
    generated(
        &e,
        "mem:skill:gen:writing-local",
        "writing",
        "blog writing tone docker",
        &[],
    );
    authored(
        &e,
        "mem:skill:zz-compose",
        "compose",
        "docker compose healthcheck volumes",
    );
    e
}

#[test]
fn an_exact_domain_leads_with_the_authored_skill_first() {
    let e = catalogue();
    let found = e.find_skills("Python").unwrap();
    assert_eq!(
        found,
        json!({"skills": [
            {
                "skill_id": "mem:skill:python-notes",
                "name": "python-notes",
                "domain": "python",
                "generated": false,
                "score": 1.0,
                "match": "domain",
                "confidence": "high",
            },
            {
                "skill_id": "mem:skill:gen:python-local",
                "name": "python-local",
                "domain": "python",
                "generated": true,
                "score": 1.0,
                "match": "domain",
                "confidence": "high",
            },
        ]}),
        "the archived skill is never offered, and unrelated ones fall below the floor"
    );
    // An alias finds the same skills.
    assert_eq!(
        ids(&e.find_skills("py").unwrap()["skills"]),
        ["mem:skill:python-notes", "mem:skill:gen:python-local"]
    );
}

#[test]
fn semantic_matches_rank_by_similarity_then_authored_then_key() {
    let e = catalogue();
    let found = e.find_skills("docker deploys staging").unwrap();
    let skills = found["skills"].as_array().unwrap();
    assert_eq!(
        ids(&found["skills"]),
        [
            "mem:skill:gen:deploys-local",
            "mem:skill:zz-compose",
            "mem:skill:gen:writing-local",
        ],
        "the two that share one word tie, and the authored one goes first"
    );
    assert_eq!(skills[0]["match"], "semantic");
    assert_eq!(skills[0]["confidence"], "high");
    assert_eq!(skills[0]["description"], "How releases go out");
    assert!(close(&skills[0]["score"], 0.866), "{found}");
    for weak in &skills[1..] {
        assert_eq!(weak["confidence"], "low");
        assert!(close(&weak["score"], 0.2887), "{found}");
    }
    assert!(found.get("note").is_none(), "one good match is enough");

    // Three skills equally close: the authored one, then by key.
    let tied = e.find_skills("docker").unwrap();
    assert_eq!(
        ids(&tied["skills"]),
        [
            "mem:skill:zz-compose",
            "mem:skill:gen:deploys-local",
            "mem:skill:gen:writing-local",
        ]
    );
    for skill in tied["skills"].as_array().unwrap() {
        assert!(close(&skill["score"], 0.5), "{skill}");
        assert_eq!(skill["confidence"], "high");
    }
}

#[test]
fn a_field_of_weak_matches_is_flagged_and_an_empty_one_explained() {
    let e = catalogue();
    let weak = e.find_skills("tone of voice for the blog").unwrap();
    assert_eq!(ids(&weak["skills"]), ["mem:skill:gen:writing-local"]);
    assert_eq!(weak["skills"][0]["confidence"], "low");
    assert_eq!(
        weak["note"],
        "Best match is a weak one — read the description before loading it, and treat 'no \
         relevant skill' as a valid answer."
    );

    let nothing = e.find_skills("gardening in february").unwrap();
    assert_eq!(nothing["skills"], json!([]));
    assert_eq!(
        nothing["note"],
        "No skill cleared the relevance floor (0.25); 5 scored below it. Nothing stored covers \
         this work — compile_skill(domain=...) creates a skill for it."
    );

    // With the floor off, anything that came back from the search is listed.
    let floorless = engine_with(EngineConfig {
        skill_min_score: 0.0,
        ..config()
    });
    generated(
        &floorless,
        "mem:skill:gen:python-local",
        "python",
        "python",
        &[],
    );
    let any = floorless.find_skills("gardening in february").unwrap();
    assert_eq!(ids(&any["skills"]), ["mem:skill:gen:python-local"]);
    assert_eq!(any["skills"][0]["confidence"], "low");

    // Only an archived skill: nothing matched, and nothing fell short either.
    let archived = engine();
    generated(
        &archived,
        "mem:skill:gen:python-local",
        "python",
        "python",
        &[("state", "archived")],
    );
    assert_eq!(
        archived.find_skills("python").unwrap(),
        json!({
            "skills": [],
            "note": "No skill matched. Known skills exist for other domains — call find_skills \
                     with a broader query or compile_skill to create one.",
        })
    );
}

#[test]
fn no_more_than_ten_skills_are_offered() {
    let e = engine();
    for i in 0..12 {
        generated(
            &e,
            &format!("mem:skill:gen:go-u{i:02}"),
            "golang",
            "golang",
            &[],
        );
    }
    let found = e.find_skills("golang").unwrap();
    let listed = ids(&found["skills"]);
    assert_eq!(listed.len(), 10);
    assert_eq!(listed[0], "mem:skill:gen:go-u00");
    assert_eq!(listed[9], "mem:skill:gen:go-u09");
}

// -- get_skill -----------------------------------------------------------------

#[test]
fn a_skill_loads_by_key_short_name_or_alias_and_counts_the_load() {
    let e = engine();
    assert_eq!(invalid(e.get_skill("   ")), "skill_id cannot be empty");

    generated(
        &e,
        "mem:skill:gen:python-local",
        "python",
        "python",
        &[
            ("description", "Lessons from python work"),
            ("contract_version", "1"),
            ("compiled_at", "5000.0"),
            ("source_manifest", r#"["mem:episodic:01A"]"#),
        ],
    );
    let loaded = e.get_skill("  mem:skill:gen:python-local ").unwrap();
    assert_eq!(
        loaded,
        json!({
            "status": "found",
            "skill_id": "mem:skill:gen:python-local",
            "name": "python-local",
            "description": "Lessons from python work",
            "domain": "python",
            "generated": true,
            "contract_version": "1",
            "compiled_at": "5000.0",
            "state": "active",
            "source_manifest": ["mem:episodic:01A"],
            "body": "# a compiled skill\n",
        })
    );
    // By alias: the generated key for the canonical domain and this user.
    assert_eq!(
        e.get_skill("PY").unwrap()["skill_id"],
        "mem:skill:gen:python-local"
    );
    assert_eq!(
        field(&e, "mem:skill:gen:python-local", "recall_count").as_deref(),
        Some("2")
    );

    // A hand-written skill of the same short name is found first.
    put(
        &e,
        "mem:skill:python",
        "python by hand",
        &[
            ("name", "python"),
            ("domain", "python"),
            ("body", "# mine\n"),
            ("source_manifest", "not json"),
        ],
    );
    assert_eq!(
        e.get_skill("python").unwrap(),
        json!({
            "status": "found",
            "skill_id": "mem:skill:python",
            "name": "python",
            "domain": "python",
            "generated": false,
            "state": "active",
            "body": "# mine\n",
        }),
        "what it has no value for is left out"
    );
}

#[test]
fn a_skill_with_no_body_is_not_one_to_load() {
    let e = engine();
    put(
        &e,
        "mem:skill:gen:empty-local",
        "empty",
        &[("name", "empty-local"), ("domain", "empty"), ("body", "")],
    );
    for i in 0..11 {
        generated(
            &e,
            &format!("mem:skill:gen:go-u{i:02}"),
            "golang",
            "golang",
            &[],
        );
    }
    let missing = e.get_skill("mem:skill:gen:empty-local").unwrap();
    assert_eq!(missing["status"], "not_found");
    assert_eq!(missing["tried"], json!(["mem:skill:gen:empty-local"]));
    let available = missing["available"].as_array().unwrap();
    assert_eq!(available.len(), 10, "a sample, not the whole catalogue");
    assert_eq!(
        available[0],
        json!({"skill_id": "mem:skill:gen:empty-local", "name": "empty-local", "domain": "empty"})
    );
    assert_eq!(
        field(&e, "mem:skill:gen:empty-local", "recall_count"),
        None,
        "a failed load is not counted"
    );

    let unknown = e.get_skill("Technical Blogging").unwrap();
    assert_eq!(
        unknown["tried"],
        json!([
            "mem:skill:technical-blogging",
            "mem:skill:gen:technical-blogging",
            "mem:skill:gen:technical-blogging-local",
        ])
    );
}

// -- bless ---------------------------------------------------------------------

#[test]
fn blessing_marks_an_episodic_memory_once_and_names_its_domains() {
    let e = engine();
    assert_eq!(
        invalid(e.bless("mem:knowledge:01K")),
        "bless() takes an episodic memory key (mem:episodic:...) — skills compile from the \
         episodic experience pool."
    );
    assert_eq!(
        e.bless("mem:episodic:missing").unwrap(),
        json!({"status": "not_found", "key": "mem:episodic:missing"})
    );

    put(
        &e,
        "mem:episodic:01A",
        "queues beat threads here",
        &[("tags", r#"["Python", "", 7, null, false, "Docker"]"#)],
    );
    let blessed = e.bless("mem:episodic:01A").unwrap();
    assert_eq!(
        blessed,
        json!({
            "status": "blessed",
            "key": "mem:episodic:01A",
            "domains": ["python", "7", "docker"],
            "note": "Its lessons now clear the reinforcement gate on the next compile_skill() \
                     for its tagged domains. Compiling still requires the propose-and-accept flow.",
        })
    );
    assert_eq!(
        field(&e, "mem:episodic:01A", "blessed").as_deref(),
        Some("1")
    );
    let at = field(&e, "mem:episodic:01A", "blessed_at");
    assert!(at.is_some());

    let again = e.bless("mem:episodic:01A").unwrap();
    assert_eq!(again["status"], "already_blessed");
    assert_eq!(again["domains"], json!(["python", "7", "docker"]));
    assert_eq!(field(&e, "mem:episodic:01A", "blessed_at"), at);

    // A memory with no tags is blessed for no domain in particular.
    put(&e, "mem:episodic:01B", "untagged", &[("tags", "not json")]);
    let untagged = e.bless("mem:episodic:01B").unwrap();
    assert_eq!(untagged["status"], "blessed");
    assert!(untagged.get("domains").is_none());
}

// -- promote_knowledge ---------------------------------------------------------

#[test]
fn promotion_refuses_what_is_missing_archived_or_not_a_domain() {
    let e = engine();
    let error = |out: Value| out["error"].as_str().unwrap().to_owned();
    assert_eq!(
        error(
            e.promote_knowledge("mem:knowledge:missing", Some("python"), false, None)
                .unwrap()
        ),
        "Key not found: mem:knowledge:missing"
    );
    put(
        &e,
        "mem:knowledge:old",
        "an archived article",
        &[("state", "archived")],
    );
    assert_eq!(
        error(
            e.promote_knowledge("mem:knowledge:old", None, false, None)
                .unwrap()
        ),
        "Cannot promote archived item: mem:knowledge:old"
    );
    put(
        &e,
        "mem:knowledge:01A",
        "Pin every dependency",
        &[("expires_at", "99"), ("updated_at", "100.0")],
    );
    for domain in ["Not Valid!", ""] {
        assert_eq!(
            error(
                e.promote_knowledge("mem:knowledge:01A", Some(domain), false, None)
                    .unwrap()
            ),
            INVALID_DOMAIN,
            "{domain:?}"
        );
    }
    assert_eq!(
        field(&e, "mem:knowledge:01A", "expires_at").as_deref(),
        Some("99"),
        "a refused promotion changes nothing"
    );
}

#[test]
fn an_article_is_promoted_to_each_domain_once_and_its_rules_can_be_replaced() {
    let e = engine();
    put(
        &e,
        "mem:knowledge:01A",
        "Pin every dependency",
        &[("expires_at", "99"), ("updated_at", "100.0")],
    );
    let promote = |domain: &str, rules: Option<Value>| {
        e.promote_knowledge("mem:knowledge:01A", Some(domain), false, rules.as_ref())
            .unwrap()
    };

    let first = promote("python", None);
    assert_eq!(
        first,
        json!({
            "key": "mem:knowledge:01A",
            "promoted": true,
            "skill_domains": ["python"],
            "note": "Compiles into the 'python' skill's Reference section at the next \
                     compile_skill(domain='python') — the propose-and-accept gate still applies.",
        })
    );
    assert_eq!(
        field(&e, "mem:knowledge:01A", "skill_domains").as_deref(),
        Some(r#"["python"]"#)
    );
    assert_eq!(
        field(&e, "mem:knowledge:01A", "expires_at").as_deref(),
        Some("")
    );
    let promoted_at = field(&e, "mem:knowledge:01A", "promoted_at");
    assert!(promoted_at.is_some());
    let updated = field(&e, "mem:knowledge:01A", "updated_at");
    assert_ne!(updated.as_deref(), Some("100.0"));

    // Again, with nothing new: said, and not an update.
    let again = promote("py", None);
    assert_eq!(again["note"], "Already promoted to this domain.");
    assert_eq!(again["skill_domains"], json!(["python"]));
    assert_eq!(field(&e, "mem:knowledge:01A", "updated_at"), updated);
    assert_eq!(field(&e, "mem:knowledge:01A", "promoted_at"), promoted_at);

    // A second domain joins the first, in order.
    let second = promote(
        "docker",
        Some(json!([{"kind": "do", "text": "pin base images"}])),
    );
    assert_eq!(second["skill_domains"], json!(["docker", "python"]));
    assert_eq!(
        second["reference_rules"],
        json!([{"kind": "do", "text": "pin base images"}])
    );
    assert_eq!(
        field(&e, "mem:knowledge:01A", "skill_rules").as_deref(),
        Some(r#"[{"kind": "do", "text": "pin base images"}]"#)
    );

    // Rules can change on an article already promoted, and an empty list
    // clears them.
    let replaced = promote(
        "python",
        Some(json!([{"kind": "watch", "text": "lockfile drift"}])),
    );
    assert!(
        replaced["note"]
            .as_str()
            .unwrap()
            .starts_with("Compiles into")
    );
    assert_eq!(
        replaced["reference_rules"],
        json!([{"kind": "watch", "text": "lockfile drift"}])
    );
    let cleared = promote("python", Some(json!([])));
    assert_eq!(
        cleared["note"],
        "Extracted rules cleared — the article reverts to a single summary Reference rule at \
         the next compile."
    );
    assert!(cleared.get("reference_rules").is_none());
    assert_eq!(
        field(&e, "mem:knowledge:01A", "skill_rules").as_deref(),
        Some("[]")
    );

    // Demoting one domain leaves the other.
    let demoted = e
        .promote_knowledge("mem:knowledge:01A", Some("python"), true, None)
        .unwrap();
    assert_eq!(
        demoted,
        json!({
            "key": "mem:knowledge:01A",
            "demoted_from": "python",
            "skill_domains": ["docker"],
            "note": "Recompile with compile_skill(domain='python') to drop its Reference rule from the skill.",
        })
    );
    assert_eq!(
        field(&e, "mem:knowledge:01A", "skill_domains").as_deref(),
        Some(r#"["docker"]"#)
    );
}

// -- briefing: suggestions -------------------------------------------------------

#[test]
fn a_known_project_is_suggested_only_the_skills_close_to_its_context() {
    let e = catalogue();
    generated(
        &e,
        "mem:skill:gen:rollouts-local",
        "rollouts",
        "docker deploys staging",
        &[],
    );
    generated(
        &e,
        "mem:skill:gen:canary-local",
        "canary",
        "docker deploys canary",
        &[],
    );
    generated(
        &e,
        "mem:skill:gen:blue-local",
        "blue",
        "docker deploys canary",
        &[],
    );
    put(
        &e,
        "mem:project:shipping",
        "docker deploys",
        &[
            ("project_name", "shipping"),
            ("description", "docker deploys"),
            ("stack", "staging"),
        ],
    );
    let out = e.briefing(Some("shipping"), false).unwrap();
    let section = &out["skill_suggestions"];
    assert!(section.get("note").is_none(), "not a greenfield project");
    let skills = section["skills"].as_array().unwrap();
    assert_eq!(
        ids(&section["skills"]),
        [
            "mem:skill:gen:rollouts-local",
            "mem:skill:gen:deploys-local",
            "mem:skill:gen:blue-local",
        ],
        "the three closest, best first and a tie by key; the python skills are nowhere near"
    );
    assert!(close(&skills[0]["similarity"], 1.0), "{section}");
    assert_eq!(
        skills[0]["load_with"],
        "get_skill('mem:skill:gen:rollouts-local')"
    );
    assert_eq!(skills[1]["description"], "How releases go out");
    assert_ne!(
        out.as_object().unwrap().keys().next().unwrap(),
        "skill_suggestions",
        "the project's own context still leads"
    );
}

#[test]
fn a_project_with_an_empty_context_is_matched_by_its_name() {
    let e = catalogue();
    put(&e, "mem:project:python", "", &[("project_name", "python")]);
    let out = e.briefing(Some("python"), false).unwrap();
    assert_eq!(
        ids(&out["skill_suggestions"]["skills"]),
        ["mem:skill:gen:python-local", "mem:skill:python-notes"]
    );

    // Nothing close enough: no section at all.
    put(&e, "mem:project:garden", "", &[("project_name", "garden")]);
    assert!(
        e.briefing(Some("garden"), false)
            .unwrap()
            .get("skill_suggestions")
            .is_none()
    );
}

#[test]
fn a_greenfield_project_is_shown_the_catalogue_by_name() {
    let e = engine();
    assert!(
        e.briefing(Some("newproj"), false)
            .unwrap()
            .get("skill_suggestions")
            .is_none(),
        "no skills, nothing to suggest"
    );
    generated(
        &e,
        "mem:skill:gen:retired-local",
        "retired",
        "retired",
        &[("state", "archived")],
    );
    assert!(
        e.briefing(Some("newproj"), false)
            .unwrap()
            .get("skill_suggestions")
            .is_none(),
        "an archived skill is not suggested"
    );

    for i in (0..12).rev() {
        generated(
            &e,
            &format!("mem:skill:gen:s{i:02}-local"),
            &format!("s{i:02}"),
            "words",
            &[],
        );
    }
    let out = e.briefing(Some("newproj"), false).unwrap();
    assert_eq!(
        out.as_object().unwrap().keys().next().unwrap(),
        "skill_suggestions"
    );
    let section = &out["skill_suggestions"];
    assert!(
        section["note"]
            .as_str()
            .unwrap()
            .starts_with("Greenfield project (no context yet).")
    );
    let skills = section["skills"].as_array().unwrap();
    assert_eq!(skills.len(), 10);
    assert_eq!(skills[0]["skill_id"], "mem:skill:gen:s00-local");
    assert_eq!(skills[9]["skill_id"], "mem:skill:gen:s09-local");
    assert!(
        skills[0].get("similarity").is_none(),
        "nothing to compare with"
    );

    // A hook's briefing has no skill sections.
    assert!(
        e.session_briefing(Some("newproj"), false)
            .unwrap()
            .get("skill_suggestions")
            .is_none()
    );
}

// -- briefing: pending updates ---------------------------------------------------

const LONG_RULE: &str =
    "Always put slow work on a boring queue and never in the request, however small it looks";

fn lesson(e: &Engine, key: &str, created_at: &str, text: &str) {
    put(
        e,
        key,
        &format!("work recorded as {key}"),
        &[
            ("tags", r#"["python"]"#),
            ("project", "alpha"),
            ("outcome", "succeeded"),
            ("lesson", text),
            ("created_at", created_at),
            ("updated_at", created_at),
        ],
    );
}

/// A python skill compiled at 5000 from four sources, of which one has
/// since been edited, one archived and one deleted.
fn stale_skill() -> Engine {
    let e = engine();
    lesson(&e, "mem:episodic:s1", "1000.0", "use queues");
    lesson(&e, "mem:episodic:s2", "1000.0", "use queues");
    lesson(&e, "mem:episodic:s3", "1000.0", "use queues");
    e.store()
        .set_field("mem:episodic:s1", "updated_at", "6000.0")
        .unwrap();
    e.store()
        .set_field("mem:episodic:s2", "state", "archived")
        .unwrap();
    let rules = json!([
        {"kind": "dont", "name": "Celery", "text": "Celery was too much", "sources": ["mem:episodic:s1"]},
        {"kind": "do", "text": LONG_RULE, "sources": ["mem:episodic:s1", "mem:episodic:s2"]},
        {"kind": "dont", "name": "", "text": "Avoid threads", "sources": ["mem:episodic:s2"]},
        {"kind": "note", "text": "untouched", "sources": ["mem:episodic:s3"]},
        "not a rule",
    ])
    .to_string();
    generated(
        &e,
        "mem:skill:gen:python-local",
        "python",
        "python",
        &[
            ("compiled_at", "5000.0"),
            (
                "source_manifest",
                r#"["mem:episodic:s1", "mem:episodic:s2", "mem:episodic:s3", "mem:episodic:gone"]"#,
            ),
            ("rule_manifest", rules.as_str()),
        ],
    );
    e
}

#[test]
fn a_skill_whose_sources_changed_or_went_is_flagged_high_risk() {
    let e = stale_skill();
    let out = e.briefing(Some("alpha"), false).unwrap();
    let updates = out["skill_updates"].as_array().unwrap();
    assert_eq!(updates.len(), 1);
    let update = &updates[0];
    assert_eq!(update["skill_id"], "mem:skill:gen:python-local");
    assert_eq!(update["name"], "python-local");
    assert_eq!(update["domain"], "python");
    assert_eq!(update["batch_accept_eligible"], false);
    assert_eq!(
        update["full_diff"],
        "compile_skill(domain='python', mode='propose')"
    );
    let cut: String = LONG_RULE.chars().take(60).collect();
    assert_eq!(
        update["changes"],
        json!([
            {
                "change": "source_updated",
                "risk": "high",
                "source": "mem:episodic:s1",
                "feeds_rules": ["Avoid Celery", cut],
                "gist": "source memory updated — its rules may be rewritten",
            },
            {
                "change": "source_removed",
                "risk": "high",
                "source": "mem:episodic:s2",
                "feeds_rules": [cut, "Avoid threads"],
                "gist": "source memory gone — its rules may be removed",
            },
            {
                "change": "source_removed",
                "risk": "high",
                "source": "mem:episodic:gone",
                "gist": "source memory gone — its rules may be removed",
            },
        ])
    );
}

#[test]
fn new_lessons_and_references_since_the_compile_are_low_risk_and_summarised() {
    let e = engine();
    lesson(&e, "mem:episodic:s1", "1000.0", "use queues");
    generated(
        &e,
        "mem:skill:gen:python-local",
        "python",
        "python",
        &[
            ("compiled_at", "5000.0"),
            (
                "source_manifest",
                r#"["mem:episodic:s1", "mem:knowledge:r0"]"#,
            ),
        ],
    );
    put(
        &e,
        "mem:knowledge:r0",
        "the body of mem:knowledge:r0",
        &[
            ("title", "Already compiled in"),
            ("skill_domains", r#"["python"]"#),
            ("promoted_at", "7000.0"),
            ("created_at", "1000.0"),
            ("updated_at", "1000.0"),
        ],
    );
    // A skill with no domain, and one archived, have nothing pending.
    generated(&e, "mem:skill:gen:nodomain-local", "", "nothing", &[]);
    generated(
        &e,
        "mem:skill:gen:golang-local",
        "golang",
        "golang",
        &[
            ("state", "archived"),
            ("source_manifest", r#"["mem:episodic:gone"]"#),
        ],
    );
    assert!(
        e.briefing(Some("alpha"), false)
            .unwrap()
            .get("skill_updates")
            .is_none(),
        "nothing has changed since the compile"
    );

    for i in 1..=5 {
        lesson(
            &e,
            &format!("mem:episodic:n{i}"),
            "7000.0",
            "prefer small functions",
        );
    }
    // Recorded since, but with nothing a rule could be made from.
    put(
        &e,
        "mem:episodic:chatter",
        "talked about python",
        &[("tags", r#"["python"]"#), ("created_at", "7000.0")],
    );
    let promoted = |key: &str, title: &str, at: &str| {
        put(
            &e,
            key,
            &format!("the body of {key}"),
            &[
                ("title", title),
                ("skill_domains", r#"["python"]"#),
                ("promoted_at", at),
            ],
        );
    };
    promoted("mem:knowledge:r1", "Pinning dependencies", "7000.0");
    promoted("mem:knowledge:r2", "", "7000.0");
    promoted("mem:knowledge:r3", "Lockfiles", "7000.0");
    promoted("mem:knowledge:r4", "Wheels", "7000.0");
    promoted("mem:knowledge:r5", "Promoted before the compile", "4000.0");

    let out = e.briefing(Some("alpha"), false).unwrap();
    let update = &out["skill_updates"][0];
    assert_eq!(update["batch_accept_eligible"], true);
    assert_eq!(
        update["changes"],
        json!([
            {"change": "new_source", "risk": "low", "source": "mem:episodic:n1", "gist": "work recorded as mem:episodic:n1"},
            {"change": "new_source", "risk": "low", "source": "mem:episodic:n2", "gist": "work recorded as mem:episodic:n2"},
            {"change": "new_source", "risk": "low", "source": "mem:episodic:n3", "gist": "work recorded as mem:episodic:n3"},
            {"change": "new_source", "risk": "low", "gist": "+2 more new lesson-bearing memories"},
            {"change": "new_reference", "risk": "low", "source": "mem:knowledge:r1", "gist": "Pinning dependencies"},
            {"change": "new_reference", "risk": "low", "source": "mem:knowledge:r2", "gist": "the body of mem:knowledge:r2"},
            {"change": "new_reference", "risk": "low", "source": "mem:knowledge:r3", "gist": "Lockfiles"},
            {"change": "new_reference", "risk": "low", "gist": "+1 more promoted articles"},
        ])
    );
}

// -- knowledge watch -------------------------------------------------------------

#[test]
fn the_knowledge_watch_can_be_switched_off_and_needs_a_skill_to_watch_for() {
    let article = |e: &Engine| {
        put(
            e,
            "mem:knowledge:01K",
            "python background work queues",
            &[("feed_name", "news")],
        );
    };
    let empty = engine();
    article(&empty);
    assert!(empty.knowledge_watch().unwrap().is_empty(), "no skills");

    let off = engine_with(EngineConfig {
        skill_knowledge_watch_days: 0,
        ..config()
    });
    generated(
        &off,
        "mem:skill:gen:python-local",
        "python",
        "python background work queues",
        &[],
    );
    article(&off);
    assert!(off.knowledge_watch().unwrap().is_empty(), "switched off");

    let quiet = engine();
    generated(
        &quiet,
        "mem:skill:gen:python-local",
        "python",
        "python background work queues",
        &[],
    );
    assert!(quiet.knowledge_watch().unwrap().is_empty(), "no articles");
    generated(
        &quiet,
        "mem:skill:gen:nodomain-local",
        "",
        "python background work queues",
        &[],
    );
    put(
        &quiet,
        "mem:knowledge:old",
        "python background work queues",
        &[("created_at", "1000.0")],
    );
    assert!(
        quiet.knowledge_watch().unwrap().is_empty(),
        "an article from before the window is not news"
    );
}

#[test]
fn the_watch_lists_the_three_closest_articles_with_contradictions_first() {
    let e = engine();
    let rules = json!([
        {"kind": "do", "text": "always use boring queues for python background work"},
        {"kind": "note", "text": ""},
    ])
    .to_string();
    generated(
        &e,
        "mem:skill:gen:python-local",
        "python",
        "python background work queues",
        &[
            ("rule_manifest", rules.as_str()),
            ("source_manifest", r#"["mem:knowledge:cited"]"#),
        ],
    );
    // A skill stored with no vector has nothing to compare an article with.
    e.store()
        .upsert(
            "mem:skill:gen:bare-local",
            &Fields::from([
                ("name".to_owned(), "bare-local".to_owned()),
                ("domain".to_owned(), "bare".to_owned()),
                ("state".to_owned(), "active".to_owned()),
            ]),
            None,
        )
        .unwrap();

    put(
        &e,
        "mem:knowledge:exact",
        "python background work queues",
        &[("title", "Queues, again"), ("feed_name", "news")],
    );
    put(
        &e,
        "mem:knowledge:close",
        "python background work queues explained",
        &[("source_url", "https://example.org/queues")],
    );
    put(
        &e,
        "mem:knowledge:against",
        "never use boring queues for python background work",
        &[],
    );
    put(
        &e,
        "mem:knowledge:fourth",
        "python background work queues for long running jobs",
        &[],
    );
    put(&e, "mem:knowledge:far", "gardening in february", &[]);
    put(
        &e,
        "mem:knowledge:cited",
        "python background work queues",
        &[],
    );
    put(
        &e,
        "mem:knowledge:promoted",
        "python background work queues",
        &[("skill_domains", r#"["python"]"#)],
    );
    put(
        &e,
        "mem:knowledge:archived",
        "python background work queues",
        &[("state", "archived")],
    );
    e.store()
        .upsert(
            "mem:knowledge:vectorless",
            &Fields::from([
                (
                    "content".to_owned(),
                    "python background work queues".to_owned(),
                ),
                ("state".to_owned(), "active".to_owned()),
                ("created_at".to_owned(), omnimem_engine::pyfmt::now_str()),
            ]),
            None,
        )
        .unwrap();

    let watch = e.knowledge_watch().unwrap();
    assert_eq!(watch.len(), 1, "{watch:?}");
    assert_eq!(watch[0]["skill_id"], "mem:skill:gen:python-local");
    assert_eq!(watch[0]["domain"], "python");
    assert_eq!(
        watch[0]["note"],
        "Relevant recent knowledge — review, and promote_knowledge(key, domain='python') to \
         compile an article into the skill's Reference section."
    );
    let articles = watch[0]["articles"].as_array().unwrap();
    let listed: Vec<&str> = articles
        .iter()
        .map(|a| a["key"].as_str().unwrap())
        .collect();
    assert_eq!(
        listed,
        [
            "mem:knowledge:against",
            "mem:knowledge:exact",
            "mem:knowledge:close"
        ],
        "the flagged one first, then by closeness, and no more than three"
    );
    assert_eq!(articles[0]["possible_contradiction"], true);
    assert_eq!(
        articles[0]["conflicts_with_rules"],
        json!(["always use boring queues for python background work"])
    );
    assert_eq!(
        articles[1],
        json!({
            "key": "mem:knowledge:exact",
            "gist": "Queues, again",
            "feed_name": "news",
            "similarity": 1.0,
        })
    );
    assert_eq!(
        articles[2]["gist"],
        "python background work queues explained"
    );
    assert_eq!(articles[2]["source_url"], "https://example.org/queues");
    assert!(articles[2].get("possible_contradiction").is_none());
}
