//! Schema 7: the session log index, signals, and the gate's own records.

use std::collections::BTreeMap;

use omnimem_scrub::{CleanText, Finding, RawText, Report, Scrubber};
use omnimem_store::{
    Actor, AuditLevel, AuditQuery, Detail, Fields, NewSession, NewSignal, Origin, Recorded,
    ScrubRuleKind, SourceKind, SourceState, Store, StoreError, StoredToolCall, StoredTurn, enter,
};
use serde_json::{Value, json};

/// Made up for these tests; never a live credential.
// In two pieces, so the repository's own secret scan passes this file.
const CANARY: &str = concat!("ghp_", "Zq8LkP0vXa9TbNq8Zr2LkP0vXa9TbNq8Zr2L");

fn gate(store: &Store) -> Scrubber {
    store.gate_builder().unwrap().build().unwrap()
}

fn clean(gate: &Scrubber, text: &str) -> CleanText {
    gate.scan(&RawText::from(text)).0
}

/// Record a one-turn session whose turn holds the canary.
fn put(
    store: &Store,
    gate: &Scrubber,
    session_id: &str,
    sha: &str,
    retain: Option<f64>,
) -> Recorded {
    let mut scan = gate.session();
    let text = scan.scan(&RawText::from(
        format!("ran with token {CANARY} and it failed").as_str(),
    ));
    let turns = [StoredTurn {
        index: 0,
        role: "assistant".into(),
        ts: Some(10.0),
        text,
        tool_calls: vec![StoredToolCall {
            name: clean(gate, "Bash"),
            input_summary: clean(gate, &format!("curl -H 'Authorization: Bearer {CANARY}'")),
            status: "error".into(),
            exit_code: Some(22),
            error_class: "http_4xx".into(),
        }],
    }];
    let report = scan.finish();
    store
        .transcript_session_put(&NewSession {
            client: "claude-code",
            session_id: &clean(gate, session_id),
            client_version: &clean(gate, "2.1.0"),
            models: &[clean(gate, "claude-fable-5-2")],
            project: &clean(gate, "omnimem"),
            origin: Origin::Disk,
            started_at: Some(10.0),
            ended_at: Some(20.0),
            source_path: "/home/x/.claude/projects/p/s.jsonl",
            source_sha256: sha,
            byte_start: 0,
            byte_end: 512,
            turn_count: 1,
            report: &report,
            gate,
            retain: retain.map(|until| (&turns[..], until)),
            digest: &CleanText::from_static("[]"),
            append: false,
        })
        .unwrap()
}

fn signal(gate: &Scrubber, key: &str) -> NewSignal {
    NewSignal {
        detector: "tool_error",
        turn_index: 0,
        tool: clean(gate, "Bash"),
        error_class: "http_4xx",
        signal_key: key.to_owned(),
        excerpt: clean(gate, &format!("401 from the API with {CANARY}")),
        detail: BTreeMap::from([
            ("exit_code", Detail::Number(22)),
            ("command", Detail::Text(clean(gate, "curl"))),
        ]),
    }
}

/// Every byte SQLite holds, as text, for looking a canary up in.
fn everything(store: &Store) -> String {
    let dump = store.dump().unwrap();
    let audit = store.export_audit().unwrap();
    format!(
        "{}\n{}\n{}\n{}",
        serde_json::to_string(&dump.data).unwrap(),
        serde_json::to_string(&dump.daydream).unwrap(),
        serde_json::to_string(&audit).unwrap(),
        serde_json::to_string(&store.transcript_sessions(100, 0).unwrap()).unwrap(),
    )
}

#[test]
fn a_source_keeps_its_offset_and_switch_across_discovery() {
    let store = Store::open_in_memory().unwrap();
    let source = store
        .transcript_source_upsert(
            "codex",
            "/home/x/.codex/sessions/a.jsonl",
            SourceKind::File,
            SourceState::Found,
        )
        .unwrap();
    assert!(source.enabled);
    assert_eq!(source.byte_offset, 0);
    store
        .transcript_source_progress(source.id, 4096, 4096, "abc")
        .unwrap();
    store
        .transcript_source_set_enabled(source.id, false)
        .unwrap();
    // Discovery runs again and finds it gone: the row is the same row.
    let again = store
        .transcript_source_upsert(
            "codex",
            "/home/x/.codex/sessions/a.jsonl",
            SourceKind::File,
            SourceState::Missing,
        )
        .unwrap();
    assert_eq!(again.id, source.id);
    assert_eq!(again.state, SourceState::Missing);
    assert_eq!(
        (again.byte_offset, again.size, again.prefix_sha256.as_str()),
        (4096, 4096, "abc")
    );
    assert!(!again.enabled);
    assert!(again.last_import_at.is_some());
    assert_eq!(store.transcript_sources().unwrap().len(), 1);
}

#[test]
fn a_session_is_deduplicated_on_its_source_hash_and_id() {
    let store = Store::open_in_memory().unwrap();
    let gate = gate(&store);
    let Recorded::New(id) = put(&store, &gate, "s1", "sha-a", None) else {
        panic!("a first import is new");
    };
    store
        .daydream_signals_put(id, &[signal(&gate, "k1")])
        .unwrap();
    assert!(
        store
            .transcript_session(id)
            .unwrap()
            .unwrap()
            .daydreamed_at
            .is_some()
    );

    // The same bytes again: nothing moves, the signals stay.
    assert_eq!(
        put(&store, &gate, "s1", "sha-a", None),
        Recorded::Unchanged(id)
    );
    assert_eq!(store.daydream_signal_count().unwrap(), 1);

    // The log grew: the same row, its signals dropped, waiting to be read again.
    assert_eq!(
        put(&store, &gate, "s1", "sha-b", None),
        Recorded::Updated(id)
    );
    assert_eq!(store.daydream_signal_count().unwrap(), 0);
    let session = store.transcript_session(id).unwrap().unwrap();
    assert!(session.daydreamed_at.is_none());
    assert_eq!(session.source_sha256, "sha-b");
    assert_eq!(store.transcript_sessions_to_daydream().unwrap().len(), 1);
    assert_eq!(store.transcript_session_count().unwrap(), 1);
}

#[test]
fn no_turn_text_is_kept_unless_retention_asks() {
    let store = Store::open_in_memory().unwrap();
    let gate = gate(&store);
    let id = put(&store, &gate, "s1", "sha-a", None).id();
    assert!(!store.transcript_session(id).unwrap().unwrap().retained);
    assert!(store.transcript_session_turns(id).unwrap().is_none());
    // The row holds counts and nothing of the turn.
    assert!(!everything(&store).contains("and it failed"));

    let kept = put(&store, &gate, "s2", "sha-b", Some(f64::MAX)).id();
    assert!(store.transcript_session(kept).unwrap().unwrap().retained);
    let turns = store.transcript_session_turns(kept).unwrap().unwrap();
    assert_eq!(turns.len(), 1);
    assert_eq!(turns[0].tool_calls[0].exit_code, Some(22));
    // What comes back is raw until scanned, and scanning it changes nothing.
    let text = gate.scan(&turns[0].text).0;
    assert!(
        text.as_str()
            .starts_with("ran with token [redacted:github-token#")
    );
    assert!(text.as_str().ends_with(" and it failed"));
}

#[test]
fn retained_turns_go_when_their_time_is_up() {
    let store = Store::open_in_memory().unwrap();
    let gate = gate(&store);
    let expired = put(&store, &gate, "old", "sha-a", Some(1.0)).id();
    let live = put(&store, &gate, "new", "sha-b", Some(f64::MAX)).id();
    // Past its time it isn't handed out even before the purge runs.
    assert!(store.transcript_session_turns(expired).unwrap().is_none());
    assert_eq!(store.purge_expired_transcripts().unwrap(), 1);
    assert!(!store.transcript_session(expired).unwrap().unwrap().retained);
    assert!(store.transcript_session(live).unwrap().unwrap().retained);
    assert_eq!(store.purge_expired_transcripts().unwrap(), 0);
}

