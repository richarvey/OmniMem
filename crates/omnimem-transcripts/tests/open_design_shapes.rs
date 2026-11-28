//! The Open Design adapter over the shapes its fixture has none of: results
//! that belong to a use in another message or to none, content that isn't a
//! string, lines of the export that say nothing, times that aren't times, and
//! a store with its optional tables missing or over their limits.
//!
//! Every line here is built by hand from the shapes the adapter's module
//! comment lists (the events in `packages/contracts/src/api/chat.ts` and the
//! export in `apps/daemon/src/transcript-export.ts`), with made-up content.
//! Like the fixture, none of it has been compared with a real install.

mod common;

use std::path::PathBuf;

use common::{PLANTED, clean, none_planted};
use omnimem_transcripts::{
    Adapter, Env, Input, OpenDesign, ParseError, Parsed, Role, Session, ToolCall, ToolKind,
    ToolStatus,
};
use serde_json::{Value, json};

fn env() -> Env {
    Env::new("/nowhere", &[])
}

fn jsonl(lines: &[Value]) -> Vec<u8> {
    let mut out = Vec::new();
    for line in lines {
        out.extend_from_slice(line.to_string().as_bytes());
        out.push(b'\n');
    }
    out
}

/// Read an export from its lines.
fn export(lines: &[Value]) -> Result<Parsed, ParseError> {
    OpenDesign.parse(&Input::whole(".transcript.jsonl", &jsonl(lines)))
}

fn header() -> Value {
    json!({"kind":"header","schemaVersion":2,"projectId":"p1","exportedAt":"2026-11-28T10:00:00.000Z","conversationCount":1})
}

fn conversation(id: &str) -> Value {
    json!({"kind":"conversation","id":id,"title":"A chat"})
}

fn text(t: &str) -> Value {
    json!({"type":"text","text":t})
}

/// One message line of the export, with its blocks and its time in millis.
fn message(conv: &str, role: &str, blocks: &[Value], created: Option<f64>) -> Value {
    let mut m = json!({"kind":"message","conversationId":conv,"id":"m1","role":role,"position":0,"blocks":blocks});
    if let Some(c) = created {
        m["createdAt"] = json!(c);
    }
    m
}

/// Every call the session made, in order.
fn calls(session: &Session) -> Vec<&ToolCall> {
    session
        .turns
        .iter()
        .flat_map(|turn| turn.tool_calls.iter())
        .collect()
}

/// The chat tables every store shape needs, and no more.
const TABLES: &str = r#"
CREATE TABLE projects (id TEXT PRIMARY KEY, name TEXT);
CREATE TABLE conversations (id TEXT PRIMARY KEY, project_id TEXT, created_at INTEGER);
CREATE TABLE messages (id TEXT PRIMARY KEY, conversation_id TEXT, role TEXT, content TEXT, agent_id TEXT, events_json TEXT, position INTEGER, created_at INTEGER);
"#;

/// A database made for the test that asked.
fn store(name: &str, sql: &str) -> PathBuf {
    let dir = PathBuf::from(env!("CARGO_TARGET_TMPDIR")).join(name);
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    let path = dir.join("app.sqlite");
    let conn = rusqlite::Connection::open(&path).unwrap();
    conn.execute_batch(sql).unwrap();
    drop(conn);
    path
}

