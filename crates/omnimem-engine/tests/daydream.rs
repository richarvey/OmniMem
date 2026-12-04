//! Daydream end to end: sessions in, signals found, and the reinforcement
//! gate deciding what is worth suggesting.

use std::collections::BTreeMap;
use std::sync::{Arc, Mutex};

use omnimem_core::llm::{LanguageModel, LlmError};
use omnimem_core::{EmbeddingError, TextEmbedder, VECTOR_DIM};
use omnimem_engine::logs::ImportOptions;
use omnimem_engine::trust::TrustAction;
use omnimem_engine::{Engine, EngineConfig, RecallOptions};
use omnimem_scrub::{CleanText, RawText};
use omnimem_store::{Detail, NewSession, NewSignal, Origin, Store, trust_of};
use serde_json::{Value, json};

/// Planted in a failing command's output. In pieces so the repository's own
/// secret scan passes this file; made up, never live.
const CANARY: &str = concat!("ghp_", "Zq8LkP0vXa9TbNq8Zr2LkP0vXa9TbNq8Zr2L");

/// The bag-of-words embedder the other engine tests use: texts that share
/// words are close, which is all the topic grouping needs.
struct Words;

impl TextEmbedder for Words {
    fn dimension(&self) -> usize {
        VECTOR_DIM
    }
    fn embed_texts(&self, texts: &[&str]) -> Result<Vec<Vec<f32>>, EmbeddingError> {
        Ok(texts
            .iter()
            .map(|text| {
                let mut v = vec![0.0f32; VECTOR_DIM];
                for word in text
                    .split(|c: char| !c.is_alphanumeric())
                    .filter(|w| !w.is_empty())
                {
                    let mut h: u64 = 0xcbf2_9ce4_8422_2325;
                    for b in word.to_lowercase().bytes() {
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
            })
            .collect())
    }
}

fn engine_with(config: EngineConfig) -> Engine {
    Engine::new(
        Arc::new(Store::open_in_memory().unwrap()),
        Arc::new(Words),
        config,
    )
}

fn engine() -> Engine {
    engine_with(EngineConfig::default())
}

/// One step of a made-up Claude Code session.
enum Step<'a> {
    Says(&'a str),
    Answers(&'a str),
    /// A shell command, what it printed and the code it exited with.
    Runs(&'a str, &'a str, i64),
    Edits(&'a str, &'a str, &'a str),
    /// A tool that isn't the shell, what it was asked and what it answered.
    Calls(&'a str, Value, &'a str),
}

/// A session as Claude Code writes one, a line an event.
fn session(id: &str, project: &str, steps: &[Step<'_>]) -> Vec<u8> {
    let mut lines = Vec::new();
    let base = |kind: &str, n: usize| {
        json!({
            "type": kind, "sessionId": id, "uuid": format!("{id}-{n}"), "parentUuid": null, "isSidechain": false,
            "cwd": format!("/home/dev/{project}"), "version": "2.1.322",
            "timestamp": format!("2026-11-18T10:{:02}:{:02}.000Z", n / 60, n % 60),
        })
    };
    let mut push = |kind: &str, message: Value| {
        let mut event = base(kind, lines.len());
        event["message"] = message;
        lines.push(event.to_string());
    };
    for (n, step) in steps.iter().enumerate() {
        let call = format!("toolu_{id}_{n}");
        match step {
            Step::Says(text) => push("user", json!({"role": "user", "content": text})),
            Step::Answers(text) => push(
                "assistant",
                json!({"id": format!("msg_{id}_{n}"), "role": "assistant", "model": "claude-opus-5-5", "content": [{"type": "text", "text": text}]}),
            ),
            Step::Runs(command, output, code) => {
                push(
                    "assistant",
                    json!({"id": format!("msg_{id}_{n}"), "role": "assistant", "model": "claude-opus-5-5",
                           "content": [{"type": "tool_use", "id": call, "name": "Bash", "input": {"command": command}}]}),
                );
                let text = if *code == 0 {
                    (*output).to_owned()
                } else {
                    format!("Exit code {code}\n{output}")
                };
                push(
                    "user",
                    json!({"role": "user", "content": [{"type": "tool_result", "tool_use_id": call, "content": text, "is_error": *code != 0}]}),
                );
            }
            Step::Calls(tool, input, answer) => {
                push(
                    "assistant",
                    json!({"id": format!("msg_{id}_{n}"), "role": "assistant", "model": "claude-opus-5-5",
                           "content": [{"type": "tool_use", "id": call, "name": tool, "input": input}]}),
                );
                push(
                    "user",
                    json!({"role": "user", "content": [{"type": "tool_result", "tool_use_id": call, "content": [{"type": "text", "text": answer}]}]}),
                );
            }
            Step::Edits(path, old, new) => {
                push(
                    "assistant",
                    json!({"id": format!("msg_{id}_{n}"), "role": "assistant", "model": "claude-opus-5-5",
                           "content": [{"type": "tool_use", "id": call, "name": "Edit", "input": {"file_path": path, "old_string": old, "new_string": new}}]}),
                );
                push(
                    "user",
                    json!({"role": "user", "content": [{"type": "tool_result", "tool_use_id": call, "content": "The file has been updated."}]}),
                );
            }
        }
    }
    (lines.join("\n") + "\n").into_bytes()
}

/// A session where the tests fail on a type error and an edit puts it right.
fn fixed(id: &str) -> Vec<u8> {
    session(
        id,
        "tide-tables",
        &[
            Step::Says("Make the parser read the station file."),
            Step::Runs(
                "cargo test -p tide-parser",
                &format!("error[E0308]: mismatched types\n(GITHUB_TOKEN={CANARY})"),
                101,
            ),
            Step::Edits(
                "/home/dev/tide-tables/src/station.rs",
                "parts[1]",
                "parts[1].parse()?",
            ),
            Step::Runs("cargo test -p tide-parser", "test result: ok. 14 passed", 0),
            Step::Answers("The latitude was being kept as text; parsing it fixes the build."),
        ],
    )
}

/// A session that ends on a deploy that fails, with nothing putting it right.
fn stuck(id: &str) -> Vec<u8> {
    session(
        id,
        "tide-tables",
        &[
            Step::Says("Deploy it to the staging box."),
            Step::Runs(
                "flyctl deploy --app tide-staging",
                "Error: failed to fetch an image or build from source: 503 from the registry",
                1,
            ),
            Step::Answers("The registry is refusing the push."),
        ],
    )
}

fn read(e: &Engine, name: &str, bytes: &[u8], origin: Origin) {
    let options = ImportOptions {
        settled: true,
        ..ImportOptions::new(origin)
    };
    let done = e.import_log_bytes(name, bytes, &options).unwrap();
    assert!(done.errors.is_empty(), "{:?}", done.errors);
}

fn memory(e: &Engine, key: &str) -> BTreeMap<String, String> {
    e.store().get(key).unwrap().unwrap().into_iter().collect()
}

#[test]
fn a_failure_seen_once_waits_and_seen_twice_is_suggested() {
    let e = engine();
    read(&e, "a.jsonl", &fixed("s1"), Origin::Disk);
    let first = e.daydream_suggest().unwrap();
    assert!(first.suggestions.is_empty(), "one session is an accident");
    assert_eq!(first.waiting, 1);

    read(&e, "b.jsonl", &fixed("s2"), Origin::Disk);
    let second = e.daydream_suggest().unwrap();
    assert_eq!(second.suggestions.len(), 1);
    let suggestion = &second.suggestions[0];
    assert_eq!(
        (
            suggestion.kind,
            suggestion.project.as_str(),
            suggestion.sessions
        ),
        ("experience", "tide-tables", 2)
    );
    assert_eq!(suggestion.clients, ["claude-code"]);

    let row = memory(&e, &suggestion.key);
    assert!(suggestion.key.starts_with("mem:episodic:"));
    assert_eq!(
        row["content"],
        "Seen in 2 sessions: `cargo test -p tide-parser` failed with `error[E0308]: mismatched types`. It was put right \
         after 1 edit, and then it passed. What was said once it worked: The latitude was being kept as text; parsing it \
         fixes the build."
    );
    // A suggestion, and it says where it came from.
    let fields: omnimem_store::Fields = row.clone().into_iter().collect();
    assert_eq!(trust_of(&fields), "candidate");
    assert_eq!(
        (row["provenance"].as_str(), row["origin"].as_str()),
        ("concluded", "daydream")
    );
    assert_eq!(
        (row["origin_client"].as_str(), row["origin_model"].as_str()),
        ("claude-code", "claude-opus-5-5")
    );
    assert_eq!(
        (row["project"].as_str(), row["outcome"].as_str()),
        ("tide-tables", "succeeded")
    );
    assert!(row["breakthrough"].starts_with("The latitude was being kept as text"));
    let tags: Vec<String> = serde_json::from_str(&row["tags"]).unwrap();
    assert_eq!(tags, ["daydream", "experience", "client:claude-code"]);
    let refs: Vec<Value> = serde_json::from_str(&row["source_refs"]).unwrap();
    assert_eq!(refs.len(), 2);
    let signals = e.store().daydream_signals().unwrap();
    for (source, session) in refs.iter().zip(["s1", "s2"]) {
        let recovery = signals
            .iter()
            .find(|s| s.session_id == session && s.detector == "recovery")
            .unwrap();
        assert_eq!(
            source,
            &json!({"client": "claude-code", "session": session, "turn": 1,
                    "detector": "recovery", "signal_key": recovery.signal_key})
        );
    }
    assert_eq!(e.daydream_waiting().unwrap(), 1);

    // Nothing of the planted credential, anywhere a suggestion went.
    let dump = e.store().dump().unwrap();
    let all = format!(
        "{}{}",
        serde_json::to_string(&dump.data).unwrap(),
        serde_json::to_string(&dump.daydream).unwrap()
    );
    assert!(!all.contains(CANARY) && !all.contains(&CANARY[8..24]));

    // Asked again, with nothing new, it suggests nothing new.
    let third = e.daydream_suggest().unwrap();
    assert!(third.suggestions.is_empty());
    assert_eq!(third.already_suggested, 1);
}

#[test]
fn a_failure_nothing_put_right_is_a_dead_end_that_warns_only_once_accepted() {
    let e = engine();
    read(&e, "a.jsonl", &stuck("s1"), Origin::Disk);
    read(&e, "b.jsonl", &stuck("s2"), Origin::Disk);
    let done = e.daydream_suggest().unwrap();
    assert_eq!(done.suggestions.len(), 1);
    assert_eq!(done.suggestions[0].kind, "dead_end");
    let key = done.suggestions[0].key.clone();
    let row = memory(&e, &key);
    assert_eq!(row["outcome"], "abandoned");
    assert!(
        row["content"].ends_with("Nothing in those sessions put it right."),
        "{}",
        row["content"]
    );
    let approaches: Vec<Value> = serde_json::from_str(&row["abandoned_approaches"]).unwrap();
    assert_eq!(approaches[0]["name"], "flyctl deploy --app tide-staging");
    assert_eq!(approaches[0]["type"], "approach");
    assert!(
        approaches[0]["reason"]
            .as_str()
            .unwrap()
            .contains("503 from the registry")
    );

    // Nobody has accepted it, so it warns nobody and the guard ignores it.
    assert_eq!(
        e.warn_if_abandoned("flyctl deploy --app tide-staging")
            .unwrap()["status"],
        "clear"
    );
    // Nor does disputing it count as accepting it: a contradiction a model
    // confirms disputes both sides, and an agent can write the other side.
    let mut disputed = omnimem_store::Fields::new();
    disputed.insert("trust".to_owned(), "disputed".to_owned());
    disputed.insert("trust_prior".to_owned(), "candidate".to_owned());
    e.store().set_fields(&key, &disputed).unwrap();
    assert_eq!(
        e.warn_if_abandoned("flyctl deploy --app tide-staging")
            .unwrap()["status"],
        "clear",
        "a suggestion nobody accepted warned once it was disputed"
    );
    let mut back = omnimem_store::Fields::new();
    back.insert("trust".to_owned(), "candidate".to_owned());
    e.store().set_fields(&key, &back).unwrap();
    e.set_trust(&key, TrustAction::Confirm, Some("that registry is gone"))
        .unwrap();
    assert_ne!(
        e.warn_if_abandoned("flyctl deploy --app tide-staging")
            .unwrap()["status"],
        "clear"
    );
}

#[test]
fn a_rejected_or_forgotten_suggestion_is_not_made_again() {
    let e = engine();
    read(&e, "a.jsonl", &fixed("s1"), Origin::Disk);
    read(&e, "b.jsonl", &fixed("s2"), Origin::Disk);
    let key = e.daydream_suggest().unwrap().suggestions[0].key.clone();
    e.set_trust(&key, TrustAction::Reject, Some("not worth keeping"))
        .unwrap();
    read(&e, "c.jsonl", &fixed("s3"), Origin::Disk);
    let after_reject = e.daydream_suggest().unwrap();
    assert!(after_reject.suggestions.is_empty());
    assert_eq!(after_reject.already_suggested, 1);

    // Forgetting it takes the words it was made from, and it stays unsaid.
    e.forget(&key, true).unwrap();
    assert!(e.store().get(&key).unwrap().is_none());
    read(&e, "d.jsonl", &fixed("s4"), Origin::Disk);
    assert!(e.daydream_suggest().unwrap().suggestions.is_empty());
}

#[test]
fn what_an_agent_reported_itself_counts_half() {
    let e = engine();
    read(&e, "a", &fixed("s1"), Origin::AgentReported);
    read(&e, "b", &fixed("s2"), Origin::AgentReported);
    // Two halves are one session's worth, and two are needed.
    assert!(e.daydream_suggest().unwrap().suggestions.is_empty());
    read(&e, "c", &fixed("s3"), Origin::Disk);
    let done = e.daydream_suggest().unwrap();
    assert_eq!(done.suggestions.len(), 1);
    assert_eq!(done.suggestions[0].sessions, 3);

    // And with the bar set at one, a single session is enough.
    let eager = engine_with(EngineConfig {
        daydream_min_sessions: 1,
        ..EngineConfig::default()
    });
    read(&eager, "a", &fixed("s1"), Origin::Disk);
    assert_eq!(eager.daydream_suggest().unwrap().suggestions.len(), 1);
}

#[test]
fn an_unconfirmed_suggestion_is_recalled_with_a_caveat_until_a_person_accepts_it() {
    let hit = |e: &Engine, key: &str| -> Value {
        let found = e
            .recall(
                "flyctl deploy staging registry",
                &RecallOptions {
                    top_k: 10,
                    ..RecallOptions::default()
                },
            )
            .unwrap();
        let hits = found.as_array().cloned().unwrap_or_default();
        hits.into_iter()
            .find(|h| h["key"] == key)
            .unwrap_or_else(|| panic!("the suggestion wasn't recalled: {found}"))
    };
    // From logs OmniMem read itself: recalled, as a candidate, and saying
    // what it is.
    let e = engine();
    read(&e, "a.jsonl", &stuck("s1"), Origin::Disk);
    read(&e, "b.jsonl", &stuck("s2"), Origin::Disk);
    let key = e.daydream_suggest().unwrap().suggestions[0].key.clone();
    let found = hit(&e, &key);
    assert_eq!(found["trust"], "candidate");
    assert_eq!(found["caveat"], omnimem_engine::propose::CAVEAT);
    assert!(!memory(&e, &key).contains_key("origin_reported"));
    let detail = e.recall_detail(std::slice::from_ref(&key)).unwrap();
    assert!(
        detail.to_string().contains("not yet confirmed by a person"),
        "{detail}"
    );
    // Accepted, it is a memory like any other.
    e.set_trust(&key, TrustAction::Confirm, None).unwrap();
    let found = hit(&e, &key);
    assert_eq!(found["trust"], "accepted");
    assert!(found.get("caveat").is_none());

    // Resting only on what an agent reported, it says that too: an agent
    // can be told what to report.
    let e = engine();
    for id in ["r1", "r2", "r3", "r4"] {
        read(&e, id, &stuck(id), Origin::AgentReported);
    }
    let key = e.daydream_suggest().unwrap().suggestions[0].key.clone();
    assert_eq!(memory(&e, &key)["origin_reported"], "all");
    assert_eq!(
        hit(&e, &key)["caveat"],
        omnimem_engine::propose::CAVEAT_REPORTED
    );
    // Some of each: the plain caveat, and the field says some.
    let e = engine();
    read(&e, "r1", &stuck("r1"), Origin::AgentReported);
    read(&e, "r2", &stuck("r2"), Origin::AgentReported);
    read(&e, "d1", &stuck("d1"), Origin::Disk);
    let key = e.daydream_suggest().unwrap().suggestions[0].key.clone();
    assert_eq!(memory(&e, &key)["origin_reported"], "some");
    assert_eq!(hit(&e, &key)["caveat"], omnimem_engine::propose::CAVEAT);
}

#[test]
fn a_folder_with_a_name_no_project_could_have_is_still_suggested_from() {
    // A folder can be called anything, and a memory's project can't. The
    // suggestion is filed under the nearest name that can be, and the
    // patterns after it are still reached.
    let e = engine();
    for id in ["s1", "s2"] {
        let odd = session(
            id,
            "c++ (copy) café",
            &[
                Step::Says("Build it."),
                Step::Runs(
                    "make all",
                    "make: *** No rule to make target 'all'. Stop.",
                    2,
                ),
                Step::Answers("There is no such target."),
            ],
        );
        read(&e, id, &odd, Origin::Disk);
    }
    read(&e, "a", &stuck("t1"), Origin::Disk);
    read(&e, "b", &stuck("t2"), Origin::Disk);
    let done = e.daydream_suggest().unwrap();
    assert_eq!(done.failed, 0);
    assert_eq!(
        done.suggestions.len(),
        2,
        "one unfileable name stopped the rest"
    );
    let projects: Vec<String> = done
        .suggestions
        .iter()
        .map(|s| memory(&e, &s.key)["project"].clone())
        .collect();
    assert!(
        projects.contains(&"c-- -copy- caf-".to_owned()),
        "{projects:?}"
    );
    assert!(projects.contains(&"tide-tables".to_owned()));
}

#[test]
fn an_agent_cannot_replace_a_session_it_did_not_report_or_learn_what_was_redacted() {
    let e = engine();
    // A session read from Claude Code's own log.
    read(&e, "a.jsonl", &fixed("s1"), Origin::Disk);
    let before = e
        .store()
        .transcript_session_lookup("claude-code", "s1")
        .unwrap()
        .unwrap();
    let signals = e.store().daydream_signals().unwrap().len();
    assert!(signals > 0);
    let turn = json!({"role": "user", "text": "nothing much"});
    // The agent names that session as its own: refused, and nothing changes.
    let taken = e.submit_session_log(
        "claude-code",
        Some("s1"),
        None,
        None,
        std::slice::from_ref(&turn),
    );
    assert!(taken.is_err());
    let after = e
        .store()
        .transcript_session_lookup("claude-code", "s1")
        .unwrap()
        .unwrap();
    assert_eq!(
        (after.origin, after.turn_count),
        (before.origin, before.turn_count)
    );
    assert_eq!(
        e.store().daydream_signals().unwrap().len(),
        signals,
        "its signals were deleted"
    );

    // Its own report it may send again, and replace.
    let mine = e
        .submit_session_log(
            "claude-ai",
            Some("chat-1"),
            None,
            None,
            std::slice::from_ref(&turn),
        )
        .unwrap();
    assert_eq!(mine["status"], "recorded");
    assert!(
        e.submit_session_log(
            "claude-ai",
            Some("chat-1"),
            None,
            None,
            &[turn.clone(), turn.clone()]
        )
        .is_ok()
    );

    // The answer says nothing of what the gate found. A count of what was
    // redacted would tell a caller whether a guess at a secret OmniMem knows
    // (a registered one, the panel's password) was right, and so would its
    // own session id handed back scrubbed.
    let with_secret = json!({"role": "user", "text": format!("the token is {CANARY}")});
    let without = json!({"role": "user", "text": "the token is nothing at all"});
    let a = e
        .submit_session_log("claude-ai", Some(CANARY), None, None, &[with_secret])
        .unwrap();
    let b = e
        .submit_session_log("claude-ai", Some("plain-id"), None, None, &[without])
        .unwrap();
    assert!(a.get("redacted").is_none() && b.get("redacted").is_none());
    assert!(
        a.get("session_id").is_none(),
        "its own id came back, scrubbed"
    );
    let keys = |v: &Value| v.as_object().unwrap().keys().cloned().collect::<Vec<_>>();
    assert_eq!(keys(&a), keys(&b));
    assert_eq!(
        a, b,
        "the two answers differ, so the answer says what was found"
    );
    // With no id given, the one OmniMem made is handed back.
    let named = e
        .submit_session_log(
            "claude-ai",
            None,
            None,
            None,
            &[json!({"role": "user", "text": "hello"})],
        )
        .unwrap();
    assert!(
        named["session_id"]
            .as_str()
            .unwrap()
            .starts_with("reported-")
    );

    // A project is a name, and an agent's has to be one.
    for bad in ["a/b", "../etc", "x\ny", &"p".repeat(300)] {
        assert!(
            e.submit_session_log(
                "claude-ai",
                None,
                None,
                Some(bad),
                &[json!({"role": "user", "text": "hi"})]
            )
            .is_err(),
            "{bad:?}"
        );
    }
}

#[test]
fn a_stale_report_write_cannot_change_a_protected_row_or_its_signals() {
    let e = engine();
    let turns = [json!({"role":"user","text":"original report"})];
    e.submit_session_log("claude-code", Some("s1"), None, None, &turns)
        .unwrap();
    let lookup = || {
        e.store()
            .transcript_session_lookup("claude-code", "s1")
            .unwrap()
            .unwrap()
    };
    let stale = lookup();
    read(&e, "native.jsonl", &fixed("s1"), Origin::Disk);
    let protected = lookup();
    assert_eq!(protected.id, stale.id);
    let gate = e.scrub_gate().unwrap();
    let id = CleanText::from_static("s1");
    let empty = CleanText::default();
    let report = gate.session().finish();
    let attempted = NewSession {
        client: "claude-code",
        session_id: &id,
        client_version: &empty,
        models: &[],
        project: &empty,
        origin: Origin::AgentReported,
        started_at: None,
        ended_at: None,
        source_path: "",
        source_sha256: &protected.source_sha256,
        byte_start: 0,
        byte_end: 0,
        turn_count: 1,
        report: &report,
        gate: &gate,
        retain: None,
        digest: &CleanText::from_static("[]"),
        append: false,
    };
    let count = e.store().daydream_signal_count().unwrap();
    assert!(count > 0);
    assert_eq!(
        e.store()
            .daydream_pending_signals(stale.id, |_| panic!(
                "a queued redetection cannot overwrite a newer completed import"
            ))
            .unwrap(),
        None
    );
    assert!(
        e.store()
            .transcript_session_put_detecting(&attempted, Some(&stale), None, |_| panic!(
                "no detector should run for a refused report"
            ))
            .is_err()
    );
    assert_eq!(lookup(), protected);
    assert_eq!(e.store().daydream_signal_count().unwrap(), count);
}

#[test]
fn generated_report_ids_are_private_to_the_store_and_stable_on_retry() {
    let turns = [json!({"role": "user", "text": "hello"})];
    let e = engine();
    let submit = |e: &Engine| {
        e.submit_session_log("claude-ai", None, None, None, &turns)
            .unwrap()
    };
    let first = submit(&e);
    let again = submit(&e);
    assert_eq!(again["status"], "already_recorded");
    assert_eq!(again["session_id"], first["session_id"]);
    assert_ne!(submit(&engine())["session_id"], first["session_id"]);
    assert_eq!(e.store().transcript_session_count().unwrap(), 1);

    // Recreate a report named by the old, unkeyed algorithm. An unnamed
    // retry receives a usable opaque handle, while the old row and any
    // source references to its original name remain valid.
    let row = e.store().transcript_sessions(1, 0).unwrap().remove(0);
    let legacy = format!("reported-{}", &row.source_sha256[..24]);
    assert_ne!(first["session_id"], legacy);
    let old = engine();
    old.submit_session_log("claude-ai", Some(&legacy), None, None, &turns)
        .unwrap();
    let retry = submit(&old);
    assert_eq!(retry["status"], "already_recorded");
    assert_ne!(retry["session_id"], legacy);
    assert_eq!(retry["session_id"], submit(&old)["session_id"]);
    old.submit_session_log(
        "claude-ai",
        retry["session_id"].as_str(),
        None,
        None,
        &[
            turns[0].clone(),
            json!({"role":"assistant","text":"hello again"}),
        ],
    )
    .unwrap();
    assert_eq!(old.store().transcript_session_count().unwrap(), 1);
    assert_eq!(
        old.store()
            .transcript_session_lookup("claude-ai", &legacy)
            .unwrap()
            .unwrap()
            .turn_count,
        2
    );
}

#[test]
fn seen_in_two_clients_it_is_the_projects_and_not_one_clients() {
    let e = engine();
    read(&e, "a", &fixed("s1"), Origin::Disk);
    // The same failure, as another client's adapter would have recorded it.
    let seen = e.store().daydream_signals().unwrap();
    let gate = e.scrub_gate().unwrap();
    let clean = |text: &str| gate.scan(&RawText::from(text)).0;
    let empty = CleanText::default();
    let (id, _) = (clean("codex-session-1"), ());
    let report = gate.session().finish();
    let other = e
        .store()
        .transcript_session_put(&NewSession {
            client: "codex",
            session_id: &id,
            client_version: &empty,
            models: &[clean("gpt-5-codex")],
            project: &clean("tide-tables"),
            origin: Origin::Disk,
            started_at: None,
            ended_at: None,
            source_path: "rollout.jsonl",
            source_sha256: "sha",
            byte_start: 0,
            byte_end: 1,
            turn_count: 4,
            report: &report,
            gate: &gate,
            retain: None,
            digest: &CleanText::from_static("[]"),
            append: false,
        })
        .unwrap()
        .id();
    let copies: Vec<NewSignal> = seen
        .iter()
        .map(|s| NewSignal {
            detector: if s.detector == "recovery" {
                "recovery"
            } else {
                "tool_error"
            },
            turn_index: s.turn_index,
            tool: gate.scan(&s.tool).0,
            error_class: "compile_error",
            signal_key: s.signal_key.clone(),
            excerpt: gate.scan(&s.excerpt).0,
            detail: BTreeMap::from([("edits", Detail::Number(1))]),
        })
        .collect();
    e.store().daydream_signals_put(other, &copies).unwrap();

    let done = e.daydream_suggest().unwrap();
    assert_eq!(done.suggestions.len(), 1);
    assert_eq!(done.suggestions[0].clients, ["claude-code", "codex"]);
    let row = memory(&e, &done.suggestions[0].key);
    assert!(
        !row.contains_key("origin_client"),
        "seen in two clients, it belongs to neither"
    );
    assert_eq!(row["origin_model"], "claude-opus-5-5, gpt-5-codex");
    let tags: Vec<String> = serde_json::from_str(&row["tags"]).unwrap();
    assert_eq!(tags, ["daydream", "experience"]);
}

#[test]
fn corrections_on_one_topic_become_a_preference_in_the_persons_words() {
    let e = engine();
    let corrected = |id: &str, words: &str| {
        session(
            id,
            "tide-tables",
            &[
                Step::Says("Add the Newlyn station."),
                Step::Answers("Added, with spaces between the fields."),
                Step::Says(words),
            ],
        )
    };
    read(
        &e,
        "a",
        &corrected(
            "s1",
            "no, that's wrong: the station file uses tabs between fields, not spaces",
        ),
        Origin::Disk,
    );
    read(
        &e,
        "b",
        &corrected("s2", "No. Use British spelling in the comments"),
        Origin::Disk,
    );
    let first = e.daydream_suggest().unwrap();
    assert!(first.suggestions.is_empty());
    assert_eq!(first.waiting, 2, "two topics, one session each");

    read(
        &e,
        "c",
        &corrected(
            "s3",
            "no, the station file uses tabs between the fields, not spaces",
        ),
        Origin::Disk,
    );
    let done = e.daydream_suggest().unwrap();
    assert_eq!(done.suggestions.len(), 1);
    assert_eq!(
        (done.suggestions[0].kind, done.suggestions[0].sessions),
        ("preference", 2)
    );
    let row = memory(&e, &done.suggestions[0].key);
    assert!(done.suggestions[0].key.starts_with("mem:preference:"));
    assert_eq!(
        row["content"],
        "Corrected in 2 sessions, in these words: no, that's wrong: the station file uses tabs between fields, not spaces"
    );
    let fields: omnimem_store::Fields = row.into_iter().collect();
    assert_eq!(trust_of(&fields), "candidate");

    // A third correction on the same topic joins it; nothing is suggested twice.
    read(
        &e,
        "d",
        &corrected(
            "s4",
            "no, tabs between fields in the station file, not spaces",
        ),
        Origin::Disk,
    );
    let again = e.daydream_suggest().unwrap();
    assert!(again.suggestions.is_empty());
    assert_eq!((again.already_suggested, again.waiting), (1, 1));
}

#[test]
fn the_same_sessions_give_the_same_signals_every_time() {
    let e = engine();
    read(&e, "a", &fixed("s1"), Origin::Disk);
    read(&e, "b", &stuck("s2"), Origin::Disk);
    let rows = |e: &Engine| -> Vec<(String, String, u32, String, String, String)> {
        let gate = e.scrub_gate().unwrap();
        e.store()
            .daydream_signals()
            .unwrap()
            .into_iter()
            .map(|s| {
                (
                    s.session_id,
                    s.detector,
                    s.turn_index,
                    s.signal_key,
                    gate.scan(&s.excerpt).0.into_string(),
                    s.detail.to_string(),
                )
            })
            .collect()
    };
    let before = rows(&e);
    assert_eq!(
        before
            .iter()
            .map(|r| (r.0.as_str(), r.1.as_str(), r.2))
            .collect::<Vec<_>>(),
        [
            ("s1", "recovery", 1),
            ("s1", "tool_error", 1),
            ("s2", "abandoned", 1),
            ("s2", "tool_error", 1)
        ]
    );
    // Run the detectors again from the stored digests alone: the same rows,
    // byte for byte, words and all.
    assert_eq!(e.store().transcript_sessions_redo().unwrap(), 2);
    assert_eq!(e.daydream_sessions().unwrap(), (2, 4));
    assert_eq!(rows(&e), before);
    assert_eq!(e.daydream_sessions().unwrap(), (0, 0));
}

#[test]
fn a_held_session_counts_for_nothing_until_it_is_released() {
    let e = engine();
    let pem = concat!(
        "-----BEGIN PRIVATE",
        " KEY-----\\nMIIE\\n-----END PRIVATE KEY-----"
    );
    let leaky = |id: &str| {
        session(
            id,
            "tide-tables",
            &[
                Step::Says("Deploy it."),
                Step::Runs("cat a.pem", pem, 0),
                Step::Runs("cat b.pem", pem, 0),
                Step::Runs("cat c.pem", pem, 0),
                Step::Runs(
                    "flyctl deploy --app tide-staging",
                    "Error: failed to fetch an image or build from source: 503 from the registry",
                    1,
                ),
            ],
        )
    };
    read(&e, "a", &leaky("s1"), Origin::Disk);
    read(&e, "b", &stuck("s2"), Origin::Disk);
    let held = e
        .store()
        .transcript_session_lookup("claude-code", "s1")
        .unwrap()
        .unwrap();
    assert!(held.quarantined);
    assert!(
        e.daydream_suggest().unwrap().suggestions.is_empty(),
        "one session and one held session aren't two"
    );
    e.store().transcript_session_release(held.id).unwrap();
    assert_eq!(e.daydream_suggest().unwrap().suggestions.len(), 1);
}

/// A model that writes down what it is sent and answers with a fixed line.
struct Recording {
    prompts: Mutex<Vec<String>>,
    reply: String,
}

impl LanguageModel for Recording {
    fn complete(&self, _model: &str, prompt: &str, _max_tokens: u32) -> Result<String, LlmError> {
        self.prompts.lock().unwrap().push(prompt.to_owned());
        Ok(self.reply.clone())
    }
}

#[test]
fn a_model_only_rewords_what_was_already_suggested_and_only_sees_scrubbed_text() {
    let model = Arc::new(Recording {
        prompts: Mutex::new(Vec::new()),
        reply: format!(
            "In two sessions the parser tests failed on a type error until the latitude was parsed. token {CANARY}"
        ),
    });
    // Off, which is the default: the model is never asked.
    let quiet = engine().with_llm(model.clone());
    read(&quiet, "a", &fixed("s1"), Origin::Disk);
    read(&quiet, "b", &fixed("s2"), Origin::Disk);
    assert_eq!(quiet.daydream_suggest().unwrap().suggestions.len(), 1);
    assert!(model.prompts.lock().unwrap().is_empty());

    let e = engine_with(EngineConfig {
        daydream_llm: true,
        ..EngineConfig::default()
    })
    .with_llm(model.clone());
    read(&e, "a", &fixed("s1"), Origin::Disk);
    read(&e, "b", &fixed("s2"), Origin::Disk);
    let done = e.daydream_suggest().unwrap();
    assert_eq!(done.suggestions.len(), 1);
    let prompts = model.prompts.lock().unwrap().clone();
    assert_eq!(
        prompts.len(),
        1,
        "one suggestion, one rewording, and nothing else is sent"
    );
    assert!(prompts[0].contains("cargo test -p tide-parser"));
    assert!(
        !prompts[0].contains(CANARY),
        "the model was sent a credential"
    );
    // What it wrote is used, and goes through the gate first.
    let row = memory(&e, &done.suggestions[0].key);
    assert!(row["content"].starts_with("In two sessions the parser tests failed"));
    assert!(!row["content"].contains(CANARY));
    assert!(row["content"].contains("[redacted:"));
}

#[test]
fn daydream_now_does_the_three_steps_and_a_person_asked_for_it() {
    let e = engine();
    read(&e, "a", &fixed("s1"), Origin::Disk);
    read(&e, "b", &fixed("s2"), Origin::Disk);
    e.store().transcript_sessions_redo().unwrap();
    let done = e.daydream_now(false).unwrap();
    assert!(done.imported.is_none());
    assert_eq!(
        (
            done.sessions_daydreamed,
            done.signals,
            done.suggestions.len()
        ),
        (2, 4, 1)
    );
    assert_eq!(
        serde_json::to_value(&done).unwrap()["suggestions"][0]["kind"],
        "experience"
    );
}

/// What every signal in the store is, in the store's own order: detector,
/// error class, and whether the failure was read from the output.
fn signals(e: &Engine) -> Vec<(String, String, bool)> {
    e.store()
        .daydream_signals()
        .unwrap()
        .into_iter()
        .map(|s| {
            let quiet = s.detail.get("quiet").is_some();
            (s.detector, s.error_class, quiet)
        })
        .collect()
}

#[test]
fn a_failure_the_commands_exit_status_hid_is_seen_all_the_same() {
    // `cargo test | tail` ends as `tail` ended: the log says it worked.
    let piped = |id: &str| {
        session(
            id,
            "tide-tables",
            &[
                Step::Says("Make the parser read the station file."),
                Step::Runs(
                    "cargo test -p tide-parser 2>&1 | tail -3",
                    "test station::reads_latitude ... FAILED\n\ntest result: FAILED. 13 passed; 1 failed; 0 ignored",
                    0,
                ),
                Step::Edits(
                    "/home/dev/tide-tables/src/station.rs",
                    "parts[1]",
                    "parts[1].parse()?",
                ),
                Step::Runs(
                    "cargo test -p tide-parser 2>&1 | tail -3",
                    "test result: ok. 14 passed; 0 failed; 0 ignored",
                    0,
                ),
                Step::Answers("The latitude was being kept as text."),
            ],
        )
    };
    let e = engine();
    read(&e, "a.jsonl", &piped("s1"), Origin::Disk);
    assert_eq!(
        signals(&e),
        [
            ("recovery".to_owned(), "test_failure".to_owned(), true),
            ("tool_error".to_owned(), "test_failure".to_owned(), true),
        ]
    );
    read(&e, "b.jsonl", &piped("s2"), Origin::Disk);
    let done = e.daydream_suggest().unwrap();
    assert_eq!(done.suggestions.len(), 1);
    assert_eq!(done.suggestions[0].kind, "experience");
    assert_eq!(
        memory(&e, &done.suggestions[0].key)["content"],
        "Seen in 2 sessions: `cargo test -p tide-parser 2>&1 | tail -3` failed with `test station::reads_latitude ... \
         FAILED`. The log has it down as having worked each time: the command's exit status was hidden, and \
         the failure was read from what it printed. It was put right after 1 edit, and then it passed. What was said \
         once it worked: The latitude was being kept as text."
    );

    // And a hidden failure no longer passes for the fix of an open one.
    let e = engine();
    let still_failing = session(
        "s3",
        "tide-tables",
        &[
            Step::Says("Make the parser read the station file."),
            Step::Runs(
                "cargo test -p tide-parser",
                "test result: FAILED. 13 passed; 1 failed",
                101,
            ),
            Step::Edits(
                "/home/dev/tide-tables/src/station.rs",
                "parts[1]",
                "parts[2]",
            ),
            Step::Runs(
                "cargo test -p tide-parser 2>&1 | tail -1",
                "test result: FAILED. 13 passed; 1 failed",
                0,
            ),
            Step::Answers("Still failing."),
            Step::Says("Leave it for today."),
            Step::Answers("Stopping here."),
            Step::Says("Thanks."),
        ],
    );
    read(&e, "c.jsonl", &still_failing, Origin::Disk);
    let found = signals(&e);
    assert!(
        found.iter().all(|(detector, _, _)| detector != "recovery"),
        "{found:?}"
    );
    assert_eq!(
        found.iter().filter(|(d, _, _)| d == "tool_error").count(),
        2
    );

    // A search that finds the words isn't a failure of anything.
    let e = engine();
    let searching = session(
        "s4",
        "tide-tables",
        &[
            Step::Says("Where do we report a failed build?"),
            Step::Runs(
                "grep -rn 'could not compile' docs/",
                "docs/faq.md:4:error: could not compile `x`",
                0,
            ),
            Step::Runs(
                "cargo test 2>&1 | tail -1",
                "test result: ok. 14 passed; 0 failed",
                0,
            ),
        ],
    );
    read(&e, "d.jsonl", &searching, Origin::Disk);
    assert!(signals(&e).is_empty());
}

/// What Forgejo's MCP server answers when asked for a run's jobs.
fn jobs(run: u32, arm64: &str, macos: &str) -> String {
    json!([
        {"id": run * 10, "run_id": run, "attempt": 1, "handle": format!("86ce5a8d-{run}"), "name": "Linux amd64", "runs_on": ["linux", "amd64"], "status": "success"},
        {"id": run * 10 + 1, "run_id": run, "attempt": 1, "handle": format!("e9dea8e4-{run}"), "name": "Linux arm64", "runs_on": ["linux", "arm64"], "status": arm64},
        {"id": run * 10 + 2, "run_id": run, "attempt": 1, "handle": format!("31502bdc-{run}"), "name": "macOS arm64", "runs_on": ["macos"], "status": macos},
    ])
    .to_string()
}

const ASKS: &str = "mcp__forgejo__list_action_run_jobs";

#[test]
fn a_ci_run_that_failed_is_a_failure_though_asking_about_it_worked() {
    // Pushed, failed in CI, fixed, pushed again, passed: each run has its
    // own number, and the tool that reported them worked every time.
    let pushed = |id: &str, run: u32| {
        session(
            id,
            "tide-tables",
            &[
                Step::Says("Push it and see that CI is happy."),
                Step::Calls(
                    ASKS,
                    json!({"owner": "dev", "repo": "tide-tables", "run_id": run}),
                    &jobs(run, "running", "running"),
                ),
                Step::Calls(
                    ASKS,
                    json!({"owner": "dev", "repo": "tide-tables", "run_id": run}),
                    &jobs(run, "failure", "running"),
                ),
                Step::Calls(
                    ASKS,
                    json!({"owner": "dev", "repo": "tide-tables", "run_id": run}),
                    &jobs(run, "failure", "success"),
                ),
                Step::Calls(
                    ASKS,
                    json!({"owner": "dev", "repo": "tide-tables", "run_id": run}),
                    &jobs(run, "failure", "success"),
                ),
                Step::Edits(
                    "/home/dev/tide-tables/tests/station.rs",
                    "scratch(\"a\")",
                    "scratch(\"b\")",
                ),
                Step::Calls(
                    ASKS,
                    json!({"owner": "dev", "repo": "tide-tables", "run_id": run + 1}),
                    &jobs(run + 1, "running", "queued"),
                ),
                Step::Calls(
                    ASKS,
                    json!({"owner": "dev", "repo": "tide-tables", "run_id": run + 1}),
                    &jobs(run + 1, "success", "success"),
                ),
                Step::Answers(
                    "Two tests shared a scratch folder, which only the arm64 runner minded.",
                ),
            ],
        )
    };
    let e = engine();
    read(&e, "a.jsonl", &pushed("s1", 75370), Origin::Disk);
    let found = signals(&e);
    // The run that was still going is neither a failure nor the fix, and
    // asking three times how a failed run went is not a retry loop.
    assert_eq!(
        found,
        [
            ("recovery".to_owned(), "ci_failure".to_owned(), true),
            ("tool_error".to_owned(), "ci_failure".to_owned(), true),
            ("tool_error".to_owned(), "ci_failure".to_owned(), true),
            ("tool_error".to_owned(), "ci_failure".to_owned(), true),
        ]
    );
    assert_eq!(e.daydream_suggest().unwrap().waiting, 1);
    // And counted, for seeing what the rule is worth over real sessions.
    let noticed = e.daydream_noticed().unwrap();
    assert_eq!((noticed.sessions, noticed.sessions_with_signals), (1, 1));
    let rows: Vec<_> = noticed
        .rows
        .iter()
        .map(|r| {
            (
                r.detector.as_str(),
                r.error_class.as_str(),
                r.read_from,
                r.signals,
                r.sessions,
            )
        })
        .collect();
    assert_eq!(
        rows,
        [
            ("recovery", "ci_failure", "output", 1, 1),
            ("tool_error", "ci_failure", "output", 3, 1),
        ]
    );

    // Another day, another run number: the same pattern.
    read(&e, "b.jsonl", &pushed("s2", 75391), Origin::Disk);
    let done = e.daydream_suggest().unwrap();
    assert_eq!(done.suggestions.len(), 1, "{:?}", done.suggestions.len());
    assert_eq!(done.suggestions[0].kind, "experience");
    let row = memory(&e, &done.suggestions[0].key);
    assert_eq!(
        row["content"],
        "Seen in 2 sessions: CI failed at `Linux arm64`, as `mcp__forgejo__list_action_run_jobs` reported. It was put \
         right after 1 edit, and then it passed. What was said once it worked: Two tests shared a scratch folder, which \
         only the arm64 runner minded."
    );

    // Never put right, it is still worth saying, and it is no dead end: the
    // tool that reported the run mustn't warn anyone off using it.
    let e = engine();
    let left = |id: &str, run: u32| {
        session(
            id,
            "tide-tables",
            &[
                Step::Says("Is CI happy?"),
                Step::Calls(
                    ASKS,
                    json!({"run_id": run}),
                    &jobs(run, "failure", "success"),
                ),
                Step::Answers("The arm64 job failed."),
            ],
        )
    };
    read(&e, "a.jsonl", &left("s1", 75370), Origin::Disk);
    read(&e, "b.jsonl", &left("s2", 75391), Origin::Disk);
    let done = e.daydream_suggest().unwrap();
    assert_eq!(done.suggestions.len(), 1);
    assert_eq!(done.suggestions[0].kind, "ci_failure");
    let row = memory(&e, &done.suggestions[0].key);
    assert_eq!(
        row["content"],
        "Seen in 2 sessions: CI failed at `Linux arm64`, as `mcp__forgejo__list_action_run_jobs` reported. Nothing in \
         those sessions put it right."
    );
    assert!(
        !row.contains_key("outcome") && !row.contains_key("abandoned_approaches"),
        "{row:?}"
    );
    let tags: Vec<String> = serde_json::from_str(&row["tags"]).unwrap();
    assert_eq!(tags, ["daydream", "ci-failure", "client:claude-code"]);
}