#[test]
fn a_restore_uses_the_shorter_of_local_and_original_retention() {
    let store = Store::open_in_memory().unwrap();
    let gate = gate(&store);
    let now = std::time::UNIX_EPOCH.elapsed().unwrap().as_secs() as f64;
    let day = 86_400.0;
    let row = |id: &str, imported_at: f64, until: f64| {
        json!({
            "client": "codex", "session_id": id, "origin": "disk",
            "imported_at": imported_at, "retain_until": until,
            "turns": [{"index": 0, "role": "user", "text":"a blue circle"}]
        })
    };
    let section = json!({"sessions": [
        row("local-shorter", now - day / 2.0, now + day * 30.0),
        row("original-shorter", now, now + 1000.0),
        row("locally-expired", now - day * 2.0, now + day),
        row("originally-expired", now, now - 1.0),
        row("future", now + day * 300.0, now + day * 301.0),
    ]});
    store.restore_daydream(&section, &gate, Some(1)).unwrap();
    for row in store.dump_daydream().unwrap().unwrap()["sessions"]
        .as_array()
        .unwrap()
    {
        match row["session_id"].as_str().unwrap() {
            "local-shorter" => assert_eq!(row["retain_until"], now + day / 2.0),
            "original-shorter" => assert_eq!(row["retain_until"], now + 1000.0),
            "future" => assert!(row["retain_until"].as_f64().unwrap() < now + 2.0 * day),
            _ => assert!(row.get("turns").is_none() && row.get("retain_until").is_none()),
        }
    }
}

#[test]
fn a_canary_never_reaches_the_store() {
    let store = Store::open_in_memory().unwrap();
    store.set_audit_level(AuditLevel::Full);
    let _who = enter(Actor::Cli, "test");
    let gate = gate(&store);
    let id = put(&store, &gate, "s1", "sha-a", Some(f64::MAX)).id();
    store
        .daydream_signals_put(id, &[signal(&gate, "k1")])
        .unwrap();
    let all = everything(&store);
    assert!(all.contains("[redacted:github-token#"));
    assert!(!all.contains(CANARY), "the canary is in the store");
    assert!(
        !all.contains(&CANARY[4..20]),
        "part of the canary is in the store"
    );
}

#[test]
fn a_quarantined_session_waits_for_a_person() {
    let store = Store::open_in_memory().unwrap();
    store.set_audit_level(AuditLevel::Lifecycle);
    let _who = enter(Actor::Panel, "");
    let gate = Scrubber::builder()
        .placeholder_key([1; 32])
        .quarantine_blocks(1)
        .build()
        .unwrap();
    let mut scan = gate.session();
    scan.scan(&RawText::from(concat!(
        "-----BEGIN PRIVATE",
        " KEY-----\nMIIE\n-----END PRIVATE KEY-----"
    )));
    let report = scan.finish();
    assert!(report.quarantined);
    let empty = CleanText::default();
    let id = store
        .transcript_session_put(&NewSession {
            client: "cursor",
            session_id: &clean(&gate, "q1"),
            client_version: &empty,
            models: &[],
            project: &empty,
            origin: Origin::Upload,
            started_at: None,
            ended_at: None,
            source_path: "upload.jsonl",
            source_sha256: "sha-q",
            byte_start: 0,
            byte_end: 10,
            turn_count: 1,
            report: &report,
            gate: &gate,
            retain: None,
            digest: &CleanText::from_static("[]"),
            append: false,
        })
        .unwrap()
        .id();
    assert!(store.transcript_session(id).unwrap().unwrap().quarantined);
    assert!(store.transcript_sessions_to_daydream().unwrap().is_empty());
    assert_eq!(store.transcript_session_counts().unwrap()["cursor"], (1, 1));

    assert!(store.transcript_session_release(id).unwrap());
    assert!(
        !store.transcript_session_release(id).unwrap(),
        "released once"
    );
    assert_eq!(store.transcript_sessions_to_daydream().unwrap().len(), 1);
    let log = store.audit_entries(&AuditQuery::default()).unwrap();
    assert!(
        log.iter()
            .any(|r| r.action == "log_release" && r.key == "transcript:cursor:q1")
    );
}

fn review_gate() -> Scrubber {
    Scrubber::builder()
        .without_builtin()
        .rules_toml(
            "shapes",
            "[[rules]]\nid = 'shape'\nregex = 'blue-square'\nblockAt = 1\n",
        )
        .quarantine_blocks(2)
        .build()
        .unwrap()
}

#[test]
fn dropped_segments_accumulate_across_reads_since_the_last_release() {
    let store = Store::open_in_memory().unwrap();
    let gate = review_gate();
    let append = |i: u64, text: &str| {
        let (_, report) = gate.scan(&RawText::from(text));
        assert!(
            !report.quarantined,
            "each read alone is below the threshold"
        );
        let id = store
            .transcript_session_put(&NewSession {
                client: "codex",
                session_id: &CleanText::from_static("shapes"),
                client_version: &CleanText::default(),
                models: &[],
                project: &CleanText::default(),
                origin: Origin::Disk,
                started_at: None,
                ended_at: None,
                source_path: "shapes.jsonl",
                source_sha256: &format!("sha{i}"),
                byte_start: i,
                byte_end: i + 1,
                turn_count: 1,
                report: &report,
                gate: &gate,
                retain: None,
                digest: &CleanText::from_static("[]"),
                append: i > 0,
            })
            .unwrap()
            .id();
        store.transcript_session(id).unwrap().unwrap()
    };
    assert!(!append(0, "blue-square").quarantined);
    let held = append(1, "blue-square");
    assert!(held.quarantined);
    assert_eq!(held.findings["dropped_segments"], 2);
    assert!(append(2, "circle").quarantined);
    assert!(store.transcript_session_release(held.id).unwrap());
    assert!(!append(3, "circle").quarantined);
    assert!(!append(4, "blue-square").quarantined);
    let held = append(5, "blue-square");
    assert!(held.quarantined);
    assert_eq!(held.findings["dropped_segments"], 4);
}

#[test]
fn restore_applies_the_local_gate_to_historical_and_new_findings() {
    let store = Store::open_in_memory().unwrap();
    let gate = review_gate();
    let section = json!({"sessions": [{
        "client": "codex", "session_id": "shapes", "origin": "disk",
        "quarantined": false,
        "findings": {"dropped_segments": 1, "drops_since_release": 0},
        "signals": [{"detector": "tool_error", "signal_key": "shape", "excerpt": "blue-square"}]
    }]});
    store.restore_daydream(&section, &gate, None).unwrap();
    let row = store
        .transcript_session_lookup("codex", "shapes")
        .unwrap()
        .unwrap();
    assert!(row.quarantined);
    assert_eq!(row.findings["dropped_segments"], 2);
    assert_eq!(row.findings["counts"]["shape"], 1);
    assert!(store.daydream_signals().unwrap().is_empty());
    assert!(store.transcript_session_release(row.id).unwrap());
    assert_eq!(store.daydream_signals().unwrap().len(), 1);
}

#[test]
fn deleting_a_session_takes_its_signals_and_empties_its_audit_rows() {
    let store = Store::open_in_memory().unwrap();
    store.set_audit_level(AuditLevel::Writes);
    let _who = enter(Actor::Panel, "");
    let gate = gate(&store);
    let id = put(&store, &gate, "s1", "sha-a", Some(f64::MAX)).id();
    store
        .daydream_signals_put(id, &[signal(&gate, "k1"), signal(&gate, "k2")])
        .unwrap();
    let rows = |store: &Store| -> Vec<(String, Value)> {
        store
            .audit_entries(&AuditQuery::default())
            .unwrap()
            .into_iter()
            .filter(|r| r.key == "transcript:claude-code:s1")
            .map(|r| (r.action, r.to))
            .collect()
    };
    let before = rows(&store);
    assert_eq!(before.len(), 1);
    assert_eq!(before[0].0, "log_import");
    assert_eq!(before[0].1["turns"], json!(1));

    assert!(store.transcript_session_delete(id).unwrap());
    assert!(!store.transcript_session_delete(id).unwrap());
    assert!(store.transcript_session(id).unwrap().is_none());
    assert_eq!(store.daydream_signal_count().unwrap(), 0);
    let after = rows(&store);
    let import = after.iter().find(|r| r.0 == "log_import").unwrap();
    assert_eq!(
        import.1,
        json!({}),
        "the import's detail is gone, the row stays"
    );
    let delete = after.iter().find(|r| r.0 == "log_delete").unwrap();
    assert_eq!(delete.1, json!({"scrubbed": 1}));
}