#[test]
fn a_result_for_a_use_in_another_message_lands_on_that_message_and_one_for_none_becomes_a_tool_turn()
 {
    let parsed = export(&[
        header(),
        conversation("c1"),
        message("c1", "user", &[text("Check the ledger.")], Some(1795000000000.0)),
        message(
            "c1",
            "assistant",
            &[
                json!({"type":"tool_use","id":"u1","name":"Read","input":{"file_path":"/a/ledger.csv"}}),
                json!({"type":"tool_use","id":"u2","name":"live_artifact","input":{"title":"Hero"}}),
                json!({"type":"tool_result","toolUseId":"u2","content":"rendered","isError":false}),
            ],
            Some(1795000001000.0),
        ),
        message(
            "c1",
            "assistant",
            &[
                text("Done."),
                // A use with no id is still a call, but nothing can answer it.
                json!({"type":"tool_use","id":"","name":"Glob","input":{"pattern":"*.rs"}}),
                // The result for the first message's use, arriving late.
                json!({"type":"tool_result","toolUseId":"u1","content":"the file's rows","isError":false}),
                // Results for uses nowhere: content that isn't a string,
                // no content at all, and one that failed.
                json!({"type":"tool_result","toolUseId":"ghost","content":[{"type":"text","text":"stray"}],"isError":true}),
                json!({"type":"tool_result","toolUseId":"","content":"no id at all"}),
                json!({"type":"tool_result","toolUseId":"ghost2"}),
            ],
            Some(1795000002000.0),
        ),
    ])
    .unwrap();
    assert_eq!(parsed.skipped, 0);
    let (session, _) = clean(parsed.sessions.into_iter().next().unwrap(), 0);

    use Role::{Assistant as A, Tool, User as U};
    let roles: Vec<Role> = session.turns.iter().map(|t| t.role).collect();
    assert_eq!(roles, [U, A, A, Tool, Tool, Tool]);
    assert_eq!(session.turns[0].ts, Some(1795000000.0));
    assert_eq!(session.turns[1].ts, Some(1795000001.0));
    assert_eq!(session.turns[2].ts, Some(1795000002.0));
    assert_eq!(session.started_at, Some(1795000000.0));
    assert_eq!(session.ended_at, Some(1795000002.0));

    // The late result reached the other message's call.
    let first = &session.turns[1].tool_calls;
    assert_eq!(first.len(), 2);
    assert_eq!(first[0].name.as_str(), "Read");
    assert_eq!(first[0].kind, ToolKind::Read);
    assert_eq!(first[0].input_summary.as_str(), "/a/ledger.csv");
    assert!(first[0].file.is_none());
    assert_eq!(
        (first[0].status, first[0].output_excerpt.as_str()),
        (ToolStatus::Ok, "the file's rows")
    );
    // A tool of no known name keeps its whole input as compact JSON.
    assert_eq!(first[1].kind, ToolKind::Other);
    assert_eq!(first[1].input_summary.as_str(), "{\"title\":\"Hero\"}");
    assert_eq!(
        (first[1].status, first[1].output_excerpt.as_str()),
        (ToolStatus::Ok, "rendered")
    );
    // The use with no id got no result; a search keeps its whole input.
    let second = &session.turns[2].tool_calls;
    assert_eq!(second.len(), 1);
    assert_eq!(
        (second[0].kind, second[0].input_summary.as_str()),
        (ToolKind::Search, "{\"pattern\":\"*.rs\"}")
    );
    assert_eq!(second[0].status, ToolStatus::Unknown);
    assert_eq!(session.turns[2].text.as_str(), "Done.");

    // Each stray result is a tool turn of its own, in order.
    let stray = &session.turns[3].tool_calls[0];
    assert_eq!(stray.name.as_str(), "");
    assert_eq!(stray.kind, ToolKind::Other);
    assert_eq!(stray.status, ToolStatus::Error);
    assert_eq!(
        stray.output_excerpt.as_str(),
        "[{\"type\":\"text\",\"text\":\"stray\"}]"
    );
    assert_eq!(session.turns[4].tool_calls[0].status, ToolStatus::Ok);
    assert_eq!(
        session.turns[4].tool_calls[0].output_excerpt.as_str(),
        "no id at all"
    );
    // No content at all reads as no output.
    assert_eq!(session.turns[5].tool_calls[0].status, ToolStatus::Ok);
    assert_eq!(session.turns[5].tool_calls[0].output_excerpt.as_str(), "");
}

