//! Skill bundles through the engine: what an export carries and leaves
//! behind, and what an import plans and writes. A real store (SQLite in
//! memory) on each side and a bag-of-words embedder.

use std::io::{Cursor, Read};
use std::sync::Arc;

use omnimem_core::{EmbeddingError, Namespace, TextEmbedder, VECTOR_DIM};
use omnimem_engine::transfer::{EXPORT_FORMAT, SkillExport, validate_skill_import};
use omnimem_engine::{Engine, EngineConfig};
use omnimem_store::{Fields, Store};
use serde_json::{Map, Value, json};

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
    Engine::new(
        Arc::new(Store::open_in_memory().unwrap()),
        Arc::new(Words),
        EngineConfig::default(),
    )
}

fn put(e: &Engine, key: &str, content: &str, extra: &[(&str, &str)]) {
    let mut f: Fields = [
        ("content", content),
        ("state", "active"),
        ("created_at", "1700000000.0"),
        ("updated_at", "1700000000.0"),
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

const SKILL: &str = "mem:skill:gen:python-local";
const BODY: &str = "# python-local\n\nUse boring queues.\n";

/// A compiled skill as the compiler stores one, citing `sources`.
fn skill(e: &Engine, sources: &[&str], extra: &[(&str, &str)]) {
    let manifest = serde_json::to_string(sources).unwrap();
    let mut fields = vec![
        ("name", "python-local"),
        ("description", "Lessons from python work"),
        ("domain", "python"),
        ("user", "local"),
        ("body", BODY),
        ("generated", "true"),
        ("contract_version", "1"),
        ("source_manifest", manifest.as_str()),
        ("rule_manifest", "[]"),
        ("blessed", "1"),
        ("surface_score", "3.0"),
        ("recall_count", "12"),
        ("last_recalled", "1700000500.0"),
    ];
    fields.extend_from_slice(extra);
    put(e, SKILL, "python-local", &fields);
}

fn export(e: &Engine, key: &str) -> SkillExport {
    e.build_skill_export(key).unwrap().unwrap()
}

/// Every file in a bundle, by name.
fn unzip(data: &[u8]) -> Vec<(String, Vec<u8>)> {
    let mut archive = zip::ZipArchive::new(Cursor::new(data)).unwrap();
    (0..archive.len())
        .map(|i| {
            let mut file = archive.by_index(i).unwrap();
            let name = file.name().unwrap().into_owned();
            let mut contents = Vec::new();
            file.read_to_end(&mut contents).unwrap();
            (name, contents)
        })
        .collect()
}

fn json_file(files: &[(String, Vec<u8>)], name: &str) -> Value {
    let (_, data) = files
        .iter()
        .find(|(n, _)| n == name)
        .unwrap_or_else(|| panic!("no {name} in the bundle"));
    serde_json::from_slice(data).unwrap()
}

#[test]
fn only_a_stored_generated_skill_can_be_exported() {
    let e = engine();
    let refused = |key: &str| e.build_skill_export(key).unwrap().unwrap_err();
    assert_eq!(refused("mem:episodic:01A"), "Not a skill key");
    assert_eq!(refused(SKILL), "Skill not found");

    put(
        &e,
        "mem:skill:handwritten",
        "an authored skill",
        &[("name", "handwritten"), ("body", "# mine\n")],
    );
    assert_eq!(
        refused("mem:skill:handwritten"),
        "Only generated skills can be exported"
    );
    put(
        &e,
        "mem:skill:gen:flagged-local",
        "flagged false",
        &[("name", "flagged"), ("generated", "false")],
    );
    assert_eq!(
        refused("mem:skill:gen:flagged-local"),
        "Only generated skills can be exported"
    );
}

#[test]
fn an_export_is_a_checksummed_bundle_without_what_only_this_instance_knows() {
    let e = engine();
    put(
        &e,
        "mem:episodic:01A",
        "work on alpha",
        &[
            ("lesson", "Use boring queues."),
            ("recall_count", "9"),
            ("last_recalled", "1700000400.0"),
        ],
    );
    skill(&e, &["mem:episodic:01A"], &[]);

    let out = export(&e, SKILL);
    assert_eq!(out.memory_count, 1);
    assert!(out.missing_sources.is_empty());
    let stamp = out
        .filename
        .strip_prefix("omnimem_skill_python-local_")
        .and_then(|rest| rest.strip_suffix(".zip"))
        .unwrap_or_else(|| panic!("unexpected name {}", out.filename));
    assert_eq!(stamp.len(), 15, "YYYYmmdd_HHMMSS: {stamp}");

    let files = unzip(&out.data);
    let names: Vec<&str> = files.iter().map(|(n, _)| n.as_str()).collect();
    assert_eq!(
        names,
        [
            "manifest.json",
            "skill.json",
            "SKILL.md",
            "memories/0000.json"
        ],
        "no feeds.json when no feed influences the domain"
    );

    let manifest = json_file(&files, "manifest.json");
    assert_eq!(manifest["format"], EXPORT_FORMAT);
    assert_eq!(manifest["format_version"], json!(2));
    assert_eq!(manifest["omnimem_version"], env!("CARGO_PKG_VERSION"));
    assert_eq!(manifest["skill_key"], SKILL);
    assert_eq!(manifest["name"], "python-local");
    assert_eq!(manifest["domain"], "python");
    assert_eq!(manifest["user"], "local");
    assert_eq!(manifest["memory_count"], json!(1));
    assert_eq!(manifest["missing_sources"], json!([]));
    assert_eq!(manifest["feed_count"], json!(0));
    let exported_at = manifest["exported_at"].as_str().unwrap();
    assert_eq!(exported_at.len(), 20, "{exported_at}");
    assert!(exported_at.ends_with('Z'));
    let mut summed: Vec<&str> = manifest["checksums"]
        .as_object()
        .unwrap()
        .keys()
        .map(String::as_str)
        .collect();
    summed.sort_unstable();
    assert_eq!(summed, ["SKILL.md", "memories/0000.json", "skill.json"]);

    let (_, body) = files.iter().find(|(n, _)| n == "SKILL.md").unwrap();
    assert_eq!(body, BODY.as_bytes());
    let skill_json = json_file(&files, "skill.json");
    assert_eq!(skill_json["body"], BODY);
    let memory = json_file(&files, "memories/0000.json");
    assert_eq!(memory["key"], "mem:episodic:01A");
    assert_eq!(memory["fields"]["lesson"], "Use boring queues.");
    for local in ["recall_count", "last_recalled", "vector"] {
        assert!(skill_json.get(local).is_none(), "skill {local} travelled");
        assert!(
            memory["fields"].get(local).is_none(),
            "memory {local} travelled"
        );
    }

    // What the exporter decided about its skill stays behind on import.
    let bundle = validate_skill_import(&out.data).unwrap();
    assert!(!bundle.skill_fields.contains_key("blessed"));
    assert!(!bundle.skill_fields.contains_key("surface_score"));
    assert_eq!(
        bundle.manifest["omnimem_version"],
        env!("CARGO_PKG_VERSION")
    );
}

#[test]
fn sources_an_export_cannot_bundle_are_listed_as_missing() {
    let e = engine();
    put(&e, "mem:episodic:01A", "work on alpha", &[]);
    put(&e, "mem:preference:01P", "british spelling", &[]);
    skill(
        &e,
        &[
            "mem:episodic:01A",
            "mem:episodic:gone",
            "mem:preference:01P",
            "mem:episodic:01A",
        ],
        &[("name", "My Skill/2!")],
    );
    let out = export(&e, SKILL);
    assert_eq!(out.memory_count, 1, "a source cited twice travels once");
    assert_eq!(
        out.missing_sources,
        ["mem:episodic:gone", "mem:preference:01P"],
        "a deleted source, and one outside the namespaces a bundle carries"
    );
    assert!(
        out.filename.starts_with("omnimem_skill_My_Skill_2__"),
        "{}",
        out.filename
    );

    let bundle = validate_skill_import(&out.data).unwrap();
    assert_eq!(
        bundle.warnings,
        [
            "2 cited source memories are not in the bundle (missing on the exporting instance); \
             the skill will cite keys that may not resolve here",
            "The exporting instance already reported 2 source memories missing at export time",
        ]
    );

    // A skill with no name still gets a file name.
    skill(&e, &[], &[("name", "")]);
    assert!(
        export(&e, SKILL)
            .filename
            .starts_with("omnimem_skill_skill_"),
        "{}",
        export(&e, SKILL).filename
    );
}

#[test]
fn feeds_travel_with_their_settings_and_only_the_exported_domains_score() {
    let e = engine();
    put(&e, "mem:episodic:01A", "work on alpha", &[]);
    skill(&e, &["mem:episodic:01A"], &[]);
    let influence = |v: Value| v.to_string();
    e.store()
        .hash_set(
            "meta:feed:influence",
            &Fields::from([
                (
                    "Full".to_owned(),
                    influence(json!({
                        "url": "https://full.example/rss",
                        "skills": {"python": 4, "go": 1},
                        "licence": "open",
                        "licence_note": "CC BY 4.0",
                        "mode": "digest",
                        "project": "reading",
                        "topics": ["ai", "python"],
                    })),
                ),
                (
                    "Plain".to_owned(),
                    influence(json!({"url": "https://plain.example/rss", "skills": {"python": 2}})),
                ),
                (
                    "Elsewhere".to_owned(),
                    influence(json!({"url": "https://go.example/rss", "skills": {"go": 9}})),
                ),
            ]),
        )
        .unwrap();

    let out = export(&e, SKILL);
    let files = unzip(&out.data);
    assert_eq!(json_file(&files, "manifest.json")["feed_count"], json!(2));
    assert_eq!(
        json_file(&files, "feeds.json"),
        json!([
            {
                "licence": "open",
                "licence_note": "CC BY 4.0",
                "mode": "digest",
                "name": "Full",
                "project": "reading",
                "skills": {"python": 4},
                "topics": ["ai", "python"],
                "url": "https://full.example/rss",
            },
            {
                "name": "Plain",
                "skills": {"python": 2},
                "url": "https://plain.example/rss",
            },
        ])
    );
    let bundle = validate_skill_import(&out.data).unwrap();
    assert_eq!(bundle.feeds.len(), 2);
    assert_eq!(bundle.feeds[0]["licence_note"], "CC BY 4.0");

    // The plan says which feeds are new to the reading list it is shown.
    let other = engine();
    let current: Vec<Map<String, Value>> = vec![
        json!({"name": "Plain", "url": "https://plain.example/rss", "skills": {"python": 7}})
            .as_object()
            .unwrap()
            .clone(),
    ];
    let plan = other.plan_skill_import(&bundle, Some(&current)).unwrap();
    assert_eq!(plan["new_feeds"], json!(["Full"]));
    assert_eq!(plan["updated_feeds"], json!([]));
    assert_eq!(plan["skipped_feeds"], json!(["Plain"]));
    // Shown no reading list, it has nothing to say about feeds.
    let plan = other.plan_skill_import(&bundle, None).unwrap();
    assert_eq!(plan["new_feeds"], json!([]));
    assert_eq!(plan["skipped_feeds"], json!([]));

    // A skill with no domain has no feeds to take.
    skill(&e, &["mem:episodic:01A"], &[("domain", "")]);
    let files = unzip(&export(&e, SKILL).data);
    assert!(files.iter().all(|(n, _)| n != "feeds.json"));
    assert_eq!(json_file(&files, "manifest.json")["feed_count"], json!(0));
}

#[test]
fn an_import_plans_then_adds_only_what_is_missing() {
    let a = engine();
    put(&a, "mem:episodic:01A", "work on alpha", &[]);
    put(&a, "mem:episodic:01B", "work on beta", &[]);
    skill(&a, &["mem:episodic:01A", "mem:episodic:01B"], &[]);
    let bundle = validate_skill_import(&export(&a, SKILL).data).unwrap();

    let b = engine();
    put(&b, "mem:episodic:01B", "already here, in other words", &[]);
    let plan = b.plan_skill_import(&bundle, None).unwrap();
    assert_eq!(
        plan,
        json!({
            "skill_key": SKILL,
            "skill_exists": false,
            "new_memories": ["mem:episodic:01A"],
            "existing_memories": ["mem:episodic:01B"],
            "new_feeds": [],
            "updated_feeds": [],
            "skipped_feeds": [],
        })
    );
    assert!(
        b.store().get(SKILL).unwrap().is_none(),
        "a plan writes nothing"
    );

    let applied = b.apply_skill_import(&bundle).unwrap();
    assert_eq!(
        applied,
        json!({
            "skill_key": SKILL,
            "skill_written": true,
            "memories_written": ["mem:episodic:01A"],
            "memories_skipped": ["mem:episodic:01B"],
        })
    );
    assert_eq!(
        field(&b, "mem:episodic:01B", "content").as_deref(),
        Some("already here, in other words"),
        "an existing memory is never overwritten"
    );
    assert_eq!(field(&b, SKILL, "state").as_deref(), Some("active"));
    assert_eq!(field(&b, SKILL, "body").as_deref(), Some(BODY));
    assert!(field(&b, SKILL, "imported_at").is_some());
    assert_eq!(field(&b, SKILL, "blessed"), None);
    assert_eq!(b.store().vector_count(Namespace::Skill), 1);
    let found = b.find_skills("python").unwrap();
    assert_eq!(found["skills"][0]["skill_id"], SKILL);

    let plan = b.plan_skill_import(&bundle, None).unwrap();
    assert_eq!(plan["skill_exists"], true);
    assert_eq!(plan["new_memories"], json!([]));

    // An existing skill is left alone too, whatever the bundle says.
    b.store()
        .set_field(SKILL, "body", "# edited here\n")
        .unwrap();
    let replay = b.apply_skill_import(&bundle).unwrap();
    assert_eq!(replay["skill_written"], false);
    assert_eq!(replay["memories_written"], json!([]));
    assert_eq!(field(&b, SKILL, "body").as_deref(), Some("# edited here\n"));
}

#[test]
fn an_imported_memory_is_someone_elses_work_whatever_its_bundle_claims() {
    let a = engine();
    put(
        &a,
        "mem:episodic:01A",
        "an open lesson",
        &[
            ("licence", "open"),
            ("licence_note", "CC BY 4.0"),
            ("provenance", "asserted"),
        ],
    );
    put(
        &a,
        "mem:episodic:01B",
        "the exporter's own lesson",
        &[
            ("licence", "own"),
            ("licence_note", "mine"),
            ("provenance", "guessed"),
            ("state", "deprioritised"),
        ],
    );
    put(
        &a,
        "mem:knowledge:01K",
        "a paywalled article",
        &[("licence", "restricted"), ("licence_note", "paywalled")],
    );
    put(
        &a,
        "mem:knowledge:01L",
        "an article of no known licence",
        &[],
    );
    skill(
        &a,
        &[
            "mem:episodic:01A",
            "mem:episodic:01B",
            "mem:knowledge:01K",
            "mem:knowledge:01L",
        ],
        &[],
    );
    let bundle = validate_skill_import(&export(&a, SKILL).data).unwrap();

    let b = engine();
    let applied = b.apply_skill_import(&bundle).unwrap();
    assert_eq!(applied["memories_written"].as_array().unwrap().len(), 4);
    let read = |key: &str, name: &str| field(&b, key, name);

    assert_eq!(read("mem:episodic:01A", "licence").as_deref(), Some("open"));
    assert_eq!(
        read("mem:episodic:01A", "licence_note").as_deref(),
        Some("CC BY 4.0")
    );
    assert_eq!(
        read("mem:episodic:01A", "provenance").as_deref(),
        Some("asserted")
    );

    assert_eq!(
        read("mem:episodic:01B", "licence").as_deref(),
        Some("unknown"),
        "the exporter's own is not the importer's"
    );
    assert_eq!(read("mem:episodic:01B", "licence_note"), None);
    assert_eq!(
        read("mem:episodic:01B", "provenance").as_deref(),
        Some("concluded"),
        "a class nobody knows falls back to the namespace's default"
    );
    assert_eq!(
        read("mem:episodic:01B", "state").as_deref(),
        Some("active"),
        "lifecycle state is the importing instance's to decide"
    );

    assert_eq!(
        read("mem:knowledge:01K", "licence").as_deref(),
        Some("restricted")
    );
    assert_eq!(
        read("mem:knowledge:01K", "licence_note").as_deref(),
        Some("paywalled")
    );
    assert_eq!(
        read("mem:knowledge:01K", "provenance").as_deref(),
        Some("retrieved")
    );
    assert_eq!(
        read("mem:knowledge:01L", "licence").as_deref(),
        Some("unknown")
    );
    for key in [
        "mem:episodic:01A",
        "mem:episodic:01B",
        "mem:knowledge:01K",
        "mem:knowledge:01L",
    ] {
        assert!(read(key, "imported_at").is_some(), "{key}");
    }
    assert_eq!(b.store().vector_count(Namespace::Episodic), 2);
    assert_eq!(b.store().vector_count(Namespace::Knowledge), 2);
}