#[test]
fn forgetting_a_daydreamed_memory_empties_the_excerpts_it_came_from() {
    let store = Store::open_in_memory().unwrap();
    let gate = gate(&store);
    let id = put(&store, &gate, "s1", "sha-a", None).id();
    store
        .daydream_signals_put(
            id,
            &[
                signal(&gate, "tool_error:bash:http_4xx"),
                signal(&gate, "other"),
            ],
        )
        .unwrap();
    let key = "mem:episodic:01DAYDREAM0000000000000000";
    let fields: Fields = [
        (
            "content",
            "curl to the API fails with 401 until the token is refreshed",
        ),
        ("origin", "daydream"),
        ("signal_key", "tool_error:bash:http_4xx"),
        // An earlier suggestion, before each reference carried its key.
        (
            "source_refs",
            r#"[{"client":"claude-code","session":"s1","turn":0}]"#,
        ),
    ]
    .into_iter()
    .map(|(k, v)| (k.to_owned(), v.to_owned()))
    .collect();
    store.upsert(key, &fields, None).unwrap();

    store.delete(key).unwrap();
    let signals = store.daydream_signals_of(id).unwrap();
    assert_eq!(
        signals.len(),
        2,
        "the rows stay, so the pattern still counts as seen"
    );
    for signal in signals {
        let excerpt = gate.scan(&signal.excerpt).0;
        if signal.signal_key == "other" {
            assert!(!excerpt.is_empty());
        } else {
            assert!(excerpt.is_empty(), "the forgotten memory's excerpt is gone");
            assert_eq!(signal.detail, json!({}));
        }
    }
}

#[test]
fn forgetting_follows_each_exact_signal_reference() {
    let store = Store::open_in_memory().unwrap();
    let gate = gate(&store);
    let mut refs = Vec::new();
    for name in ["one", "two", "unrelated"] {
        let id = put(&store, &gate, name, name, None).id();
        let key = if name == "two" { "second" } else { "first" };
        store
            .daydream_signals_put(
                id,
                &[
                    signal(&gate, key),
                    signal(&gate, "same-turn"),
                    NewSignal {
                        turn_index: 1,
                        ..signal(&gate, key)
                    },
                    NewSignal {
                        detector: "recovery",
                        ..signal(&gate, key)
                    },
                ],
            )
            .unwrap();
        if name != "unrelated" {
            refs.push(json!({"client":"claude-code", "session":name, "turn":0,
                             "detector":"tool_error", "signal_key": key}));
        }
    }
    let key = "mem:episodic:suggestion";
    let mut fields = Fields::from([
        ("content".to_owned(), "a repeated observation".to_owned()),
        ("origin".to_owned(), "daydream".to_owned()),
        ("signal_key".to_owned(), "first".to_owned()),
    ]);
    // A key alone cannot tell which session supplied the words.
    store.upsert(key, &fields, None).unwrap();
    store.delete(key).unwrap();
    assert!(
        store
            .daydream_signals()
            .unwrap()
            .iter()
            .all(|s| !s.detail.as_object().unwrap().is_empty())
    );
    fields.insert("source_refs".to_owned(), json!(refs).to_string());
    store.upsert(key, &fields, None).unwrap();
    store.delete(key).unwrap();
    for s in store.daydream_signals().unwrap() {
        let scrubbed = s.session_id != "unrelated"
            && s.detector == "tool_error"
            && s.turn_index == 0
            && s.signal_key != "same-turn";
        assert_eq!(gate.scan(&s.excerpt).0.is_empty(), scrubbed);
        assert_eq!(s.detail == json!({}), scrubbed);
    }
}

#[test]
fn older_corrections_follow_the_referenced_turn_even_if_the_words_differ() {
    let store = Store::open_in_memory().unwrap();
    let gate = gate(&store);
    let id = put(&store, &gate, "shapes", "shapes", None).id();
    let corrections: Vec<_> = ["first", "second", "first"]
        .into_iter()
        .enumerate()
        .map(|(i, key)| NewSignal {
            turn_index: i as u32,
            detector: "user_correction",
            ..signal(&gate, &format!("user_correction:{key}"))
        })
        .collect();
    store.daydream_signals_put(id, &corrections).unwrap();
    let key = "mem:preference:shapes";
    let refs = json!([
        {"client":"claude-code", "session":"shapes", "turn":0},
        {"client":"claude-code", "session":"shapes", "turn":1}
    ]);
    store
        .upsert(
            key,
            &Fields::from([
                ("origin".into(), "daydream".into()),
                ("signal_key".into(), "user_correction:first".into()),
                ("source_refs".into(), refs.to_string()),
            ]),
            None,
        )
        .unwrap();
    store.delete(key).unwrap();
    for s in store.daydream_signals_of(id).unwrap() {
        assert_eq!(gate.scan(&s.excerpt).0.is_empty(), s.turn_index < 2);
    }
}

#[test]
fn signals_come_back_in_a_fixed_order() {
    let store = Store::open_in_memory().unwrap();
    let gate = gate(&store);
    let b = put(&store, &gate, "b", "sha-b", None).id();
    let a = put(&store, &gate, "a", "sha-a", None).id();
    let at = |turn: u32, detector: &'static str| NewSignal {
        detector,
        turn_index: turn,
        ..signal(&gate, "k")
    };
    store
        .daydream_signals_put(b, &[at(3, "retry_loop"), at(1, "tool_error")])
        .unwrap();
    store
        .daydream_signals_put(a, &[at(2, "tool_error"), at(2, "recovery")])
        .unwrap();
    let order: Vec<(String, u32, String)> = store
        .daydream_signals()
        .unwrap()
        .into_iter()
        .map(|s| (s.session_id, s.turn_index, s.detector))
        .collect();
    assert_eq!(
        order,
        [
            ("a", 2, "recovery"),
            ("a", 2, "tool_error"),
            ("b", 1, "tool_error"),
            ("b", 3, "retry_loop")
        ]
        .map(|(s, t, d)| (s.to_owned(), t, d.to_owned()))
    );
}

#[test]
fn a_registered_secret_is_kept_as_a_hash_and_the_gate_finds_it() {
    let store = Store::open_in_memory().unwrap();
    assert!(
        store
            .scrub_fingerprint_add("pin", "1234")
            .unwrap()
            .is_none(),
        "too short"
    );
    let row = store
        .scrub_fingerprint_add("database", "plain-lowercase-words\n")
        .unwrap()
        .unwrap();
    assert_eq!((row.label.as_str(), row.len), ("database", 21));
    // The same value again is the same row, relabelled.
    let again = store
        .scrub_fingerprint_add("db", "plain-lowercase-words")
        .unwrap()
        .unwrap();
    assert_eq!(again.id, row.id);
    assert_eq!(store.scrub_fingerprints().unwrap().len(), 1);
    assert!(
        !serde_json::to_string(&store.dump().unwrap().daydream)
            .unwrap()
            .contains("plain-lowercase")
    );

    let (out, _) = gate(&store).scan(&RawText::from("psql with plain-lowercase-words worked"));
    assert!(
        out.as_str()
            .starts_with("psql with [redacted:known-secret#"),
        "{out}"
    );

    assert!(store.scrub_fingerprint_delete(row.id).unwrap());
    let (out, _) = gate(&store).scan(&RawText::from("psql with plain-lowercase-words worked"));
    assert_eq!(out.as_str(), "psql with plain-lowercase-words worked");
}

#[test]
fn a_persons_rules_and_allowlist_reach_the_gate() {
    let store = Store::open_in_memory().unwrap();
    let rules = "[[rules]]\nid = \"house-token\"\nregex = '''\\bomm_[a-z0-9]{12}\\b'''\n";
    let file = store
        .scrub_rule_add(ScrubRuleKind::Rules, "house.toml", rules)
        .unwrap();
    assert_eq!(
        store
            .scrub_rule_add(ScrubRuleKind::Rules, "house.toml", rules)
            .unwrap()
            .id,
        file.id
    );
    let text = "omm_abc123def456 and password: hunter2correcthorse";
    let out = gate(&store).scan(&RawText::from(text)).0;
    assert!(out.as_str().starts_with("[redacted:house-token#"), "{out}");
    assert!(!out.as_str().contains("hunter2"));

    store
        .scrub_rule_add(
            ScrubRuleKind::AllowStopword,
            "password-assignment",
            "hunter2",
        )
        .unwrap();
    assert!(
        gate(&store)
            .scan(&RawText::from(text))
            .0
            .as_str()
            .ends_with("password: hunter2correcthorse")
    );

    store.scrub_rule_set_enabled(file.id, false).unwrap();
    assert!(
        gate(&store)
            .scan(&RawText::from(text))
            .0
            .as_str()
            .starts_with("omm_abc123def456")
    );

    // A rule file that doesn't compile fails the gate, it doesn't shrink it.
    store
        .scrub_rule_add(
            ScrubRuleKind::Rules,
            "broken.toml",
            "[[rules]]\nid = \"x\"\nregex = '''('''\n",
        )
        .unwrap();
    assert!(store.gate_builder().unwrap().build().is_err());
}