#[test]
fn lines_that_say_nothing_are_counted_and_the_rest_still_reads() {
    let parsed = export(&[
        header(),
        json!({"kind":"mystery"}),
        // A header line missing its fields is just a skipped line.
        json!({"kind":"header","projectId":"p"}),
        // A conversation marker with no id, and one repeated.
        json!({"kind":"conversation","id":""}),
        conversation("c1"),
        conversation("c1"),
        // A message with no conversation to belong to.
        json!({"kind":"message","conversationId":"","role":"user","blocks":[{"type":"text","text":"x"}]}),
        // A message for a conversation no marker named: still read.
        message("c9", "user", &[text("No marker line for me.")], Some(1795000000000.0)),
        // A role the export never writes.
        json!({"kind":"message","conversationId":"c1","role":"system","blocks":[]}),
        message("c1", "user", &[text("Real words.")], Some(1795000001000.0)),
        // An assistant message with nothing said and no calls is no turn.
        message("c1", "assistant", &[], Some(1795000002000.0)),
        // A user message of nothing but whitespace is no turn either.
        message("c1", "user", &[text("   ")], Some(1795000003000.0)),
    ])
    .unwrap();
    assert_eq!(parsed.skipped, 4);
    let mut sessions = parsed.sessions.into_iter();
    let (c1, _) = clean(sessions.next().unwrap(), 0);
    let (c9, _) = clean(sessions.next().unwrap(), 0);
    assert!(sessions.next().is_none());
    assert_eq!((c1.id.as_str(), c9.id.as_str()), ("c1", "c9"));
    assert_eq!(c1.turns.len(), 1);
    assert_eq!(c1.turns[0].text.as_str(), "Real words.");
    assert_eq!(c9.turns.len(), 1);
    assert_eq!(c9.turns[0].text.as_str(), "No marker line for me.");
}

#[test]
fn a_last_line_with_no_newline_is_still_read_and_junk_lines_cost_themselves() {
    let mut bytes = jsonl(&[header(), conversation("c1")]);
    bytes.extend_from_slice(
        b"not json\n[1]\n{\"kind\":\"message\",\"conversationId\":\"c1\",\"role\":\"user\",\"createdAt\":1795000000000,\"blocks\":[{\"type\":\"text\",\"text\":\"No newline at the end.\"}]}",
    );
    let parsed = OpenDesign
        .parse(&Input::whole(".transcript.jsonl", &bytes))
        .unwrap();
    assert_eq!(parsed.skipped, 2);
    assert_eq!(parsed.consumed as usize, bytes.len());
    let (session, _) = clean(parsed.sessions.into_iter().next().unwrap(), 0);
    assert_eq!(session.turns.len(), 1);
    assert_eq!(session.turns[0].text.as_str(), "No newline at the end.");
    assert_eq!(session.turns[0].ts, Some(1795000000.0));
}

#[test]
fn an_export_without_a_header_line_is_not_one() {
    let error = export(&[
        conversation("c1"),
        message("c1", "user", &[text("hi")], None),
    ])
    .unwrap_err();
    assert_eq!(
        error,
        ParseError::NotThisFormat("Open Design conversation store")
    );
    let error = export(&[json!({"kind":"header","projectId":"p"})]).unwrap_err();
    assert_eq!(
        error,
        ParseError::NotThisFormat("Open Design conversation store")
    );
    // A header and nothing else is one, with nothing in it.
    let parsed = export(&[header()]).unwrap();
    assert!(parsed.sessions.is_empty());
    assert_eq!(parsed.skipped, 0);
}

#[test]
fn a_time_that_is_not_a_time_is_ignored() {
    let parsed = export(&[
        header(),
        conversation("c1"),
        message("c1", "user", &[text("One.")], None),
        message("c1", "user", &[text("Two.")], Some(0.0)),
        message("c1", "user", &[text("Three.")], Some(-5.0)),
        message("c1", "user", &[text("Four.")], Some(1795000003000.0)),
    ])
    .unwrap();
    let (session, _) = clean(parsed.sessions.into_iter().next().unwrap(), 0);
    assert_eq!(session.turns.len(), 4);
    assert_eq!(session.turns[0].ts, None);
    assert_eq!(session.turns[1].ts, None);
    assert_eq!(session.turns[2].ts, None);
    assert_eq!(session.turns[3].ts, Some(1795000003.0));
    assert_eq!(session.started_at, Some(1795000003.0));
    assert_eq!(session.ended_at, Some(1795000003.0));
}