#[test]
fn the_placeholder_key_is_made_once() {
    let dir = std::env::temp_dir().join(format!("omnimem-transcripts-key-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    let path = dir.join("omnimem.db");
    let first = Store::open(&path).unwrap().scrub_placeholder_key().unwrap();
    let second = Store::open(&path).unwrap().scrub_placeholder_key().unwrap();
    assert_eq!(first, second);
    assert_ne!(first, [0; 32]);
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn a_store_that_never_read_a_log_writes_the_backup_it_always_did() {
    let store = Store::open_in_memory().unwrap();
    // Asking for the gate makes its key and salt, and still changes nothing.
    gate(&store);
    let dump = store.dump().unwrap();
    assert!(dump.daydream.is_none());
    let dir =
        std::env::temp_dir().join(format!("omnimem-transcripts-plain-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    let path = dir.join("b.json");
    omnimem_store::write_backup(&path, &dump).unwrap();
    assert!(!std::fs::read_to_string(&path).unwrap().contains("daydream"));
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn a_backup_cannot_switch_the_gate_off_or_bring_in_what_it_should_not() {
    let store = Store::open_in_memory().unwrap();
    let gate = gate(&store);
    let hostile = serde_json::json!({
        "scrub_rules": [
            // Would allow everything every rule finds.
            {"kind": "allow_regex", "rule": "", "body": ".", "enabled": true},
            // Would stop every log being read.
            {"kind": "rules", "rule": "broken", "body": "[[rules]]\nid = \"x\"\nregex = \"(\"", "enabled": true},
            {"kind": "allow_stopword", "rule": "", "body": "x".repeat(600)},
        ],
        "scrub_fingerprints": {"salt": "00", "items": []},
        "sources": [
            {"client": "claude-code", "path": "/home/dev/.claude/projects", "kind": "root", "state": "found"},
            {"client": "<script>", "path": "/x", "kind": "root", "state": "found"},
            {"client": "codex", "path": "/y", "kind": "root", "state": "found", "prefix_sha256": "not a hash"},
        ],
        "sessions": [
            {"client": "Claude Code!", "session_id": "s0", "origin": "disk"},
            {"client": "claude-code", "session_id": "s1", "origin": "disk", "source_sha256": "'; DROP"},
            {"client": "claude-code", "session_id": "s2", "origin": "disk", "source_sha256": "ab12",
             "retain_until": 99999999999.0,
             "turns": [{"index": 0, "role": "<b>user</b>", "text": "hello",
                        "tool_calls": [{"name": "Bash", "input_summary": "ls", "status": "ok; rm", "error_class": "x y"}]}]},
        ],
    });
    let report = store.restore_daydream(&hostile, &gate, Some(1)).unwrap();
    // The two rules that could be kept came in switched off, whatever the
    // file said; the over-long one didn't come in at all.
    assert_eq!(
        (report.scrub_rules, report.scrub_rules_switched_off),
        (2, 2)
    );
    assert!(
        store
            .scrub_rules()
            .unwrap()
            .iter()
            .all(|rule| !rule.enabled)
    );
    // So the gate still builds, and still redacts.
    let rebuilt = store.gate_builder().unwrap().build().unwrap();
    let key = concat!("ghp_", "Zq8LkP0vXa9TbNq8Zr2LkP0vXa9TbNq8Zr2L");
    let (clean, _) = rebuilt.scan(&RawText::new(format!("token {key}")));
    assert!(
        !clean.as_str().contains(key),
        "a restored allowlist switched a rule off"
    );

    // Ids that aren't ids and hashes that aren't hashes are skipped.
    assert_eq!(report.sources, 1);
    assert_eq!(report.sessions, 1);
    assert_eq!(report.skipped_invalid, 5);
    let kept = store
        .transcript_session_lookup("claude-code", "s2")
        .unwrap()
        .unwrap();
    let turns = store.transcript_session_turns(kept.id).unwrap().unwrap();
    // A role or a status that isn't one of OmniMem's own words is nothing.
    assert_eq!(turns[0].role, "");
    assert_eq!(turns[0].tool_calls[0].status, "");
    assert_eq!(turns[0].tool_calls[0].error_class, "");
}

#[test]
fn a_backup_carries_the_tables_and_restores_them_once() {
    let store = Store::open_in_memory().unwrap();
    let g = gate(&store);
    store
        .transcript_source_upsert(
            "claude-code",
            "/home/x/.claude/projects",
            SourceKind::Root,
            SourceState::Found,
        )
        .unwrap();
    let plain = put(&store, &g, "plain", "sha-a", None).id();
    let kept = put(&store, &g, "kept", "sha-b", Some(f64::MAX)).id();
    let expired = put(&store, &g, "expired", "sha-c", Some(1.0)).id();
    store
        .daydream_signals_put(plain, &[signal(&g, "k1")])
        .unwrap();
    store
        .scrub_rule_add(ScrubRuleKind::AllowStopword, "", "example")
        .unwrap();
    store
        .scrub_fingerprint_add("db", "plain-lowercase-words")
        .unwrap();

    let dump = store.dump().unwrap();
    let section = dump.daydream.clone().expect("the tables travel");
    let sessions = section["sessions"].as_array().unwrap();
    let turns_of = |id: &str| {
        sessions
            .iter()
            .find(|s| s["session_id"] == id)
            .unwrap()
            .get("turns")
            .cloned()
    };
    assert!(
        turns_of("plain").is_none(),
        "no turn text unless retention is on"
    );
    assert!(turns_of("kept").is_some());
    assert!(
        turns_of("expired").is_none(),
        "text past its time doesn't travel"
    );
    let _ = (kept, expired);

    // Written and read back as a file, then into a fresh store.
    let dir =
        std::env::temp_dir().join(format!("omnimem-transcripts-backup-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    let path = dir.join("b.json");
    omnimem_store::write_backup(&path, &dump).unwrap();
    let read = omnimem_store::read_backup(&path).unwrap();
    // Not compared whole: a time that went through JSON can come back a unit
    // in the last place off.
    let section = read.daydream.expect("the section survives the file");
    assert_eq!(section["sessions"].as_array().unwrap().len(), 3);
    let _ = std::fs::remove_dir_all(&dir);

    let other = Store::open_in_memory().unwrap();
    let other_gate = gate(&other);
    let report = other
        .restore_daydream(&section, &other_gate, Some(1))
        .unwrap();
    assert_eq!(
        (
            report.sessions,
            report.signals,
            report.sources,
            report.scrub_rules
        ),
        (3, 1, 1, 1)
    );
    // Another store's salt: its hashes mean nothing here.
    assert_eq!(
        (report.fingerprints, report.fingerprints_other_salt),
        (0, 1)
    );
    assert!(other.scrub_fingerprints().unwrap().is_empty());
    assert_eq!(other.daydream_signals().unwrap().len(), 1);
    assert!(
        other
            .transcript_sessions(10, 0)
            .unwrap()
            .iter()
            .any(|s| s.session_id == "kept" && s.retained)
    );

    // Again adds nothing.
    let again = other
        .restore_daydream(&section, &other_gate, Some(1))
        .unwrap();
    assert_eq!(
        (
            again.sessions,
            again.sessions_already_present,
            again.signals
        ),
        (0, 3, 0)
    );
    assert_eq!((again.sources, again.scrub_rules), (0, 0));

    // Onto the store it came from, the fingerprints are its own.
    let home = store.restore_daydream(&section, &g, None).unwrap();
    assert_eq!(
        (
            home.sessions,
            home.fingerprints,
            home.fingerprints_other_salt
        ),
        (0, 0, 0)
    );
}

#[test]
fn a_hand_edited_backup_goes_through_the_gate() {
    let store = Store::open_in_memory().unwrap();
    let g = gate(&store);
    let section = json!({
        "sessions": [{
            "client": "codex",
            "session_id": "edited",
            "origin": "upload",
            "project": format!("proj {CANARY}"),
            "models": [format!("model {CANARY}")],
            "imported_at": 5.0,
            "findings": {"segments": 1, "counts": {"github-token": 1, format!("X {CANARY}"): 9}, "findings": [], "quarantined": false},
            "turns": [{"index": 0, "role": "user", "text": format!("my token is {CANARY}"),
                       "tool_calls": [{"name": format!("tool {CANARY}"), "input_summary": format!("--token {CANARY}")}]}],
            "retain_until": 1.0e12,
            "signals": [{
                "detector": "tool_error", "turn_index": 0, "tool": format!("Bash {CANARY}"),
                "error_class": "x", "signal_key": "k",
                "excerpt": format!("failed with {CANARY}"),
                "detail": {"exit_code": 1, "note": format!("token {CANARY}"), "nested": {"a": CANARY}},
            }],
        }],
    });
    let report = store.restore_daydream(&section, &g, None).unwrap();
    assert_eq!((report.sessions, report.signals), (1, 1));
    let all = everything(&store);
    assert!(
        !all.contains(CANARY),
        "a secret in an edited backup reached the store"
    );
    assert!(all.contains("[redacted:github-token#"));
    assert!(store.restore_daydream(&json!([]), &g, None).is_err());
}

/// A report for a read that found nothing.
fn quiet_report(gate: &Scrubber) -> Report {
    gate.scan(&RawText::from("nothing worth keeping")).1
}

/// Record a session of the given shape through `transcript_session_put`.
#[allow(clippy::too_many_arguments)]
fn record(
    store: &Store,
    gate: &Scrubber,
    client: &str,
    session_id: &str,
    sha: &str,
    origin: Origin,
    source_path: &str,
    byte_start: u64,
    byte_end: u64,
    turn_count: u32,
    report: &Report,
    digest: &str,
    append: bool,
    models: &[&str],
) -> omnimem_store::Result<Recorded> {
    let empty = CleanText::default();
    let models: Vec<CleanText> = models.iter().map(|m| clean(gate, m)).collect();
    let digest = clean(gate, digest);
    store.transcript_session_put(&NewSession {
        client,
        session_id: &clean(gate, session_id),
        client_version: &empty,
        models: &models,
        project: &empty,
        origin,
        started_at: Some(1.0),
        ended_at: Some(2.0),
        source_path,
        source_sha256: sha,
        byte_start,
        byte_end,
        turn_count,
        report,
        gate,
        retain: None,
        digest: &digest,
        append,
    })
}

#[test]
fn a_source_can_be_unreadable_and_can_be_forgotten() {
    let store = Store::open_in_memory().unwrap();
    let source = store
        .transcript_source_upsert(
            "kiro",
            "/home/x/.kiro/db",
            SourceKind::File,
            SourceState::Unreadable,
        )
        .unwrap();
    assert_eq!(source.state.as_str(), "unreadable");
    // Reading the row back parses the same state.
    let again = store
        .transcript_source("kiro", "/home/x/.kiro/db")
        .unwrap()
        .unwrap();
    assert_eq!(again.state, SourceState::Unreadable);
    assert!(store.transcript_source_delete(source.id).unwrap());
    assert!(!store.transcript_source_delete(source.id).unwrap());
    assert!(store.transcript_sources().unwrap().is_empty());
}

#[test]
fn a_session_names_its_audit_key_and_keeps_its_digest() {
    let store = Store::open_in_memory().unwrap();
    let gate = gate(&store);
    let id = put(&store, &gate, "s1", "sha-a", None).id();
    let session = store.transcript_session(id).unwrap().unwrap();
    assert_eq!(session.audit_key(), "transcript:claude-code:s1");
    assert_eq!(
        store.transcript_session_digest(id).unwrap().as_deref(),
        Some("[]")
    );
    assert_eq!(store.transcript_session_digest(id + 100).unwrap(), None);
}

#[test]
fn an_append_carries_a_log_on_from_its_checkpoint() {
    let store = Store::open_in_memory().unwrap();
    let gate = gate(&store);
    let report = quiet_report(&gate);
    let Recorded::New(id) = record(
        &store,
        &gate,
        "codex",
        "log",
        "sha-1",
        Origin::Disk,
        "log.jsonl",
        0,
        512,
        1,
        &report,
        "[{\"t\":0}]",
        false,
        &["model-a"],
    )
    .unwrap() else {
        panic!("a first read is new");
    };
    store
        .daydream_signals_put(id, &[signal(&gate, "k1")])
        .unwrap();

    // The log grew: the same row is added to, and its signals left to be
    // found again over the whole digest.
    let more = record(
        &store,
        &gate,
        "codex",
        "log",
        "sha-2",
        Origin::Disk,
        "log.jsonl",
        512,
        1024,
        2,
        &report,
        "[{\"t\":1}]",
        true,
        &["model-a", "model-b"],
    )
    .unwrap();
    assert_eq!(more, Recorded::Appended(id));
    let row = store.transcript_session(id).unwrap().unwrap();
    assert_eq!(row.turn_count, 3);
    assert_eq!(row.byte_end, 1024);
    assert_eq!(row.source_sha256, "sha-2");
    assert_eq!(row.models, ["model-a", "model-b"]);
    assert!(row.daydreamed_at.is_none());
    assert_eq!(
        store.transcript_session_digest(id).unwrap().as_deref(),
        Some("[{\"t\":0},{\"t\":1}]")
    );
    assert_eq!(
        store.daydream_signal_count().unwrap(),
        1,
        "appending keeps the signals until the detectors run again"
    );
}

#[test]
fn a_digest_that_isnt_an_array_counts_as_nothing_when_appending() {
    let store = Store::open_in_memory().unwrap();
    let gate = gate(&store);
    let report = quiet_report(&gate);
    let Recorded::New(id) = record(
        &store,
        &gate,
        "codex",
        "log",
        "sha-1",
        Origin::Disk,
        "log.jsonl",
        0,
        512,
        1,
        &report,
        "42",
        false,
        &["m"],
    )
    .unwrap() else {
        panic!("a first read is new");
    };
    let more = record(
        &store,
        &gate,
        "codex",
        "log",
        "sha-2",
        Origin::Disk,
        "log.jsonl",
        512,
        1024,
        1,
        &report,
        "[{\"t\":1}]",
        true,
        &["m"],
    )
    .unwrap();
    assert_eq!(more, Recorded::Appended(id));
    assert_eq!(
        store.transcript_session_digest(id).unwrap().as_deref(),
        Some("[{\"t\":1}]")
    );
}

#[test]
fn an_append_that_does_not_continue_the_log_is_refused() {
    let store = Store::open_in_memory().unwrap();
    let gate = gate(&store);
    let report = quiet_report(&gate);
    // Nothing recorded yet: there is nothing to append to.
    let err = record(
        &store,
        &gate,
        "codex",
        "log",
        "sha-1",
        Origin::Disk,
        "log.jsonl",
        0,
        512,
        1,
        &report,
        "[]",
        true,
        &["m"],
    )
    .unwrap_err();
    assert!(
        matches!(&err, StoreError::InvalidField(m) if m.contains("appended")),
        "{err}"
    );
    let Recorded::New(_) = record(
        &store,
        &gate,
        "codex",
        "log",
        "sha-1",
        Origin::Disk,
        "log.jsonl",
        0,
        512,
        1,
        &report,
        "[]",
        false,
        &["m"],
    )
    .unwrap() else {
        panic!("a first read is new");
    };
    // This read does not start where the recorded one ended.
    let err = record(
        &store,
        &gate,
        "codex",
        "log",
        "sha-2",
        Origin::Disk,
        "log.jsonl",
        700,
        1024,
        1,
        &report,
        "[]",
        true,
        &["m"],
    )
    .unwrap_err();
    assert!(
        matches!(&err, StoreError::InvalidField(m) if m.contains("appended")),
        "{err}"
    );
    // Nor does a read from another file.
    let err = record(
        &store,
        &gate,
        "codex",
        "log",
        "sha-2",
        Origin::Disk,
        "other.jsonl",
        512,
        1024,
        1,
        &report,
        "[]",
        true,
        &["m"],
    )
    .unwrap_err();
    assert!(matches!(&err, StoreError::InvalidField(_)), "{err}");
    // Nor one onto a row the agent reported itself.
    let Recorded::New(_) = record(
        &store,
        &gate,
        "codex",
        "agent",
        "sha-a",
        Origin::AgentReported,
        "",
        0,
        512,
        1,
        &report,
        "[]",
        false,
        &["m"],
    )
    .unwrap() else {
        panic!("a first read is new");
    };
    let err = record(
        &store,
        &gate,
        "codex",
        "agent",
        "sha-b",
        Origin::AgentReported,
        "",
        512,
        1024,
        1,
        &report,
        "[]",
        true,
        &["m"],
    )
    .unwrap_err();
    assert!(matches!(&err, StoreError::InvalidField(_)), "{err}");
}

#[test]
fn an_agent_report_cannot_replace_a_session_that_isnt_its_own() {
    let store = Store::open_in_memory().unwrap();
    let gate = gate(&store);
    let report = quiet_report(&gate);
    let Recorded::New(person) = record(
        &store,
        &gate,
        "codex",
        "s1",
        "sha-1",
        Origin::Disk,
        "log.jsonl",
        0,
        512,
        1,
        &report,
        "[]",
        false,
        &["m"],
    )
    .unwrap() else {
        panic!("a first read is new");
    };
    let err = record(
        &store,
        &gate,
        "codex",
        "s1",
        "sha-2",
        Origin::AgentReported,
        "",
        0,
        512,
        1,
        &report,
        "[]",
        false,
        &["m"],
    )
    .unwrap_err();
    assert!(
        matches!(&err, StoreError::InvalidField(m) if m.contains("isn't the agent's")),
        "{err}"
    );
    assert_eq!(
        store
            .transcript_session(person)
            .unwrap()
            .unwrap()
            .source_sha256,
        "sha-1",
        "the person's copy wins"
    );

    // The agent's own earlier report it can replace.
    let Recorded::New(agent) = record(
        &store,
        &gate,
        "codex",
        "s2",
        "sha-a",
        Origin::AgentReported,
        "",
        0,
        512,
        1,
        &report,
        "[]",
        false,
        &["m"],
    )
    .unwrap() else {
        panic!("a first read is new");
    };
    assert_eq!(
        record(
            &store,
            &gate,
            "codex",
            "s2",
            "sha-b",
            Origin::AgentReported,
            "",
            0,
            512,
            1,
            &report,
            "[]",
            false,
            &["m"],
        )
        .unwrap(),
        Recorded::Updated(agent)
    );

    // A quarantined row is protected even from the agent.
    let held = Report {
        quarantined: true,
        ..Report::default()
    };
    let Recorded::New(_) = record(
        &store,
        &gate,
        "codex",
        "s3",
        "sha-c",
        Origin::AgentReported,
        "",
        0,
        512,
        1,
        &held,
        "[]",
        false,
        &["m"],
    )
    .unwrap() else {
        panic!("a first read is new");
    };
    let err = record(
        &store,
        &gate,
        "codex",
        "s3",
        "sha-d",
        Origin::AgentReported,
        "",
        0,
        512,
        1,
        &report,
        "[]",
        false,
        &["m"],
    )
    .unwrap_err();
    assert!(matches!(&err, StoreError::InvalidField(_)), "{err}");
}

#[test]
fn a_cursor_store_row_is_not_replaced_by_a_transcript_of_the_same_id() {
    let store = Store::open_in_memory().unwrap();
    let gate = gate(&store);
    let report = quiet_report(&gate);
    let Recorded::New(id) = record(
        &store,
        &gate,
        "cursor",
        "c1",
        "sha-1",
        Origin::Disk,
        "/home/x/.cursor/state.vscdb",
        0,
        100,
        1,
        &report,
        "[]",
        false,
        &["m"],
    )
    .unwrap() else {
        panic!("a first read is new");
    };
    let again = record(
        &store,
        &gate,
        "cursor",
        "c1",
        "sha-2",
        Origin::Disk,
        "/home/x/.cursor/sessions/c1.jsonl",
        0,
        200,
        1,
        &report,
        "[]",
        false,
        &["m"],
    )
    .unwrap();
    assert_eq!(again, Recorded::Unchanged(id));
    assert_eq!(
        store.transcript_session(id).unwrap().unwrap().source_sha256,
        "sha-1"
    );
}

#[test]
fn a_detecting_put_runs_the_detectors_over_the_stored_digest_once() {
    let store = Store::open_in_memory().unwrap();
    let gate = gate(&store);
    let report = quiet_report(&gate);
    let session_id = clean(&gate, "s1");
    let empty = CleanText::default();
    let models = [clean(&gate, "model-a")];
    let digest = clean(&gate, "[{\"t\":0}]");
    let session = NewSession {
        client: "claude-code",
        session_id: &session_id,
        client_version: &empty,
        models: &models,
        project: &empty,
        origin: Origin::Disk,
        started_at: None,
        ended_at: None,
        source_path: "log.jsonl",
        source_sha256: "sha-1",
        byte_start: 0,
        byte_end: 512,
        turn_count: 1,
        report: &report,
        gate: &gate,
        retain: None,
        digest: &digest,
        append: false,
    };
    let (recorded, count) = store
        .transcript_session_put_detecting(&session, None, None, |whole| {
            assert_eq!(whole, "[{\"t\":0}]");
            vec![signal(&gate, "det-1")]
        })
        .unwrap();
    let id = recorded.id();
    assert_eq!(recorded, Recorded::New(id));
    assert_eq!(count, 1);
    assert_eq!(store.daydream_signals_of(id).unwrap().len(), 1);
    assert!(
        store
            .transcript_session(id)
            .unwrap()
            .unwrap()
            .daydreamed_at
            .is_some()
    );

    // The same bytes again: nothing is pending, so nothing is detected.
    let (recorded, count) = store
        .transcript_session_put_detecting(&session, None, None, |_: &str| -> Vec<NewSignal> {
            unreachable!("nothing is pending")
        })
        .unwrap();
    assert_eq!(recorded, Recorded::Unchanged(id));
    assert_eq!(count, 0);
}

#[test]
fn an_older_report_id_keeps_its_row_under_a_new_handle() {
    let store = Store::open_in_memory().unwrap();
    let gate = gate(&store);
    let report = quiet_report(&gate);
    // The older import: the agent's report under its public hash id.
    let Recorded::New(legacy) = record(
        &store,
        &gate,
        "claude-code",
        "legacy-1",
        "sha-old",
        Origin::AgentReported,
        "",
        0,
        512,
        1,
        &report,
        "[]",
        false,
        &["m"],
    )
    .unwrap() else {
        panic!("a first read is new");
    };
    // The same report again, under the store-keyed handle.
    let handle = clean(&gate, "reported-abc123");
    let empty = CleanText::default();
    let models = [clean(&gate, "model-a")];
    let digest = clean(&gate, "[]");
    let session = NewSession {
        client: "claude-code",
        session_id: &handle,
        client_version: &empty,
        models: &models,
        project: &empty,
        origin: Origin::AgentReported,
        started_at: None,
        ended_at: None,
        source_path: "",
        source_sha256: "sha-new",
        byte_start: 0,
        byte_end: 512,
        turn_count: 1,
        report: &report,
        gate: &gate,
        retain: None,
        digest: &digest,
        append: false,
    };
    let (recorded, count) = store
        .transcript_session_put_detecting(&session, None, Some(("legacy-1", "sha-old")), |_| {
            vec![signal(&gate, "k1")]
        })
        .unwrap();
    assert_eq!(recorded, Recorded::Updated(legacy));
    assert_eq!(count, 1);
    // The row keeps the id it was recorded under; the handle is only an alias.
    assert!(
        store
            .transcript_session_lookup("claude-code", "reported-abc123")
            .unwrap()
            .is_none()
    );
    let row = store
        .transcript_session_lookup("claude-code", "legacy-1")
        .unwrap()
        .unwrap();
    assert_eq!(row.id, legacy);
    assert_eq!(row.source_sha256, "sha-new");
    assert_eq!(store.daydream_signals_of(legacy).unwrap().len(), 1);
}

#[test]
fn a_legacy_id_the_gate_would_change_is_refused() {
    let store = Store::open_in_memory().unwrap();
    let gate = gate(&store);
    let report = quiet_report(&gate);
    let Recorded::New(_) = record(
        &store,
        &gate,
        "claude-code",
        "legacy-1",
        "sha-old",
        Origin::AgentReported,
        "",
        0,
        512,
        1,
        &report,
        "[]",
        false,
        &["m"],
    )
    .unwrap() else {
        panic!("a first read is new");
    };
    // A gate that no longer accepts that id verbatim.
    let strict = Scrubber::builder()
        .without_builtin()
        .rules_toml("legacy", "[[rules]]\nid = 'legacy'\nregex = 'legacy'\n")
        .build()
        .unwrap();
    let handle = clean(&strict, "reported-xyz");
    let empty = CleanText::default();
    let models = [clean(&strict, "model-a")];
    let digest = clean(&strict, "[]");
    let session = NewSession {
        client: "claude-code",
        session_id: &handle,
        client_version: &empty,
        models: &models,
        project: &empty,
        origin: Origin::AgentReported,
        started_at: None,
        ended_at: None,
        source_path: "",
        source_sha256: "sha-new",
        byte_start: 0,
        byte_end: 512,
        turn_count: 1,
        report: &report,
        gate: &strict,
        retain: None,
        digest: &digest,
        append: false,
    };
    let err = store
        .transcript_session_put_detecting(&session, None, Some(("legacy-1", "sha-old")), |_| vec![])
        .unwrap_err();
    assert!(
        matches!(&err, StoreError::InvalidField(m) if m.contains("no longer accepted")),
        "{err}"
    );
}

#[test]
fn pending_signals_are_put_once_for_a_pending_session() {
    let store = Store::open_in_memory().unwrap();
    let gate = gate(&store);
    let id = put(&store, &gate, "s1", "sha-a", None).id();
    let n = store
        .daydream_pending_signals(id, |digest| {
            assert_eq!(digest, "[]");
            vec![signal(&gate, "p1"), signal(&gate, "p2")]
        })
        .unwrap();
    assert_eq!(n, Some(2));
    assert_eq!(store.daydream_signal_count().unwrap(), 2);
    assert!(
        store
            .transcript_session(id)
            .unwrap()
            .unwrap()
            .daydreamed_at
            .is_some()
    );
    // No longer pending: another writer has dealt with it.
    assert_eq!(
        store.daydream_pending_signals(id, |_| vec![]).unwrap(),
        None
    );
    // A quarantined session never becomes pending.
    let report = Report {
        quarantined: true,
        ..Report::default()
    };
    let Recorded::New(held) = record(
        &store,
        &gate,
        "claude-code",
        "q1",
        "sha-q",
        Origin::Disk,
        "q.jsonl",
        0,
        10,
        1,
        &report,
        "[]",
        false,
        &["m"],
    )
    .unwrap() else {
        panic!("a first read is new");
    };
    assert_eq!(
        store
            .daydream_pending_signals(held, |_| vec![signal(&gate, "x")])
            .unwrap(),
        None
    );
    assert_eq!(store.daydream_signal_count().unwrap(), 2);
    // Nor does a session that isn't there.
    assert_eq!(
        store
            .daydream_pending_signals(held + 100, |_| vec![])
            .unwrap(),
        None
    );
}

#[test]
fn references_that_name_nothing_are_skipped_when_forgetting() {
    let store = Store::open_in_memory().unwrap();
    let gate = gate(&store);
    let id = put(&store, &gate, "s1", "sha-a", None).id();
    store
        .daydream_signals_put(id, &[signal(&gate, "k1")])
        .unwrap();
    let remember = |key: &str, extra: &[(&str, &str)]| {
        let mut fields: Fields = [("origin".to_owned(), "daydream".to_owned())]
            .into_iter()
            .collect();
        for (k, v) in extra {
            fields.insert((*k).to_owned(), (*v).to_owned());
        }
        store.upsert(key, &fields, None).unwrap();
    };
    // References that aren't JSON at all.
    remember("mem:episodic:bad-json", &[("source_refs", "not json")]);
    // A turn that isn't a turn number.
    remember(
        "mem:episodic:no-turn",
        &[(
            "source_refs",
            r#"[{"client":"claude-code","session":"s1","turn":-1}]"#,
        )],
    );
    // A reference with neither detector nor key, and no key to fall back on.
    remember(
        "mem:episodic:no-key",
        &[(
            "source_refs",
            r#"[{"client":"claude-code","session":"s1","turn":0}]"#,
        )],
    );
    // A key with no detector in it.
    remember(
        "mem:episodic:no-colon",
        &[
            ("signal_key", "nocolon"),
            (
                "source_refs",
                r#"[{"client":"claude-code","session":"s1","turn":0}]"#,
            ),
        ],
    );
    // A reference naming a detector but no key.
    remember(
        "mem:episodic:detector-only",
        &[(
            "source_refs",
            r#"[{"client":"claude-code","session":"s1","turn":0,"detector":"tool_error"}]"#,
        )],
    );
    let keys: Vec<String> = ["bad-json", "no-turn", "no-key", "no-colon", "detector-only"]
        .iter()
        .map(|k| format!("mem:episodic:{k}"))
        .collect();
    assert_eq!(store.delete_many(&keys).unwrap(), 5);
    let signals = store.daydream_signals_of(id).unwrap();
    assert_eq!(signals.len(), 1, "nothing matched, so nothing was scrubbed");
    assert!(!gate.scan(&signals[0].excerpt).0.is_empty());
}

#[test]
fn a_restore_skips_rows_that_arent_what_they_say() {
    let store = Store::open_in_memory().unwrap();
    let gate = gate(&store);
    // The salt this store hashes fingerprints with.
    store
        .scrub_fingerprint_add("seed", "plain-lowercase-words")
        .unwrap();
    let salt = store.dump_daydream().unwrap().unwrap()["scrub_fingerprints"]["salt"]
        .as_str()
        .unwrap()
        .to_owned();
    let section = json!({
        "scrub_rules": [
            {"kind": "magic", "rule": "x", "body": "y"},
        ],
        "scrub_fingerprints": {"salt": salt, "items": [
            {"label": "odd", "len": 40, "hash": "abc"},
            {"label": "short", "len": 3,
             "hash": "0011223344556677889900aabbccddeeff0011223344556677889900aabbccddeeff"},
        ]},
        "sessions": [
            {"client": "codex", "session_id": "s0", "origin": "carrier-pigeon"},
            {"client": "codex", "session_id": "s1", "origin": "disk",
             "signals": [
                 {"detector": "", "signal_key": "k"},
                 {"detector": "d", "signal_key": ""},
             ]},
        ],
    });
    let report = store.restore_daydream(&section, &gate, None).unwrap();
    assert_eq!(report.skipped_invalid, 6);
    assert_eq!(report.scrub_rules, 0);
    assert_eq!(report.fingerprints, 0);
    assert_eq!(report.sessions, 1);
    assert_eq!(report.signals, 0);
    assert!(store.scrub_rules().unwrap().is_empty());
    assert_eq!(
        store.scrub_fingerprints().unwrap().len(),
        1,
        "only the seed came in"
    );
    assert_eq!(store.daydream_signal_count().unwrap(), 0);
}

#[test]
fn an_unlabelled_rule_file_is_named_after_its_row_in_the_gate() {
    let store = Store::open_in_memory().unwrap();
    store
        .scrub_rule_add(
            ScrubRuleKind::Rules,
            "",
            "[[rules]]\nid = 'zzq'\nregex = 'zzq-[0-9]+'\n",
        )
        .unwrap();
    let built = store.gate_builder().unwrap().build().unwrap();
    let (out, report) = built.scan(&RawText::from("run zzq-123 now"));
    assert!(out.as_str().starts_with("run [redacted:zzq#"), "{out}");
    assert_eq!(report.counts.get("zzq"), Some(&1));
}

#[test]
fn an_append_truncates_findings_once_the_report_is_full() {
    let store = Store::open_in_memory().unwrap();
    let gate = gate(&store);
    let full = Report {
        findings: (0..omnimem_scrub::MAX_FINDINGS as u64)
            .map(|i| Finding {
                rule: "r".to_owned(),
                segment: i,
                offset: 0,
            })
            .collect(),
        ..Report::default()
    };
    let Recorded::New(id) = record(
        &store,
        &gate,
        "codex",
        "log",
        "sha-1",
        Origin::Disk,
        "log.jsonl",
        0,
        512,
        1,
        &full,
        "[]",
        false,
        &["m"],
    )
    .unwrap() else {
        panic!("a first read is new");
    };
    let one_more = Report {
        findings: vec![Finding {
            rule: "r".to_owned(),
            segment: 0,
            offset: 0,
        }],
        ..Report::default()
    };
    let more = record(
        &store,
        &gate,
        "codex",
        "log",
        "sha-2",
        Origin::Disk,
        "log.jsonl",
        512,
        1024,
        1,
        &one_more,
        "[]",
        true,
        &["m"],
    )
    .unwrap();
    assert_eq!(more, Recorded::Appended(id));
    let row = store.transcript_session(id).unwrap().unwrap();
    assert_eq!(row.findings["findings_truncated"], json!(true));
    assert_eq!(
        row.findings["findings"].as_array().unwrap().len(),
        omnimem_scrub::MAX_FINDINGS
    );
}

/// Record a session the gate holds: one private key block is enough for a
/// gate told to hold at one. It has no project and no times of its own.
fn put_held(store: &Store, session_id: &str, sha: &str) -> i64 {
    let gate = Scrubber::builder()
        .placeholder_key([1; 32])
        .quarantine_blocks(1)
        .build()
        .unwrap();
    let mut scan = gate.session();
    scan.scan(&RawText::from(concat!(
        "-----BEGIN PRIVATE",
        " KEY-----\nMIIE\n-----END PRIVATE KEY-----"
    )));
    let report = scan.finish();
    assert!(report.quarantined);
    let empty = CleanText::default();
    store
        .transcript_session_put(&NewSession {
            client: "cursor",
            session_id: &clean(&gate, session_id),
            client_version: &empty,
            models: &[],
            project: &empty,
            origin: Origin::Upload,
            started_at: None,
            ended_at: None,
            source_path: "upload.jsonl",
            source_sha256: sha,
            byte_start: 0,
            byte_end: 64,
            turn_count: 1,
            report: &report,
            gate: &gate,
            retain: None,
            digest: &CleanText::from_static("[]"),
            append: false,
        })
        .unwrap()
        .id()
}

/// What the panel's charts are drawn from: sessions and signals counted by
/// client, project, detector, error class and week, with a held session's
/// signals left out, as the reinforcement gate leaves them out.
#[test]
fn tallies_count_what_was_read_and_leave_a_held_sessions_signals_out() {
    let store = Store::open_in_memory().unwrap();
    let gate = gate(&store);
    // `put` starts every session at 10 seconds, so the chart's first week
    // starts at zero and they all fall in it.
    let first = put(&store, &gate, "s-1", "a", None).id();
    let second = put(&store, &gate, "s-2", "b", None).id();
    put(&store, &gate, "s-3", "c", None);
    store
        .daydream_signals_put(
            first,
            &[signal(&gate, "tool_error:x"), signal(&gate, "tool_error:y")],
        )
        .unwrap();
    let mut recovered = signal(&gate, "recovery:x");
    recovered.detector = "recovery";
    store.daydream_signals_put(second, &[recovered]).unwrap();

    let tallies = store.daydream_tallies(0.0, 3).unwrap();
    assert_eq!((tallies.sessions, tallies.held), (3, 0));
    assert_eq!((tallies.signals, tallies.sessions_with_signals), (3, 2));
    assert_eq!(tallies.weekly, vec![(3, 3), (0, 0), (0, 0)]);
    let by = |rows: &[omnimem_store::Tally]| -> Vec<(String, usize, usize)> {
        rows.iter()
            .map(|t| (t.name.clone(), t.sessions, t.signals))
            .collect()
    };
    assert_eq!(by(&tallies.by_client), [("claude-code".to_owned(), 3, 3)]);
    assert_eq!(by(&tallies.by_project), [("omnimem".to_owned(), 3, 3)]);
    // Most signals first, and only failed calls are counted by why they failed.
    assert_eq!(
        by(&tallies.by_detector),
        [
            ("tool_error".to_owned(), 1, 2),
            ("recovery".to_owned(), 1, 1)
        ]
    );
    assert_eq!(by(&tallies.by_error_class), [("http_4xx".to_owned(), 1, 2)]);
    assert!(tallies.last_read.is_some());

    // A week that starts after them has none of them; no weeks is no columns.
    assert_eq!(
        store.daydream_tallies(1_000_000.0, 2).unwrap().weekly,
        vec![(0, 0), (0, 0)]
    );
    assert!(store.daydream_tallies(0.0, 0).unwrap().weekly.is_empty());

    // Held, a session is counted as read, and what was found in it isn't.
    let held = put_held(&store, "q-1", "sha-q");
    store
        .daydream_signals_put(held, &[signal(&gate, "tool_error:z")])
        .unwrap();
    let tallies = store.daydream_tallies(0.0, 3).unwrap();
    assert_eq!((tallies.sessions, tallies.held), (4, 1));
    assert_eq!((tallies.signals, tallies.sessions_with_signals), (3, 2));
    assert_eq!(
        by(&tallies.by_client),
        [
            ("claude-code".to_owned(), 3, 3),
            ("cursor".to_owned(), 1, 0)
        ]
    );
    // It has no project: an empty name, which the panel shows as "No project".
    assert_eq!(
        tallies.by_project[1],
        omnimem_store::Tally {
            name: String::new(),
            sessions: 1,
            signals: 0
        }
    );
    assert_eq!(by(&tallies.by_error_class), [("http_4xx".to_owned(), 1, 2)]);
}

/// The Sessions list: every condition asked for must hold, the count is of
/// everything that matches, and a page is a slice of it.
#[test]
fn sessions_are_listed_by_client_project_what_was_found_and_what_is_held() {
    use omnimem_store::SessionFilter;
    let store = Store::open_in_memory().unwrap();
    let gate = gate(&store);
    let first = put(&store, &gate, "s-1", "a", None).id();
    put(&store, &gate, "s-2", "b", None);
    let held = put_held(&store, "q-1", "sha-q");
    store
        .daydream_signals_put(first, &[signal(&gate, "tool_error:x")])
        .unwrap();

    let ids = |filter: &SessionFilter| -> Vec<i64> {
        store
            .transcript_sessions_matching(filter, 10, 0)
            .unwrap()
            .0
            .iter()
            .map(|s| s.id)
            .collect()
    };
    let all = SessionFilter::default();
    // Newest first by when it took place: the held one has no time of its
    // own, so it is placed by when it was read, which is now.
    assert_eq!(ids(&all).len(), 3);
    assert_eq!(ids(&all)[0], held);
    let with = |change: fn(&mut SessionFilter)| {
        let mut filter = SessionFilter::default();
        change(&mut filter);
        filter
    };
    assert_eq!(ids(&with(|f| f.with_signals = true)), [first]);
    assert_eq!(ids(&with(|f| f.held = true)), [held]);
    assert_eq!(ids(&with(|f| f.client = Some("cursor".into()))), [held]);
    assert_eq!(
        ids(&with(|f| {
            f.client = Some("claude-code".into());
            f.project = Some("omnimem".into());
        }))
        .len(),
        2
    );
    // An empty project name is the sessions with none.
    assert_eq!(ids(&with(|f| f.project = Some(String::new()))), [held]);
    assert!(ids(&with(|f| f.client = Some("codex".into()))).is_empty());
    assert!(
        ids(&with(|f| {
            f.held = true;
            f.with_signals = true;
        }))
        .is_empty()
    );
    // A value with a quote in it is a value, not SQL.
    assert!(ids(&with(|f| f.client = Some("x' OR '1'='1".into()))).is_empty());

    // A page is a slice, and the count is of everything that matches.
    let (page, total) = store.transcript_sessions_matching(&all, 2, 2).unwrap();
    assert_eq!((page.len(), total), (1, 3));
    let (none, total) = store.transcript_sessions_matching(&all, 2, 10).unwrap();
    assert!(none.is_empty());
    assert_eq!(total, 3);
}