#[test]
fn a_credential_in_any_block_stops_at_the_gate() {
    let parsed = export(&[
        header(),
        conversation("c1"),
        message(
            "c1",
            "user",
            &[text(&format!("the key is {}", PLANTED[0]))],
            Some(1795000000000.0),
        ),
        message(
            "c1",
            "assistant",
            &[
                json!({"type":"tool_use","id":"u1","name":"Bash","input":{"command":format!("curl -H 'Authorization: Bearer {}' https://example.test", PLANTED[1])}}),
                json!({"type":"tool_result","toolUseId":"u1","content":format!("leaked {}", PLANTED[0]),"isError":true}),
            ],
            Some(1795000001000.0),
        ),
    ])
    .unwrap();
    let (session, report) = clean(parsed.sessions.into_iter().next().unwrap(), 0);
    none_planted(&serde_json::to_string(&session).unwrap());
    assert!(report.counts.values().sum::<u64>() >= 2);
    assert!(session.turns[0].text.as_str().contains("[redacted:"));
    assert_eq!(calls(&session).len(), 1);
    assert_eq!(calls(&session)[0].status, ToolStatus::Error);
}

#[test]
fn a_store_reads_its_models_and_a_conversation_whose_project_is_gone() {
    let path = store(
        "open-design-shapes-models",
        &format!(
            r#"{TABLES}
CREATE TABLE agent_sessions (conversation_id TEXT, agent_id TEXT, model TEXT);
INSERT INTO projects (id, name) VALUES ('p1', 'Pump box');
INSERT INTO conversations (id, project_id, created_at) VALUES ('c1', 'p1', 1795000000000), ('c2', 'no-such-project', 1795000000500);
INSERT INTO agent_sessions (conversation_id, agent_id, model) VALUES
  ('c1', 'amr', 'qwen3'), ('c1', 'amr-2', 'qwen3'), ('c1', 'amr-3', '');
INSERT INTO messages (id, conversation_id, role, content, agent_id, events_json, position, created_at) VALUES
  ('m1', 'c1', 'user', 'Hello.', NULL, NULL, 0, 1795000000100),
  ('m2', 'c1', 'assistant', 'Hi.', 'amr', '[{{"kind":"tool_use","id":"u1","name":"Bash","input":{{"command":"npm test"}}}},{{"kind":"tool_result","toolUseId":"u1","content":"all good","isError":false}}]', 1, 1795000001100),
  ('m3', 'c2', 'user', 'Anyone there?', NULL, NULL, 0, 1795000000600);
"#
        ),
    );
    let parsed = OpenDesign.parse_path(&path, &env()).unwrap();
    assert_eq!(parsed.skipped, 0);
    let mut sessions = parsed.sessions.into_iter();
    let (c1, _) = clean(sessions.next().unwrap(), 0);
    let (c2, _) = clean(sessions.next().unwrap(), 0);
    assert!(sessions.next().is_none());

    assert_eq!(c1.project.as_str(), "Pump box");
    // Duplicated and empty model names are left out.
    assert_eq!(
        c1.models.iter().map(|m| m.as_str()).collect::<Vec<_>>(),
        ["qwen3"]
    );
    let call = &c1.turns[1].tool_calls[0];
    assert_eq!((call.name.as_str(), call.kind), ("Bash", ToolKind::Shell));
    assert_eq!(call.input_summary.as_str(), "npm test");
    assert_eq!(
        (call.status, call.output_excerpt.as_str()),
        (ToolStatus::Ok, "all good")
    );
    // A conversation whose project row is gone reads with no project name.
    assert_eq!(c2.project.as_str(), "");
    assert_eq!(c2.turns.len(), 1);
}

#[test]
fn a_store_without_the_optional_tables_reads_the_rows_alone() {
    let path = store(
        "open-design-shapes-bare",
        &format!(
            r#"{TABLES}
INSERT INTO projects (id, name) VALUES ('p1', 'Pump box');
INSERT INTO conversations (id, project_id, created_at) VALUES ('c1', 'p1', 1795000000000);
INSERT INTO messages (id, conversation_id, role, content, agent_id, events_json, position, created_at) VALUES
  ('m1', 'c1', 'user', 'Hello.', NULL, NULL, 0, 1795000000100),
  ('m2', 'c1', 'assistant', 'Hi.', 'amr', 'not json', 1, 1795000001100);
"#
        ),
    );
    let parsed = OpenDesign.parse_path(&path, &env()).unwrap();
    assert_eq!(parsed.skipped, 0);
    let (session, _) = clean(parsed.sessions.into_iter().next().unwrap(), 0);
    // No agent_sessions table: no models. Torn events_json: no calls, but
    // the row's own words are still its words.
    assert!(session.models.is_empty());
    assert_eq!(session.turns.len(), 2);
    assert_eq!(session.turns[1].text.as_str(), "Hi.");
    assert!(session.turns[1].tool_calls.is_empty());
}

#[test]
fn an_agent_sessions_table_without_the_columns_this_reads_is_left_alone() {
    let path = store(
        "open-design-shapes-old-agents",
        &format!(
            r#"{TABLES}
CREATE TABLE agent_sessions (conversation_id TEXT, agent_id TEXT);
INSERT INTO projects (id, name) VALUES ('p1', 'Pump box');
INSERT INTO conversations (id, project_id, created_at) VALUES ('c1', 'p1', 1795000000000);
INSERT INTO agent_sessions (conversation_id, agent_id) VALUES ('c1', 'amr');
INSERT INTO messages (id, conversation_id, role, content, agent_id, events_json, position, created_at) VALUES
  ('m1', 'c1', 'user', 'Hello.', NULL, NULL, 0, 1795000000100);
"#
        ),
    );
    let parsed = OpenDesign.parse_path(&path, &env()).unwrap();
    let (session, _) = clean(parsed.sessions.into_iter().next().unwrap(), 0);
    assert!(session.models.is_empty());
    assert_eq!(session.turns.len(), 1);
}

#[test]
fn a_conversation_with_more_messages_than_the_limit_is_skipped_whole() {
    let path = store(
        "open-design-shapes-too-many",
        &format!(
            r#"{TABLES}
INSERT INTO projects (id, name) VALUES ('p1', 'Pump box');
INSERT INTO conversations (id, project_id, created_at) VALUES ('c1', 'p1', 1795000000000);
WITH RECURSIVE n(i) AS (SELECT 1 UNION ALL SELECT i + 1 FROM n WHERE i < 20001)
INSERT INTO messages (id, conversation_id, role, content, position, created_at)
  SELECT 'm' || i, 'c1', 'user', 'row', i, 1795000000000 + i FROM n;
"#
        ),
    );
    let parsed = OpenDesign.parse_path(&path, &env()).unwrap();
    assert_eq!(parsed.skipped, 1);
    assert!(parsed.sessions.is_empty());
}

#[test]
fn a_message_with_more_batches_than_the_limit_keeps_only_its_own_events() {
    let path = store(
        "open-design-shapes-too-many-batches",
        &format!(
            r#"{TABLES}
CREATE TABLE message_event_batches (id INTEGER PRIMARY KEY, message_id TEXT, events_json TEXT);
INSERT INTO projects (id, name) VALUES ('p1', 'Pump box');
INSERT INTO conversations (id, project_id, created_at) VALUES ('c1', 'p1', 1795000000000);
INSERT INTO messages (id, conversation_id, role, content, agent_id, events_json, position, created_at) VALUES
  ('m1', 'c1', 'user', 'Go.', NULL, NULL, 0, 1795000000100),
  ('m2', 'c1', 'assistant', 'Working on it.', 'amr', '[]', 1, 1795000001100);
WITH RECURSIVE n(i) AS (SELECT 1 UNION ALL SELECT i + 1 FROM n WHERE i < 10001)
INSERT INTO message_event_batches (id, message_id, events_json)
  SELECT i, 'm2', '[{{"kind":"tool_use","id":"b1","name":"Bash","input":{{"command":"true"}}}}]' FROM n;
"#
        ),
    );
    let parsed = OpenDesign.parse_path(&path, &env()).unwrap();
    assert_eq!(parsed.skipped, 0);
    let (session, _) = clean(parsed.sessions.into_iter().next().unwrap(), 0);
    assert_eq!(session.turns.len(), 2);
    // The 10,001 batches were not unfolded: the row's own events are all.
    assert_eq!(session.turns[1].text.as_str(), "Working on it.");
    assert!(session.turns[1].tool_calls.is_empty());
}

#[test]
fn format_names_the_log() {
    assert_eq!(OpenDesign.format(), "Open Design conversation store");
}
