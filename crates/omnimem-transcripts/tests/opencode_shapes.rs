//! The OpenCode adapter over the line shapes and file shapes its fixture has
//! none of: rows through the fuzzer's way in (`rows_from_lines`), a tool of
//! every name the 2.x importer left behind, a call cut short, a tree with
//! torn files in it, a 2.x database with no part table and columns gone
//! missing, and the ways a file is recognised or not.
//!
//! Every line here is built by hand from the shapes the adapter's module
//! comment lists (the schemas in OpenCode's source), with made-up content.
//! Like the fixture, none of it has been compared with a real install.

mod common;

use std::path::PathBuf;

use common::{PLANTED, clean, none_planted};
use omnimem_transcripts::{
    Adapter, Env, ErrorClass, Input, OpenCode, ParseError, Role, Session, ToolKind, ToolStatus,
    fuzzing,
};

fn env() -> Env {
    Env::new("/nowhere", &[])
}

/// Rows as lines of text, through the fuzzer's way in, scrubbed. `m <json>`
/// is a 1.x message, `p <json>` one of its parts, `u <json>` and `a <json>` a
/// 2.x user and assistant row, `q <json>` a 2.x part row.
fn rows(lines: &[&str]) -> Option<Session> {
    let mut data = Vec::new();
    for line in lines {
        data.extend_from_slice(line.as_bytes());
        data.push(b'\n');
    }
    fuzzing::opencode_rows(&data).map(|raw| clean(raw, 0).0)
}

/// A folder of this test's own under the build's temporary folder.
fn scratch(name: &str) -> PathBuf {
    let dir = PathBuf::from(env!("CARGO_TARGET_TMPDIR")).join(name);
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    dir
}

/// A database made for the test that asked.
fn shape_db(name: &str, sql: &str) -> PathBuf {
    let dir = scratch(name);
    let path = dir.join("opencode.db");
    let conn = rusqlite::Connection::open(&path).unwrap();
    conn.execute_batch(sql).unwrap();
    drop(conn);
    path
}

#[test]
fn rows_of_the_first_generation_read_the_shapes_the_fixture_has_none_of() {
    let session = rows(&[
        "m {\"role\":\"user\",\"time\":{\"created\":1795000000000}}",
        "p {\"type\":\"text\",\"text\":\"Fix the pump.\"}",
        "m {\"role\":\"assistant\",\"time\":{\"created\":1795000001000},\"modelID\":\"claude-sonnet-4-5\"}",
        "p {\"type\":\"text\",\"text\":\"Running the checks.\"}",
        // Not the model's words: reasoning, and text the client added.
        "p {\"type\":\"reasoning\",\"reasoning\":\"thinking it through\"}",
        "p {\"type\":\"text\",\"text\":\"Called the Bash tool\",\"synthetic\":true}",
        "p {\"type\":\"text\",\"text\":\"ignored too\",\"ignored\":true}",
        // A write: its path in `path`, its content as the change's after.
        "p {\"type\":\"tool\",\"tool\":\"write\",\"state\":{\"status\":\"completed\",\"input\":{\"path\":\"/a/pump.ts\",\"content\":\"export const x = 1;\"},\"output\":\"written\"}}",
        // A tool of no known name keeps its whole input as compact JSON,
        // and a call cut short says so.
        "p {\"type\":\"tool\",\"tool\":\"custom_probe\",\"state\":{\"status\":\"error\",\"error\":{\"type\":\"tool.interrupted\",\"message\":\"cut off\"},\"metadata\":{\"interrupted\":true},\"input\":{\"foo\":\"bar\"}}}",
        // 1.x keeps a failure as a sentence.
        "p {\"type\":\"tool\",\"tool\":\"bash\",\"state\":{\"status\":\"error\",\"error\":\"plain failure\",\"input\":{\"command\":\"make check\"}}}",
        // "completed" with a non-zero exit is an error all the same.
        "p {\"type\":\"tool\",\"tool\":\"bash\",\"state\":{\"status\":\"completed\",\"input\":{\"command\":\"make check\"},\"output\":\"all good\",\"metadata\":{\"exit\":3}}}",
        // One that never finished says nothing of how it ended.
        "p {\"type\":\"tool\",\"tool\":\"bash\",\"state\":{\"status\":\"running\",\"input\":{\"command\":\"sleep 5\"}}}",
        // A message with nothing spoken and no calls is no turn at all.
        "m {\"role\":\"user\",\"time\":{\"created\":1795000002000}}",
        "p {\"type\":\"text\",\"text\":\"   \",\"synthetic\":true}",
    ])
    .expect("a session");

    assert_eq!(
        session
            .models
            .iter()
            .map(|m| m.as_str())
            .collect::<Vec<_>>(),
        ["claude-sonnet-4-5"]
    );
    let roles: Vec<Role> = session.turns.iter().map(|t| t.role).collect();
    assert_eq!(roles, [Role::User, Role::Assistant]);
    assert_eq!(session.turns[0].text.as_str(), "Fix the pump.");
    assert_eq!(session.turns[0].ts, Some(1795000000.0));
    // Only the spoken text is the turn's words.
    assert_eq!(session.turns[1].text.as_str(), "Running the checks.");
    assert_eq!(session.turns[1].ts, Some(1795000001.0));

    let calls = &session.turns[1].tool_calls;
    assert_eq!(calls.len(), 5);
    use ToolKind::{Other, Shell, Write};
    use ToolStatus::{Error, Ok, Unknown};
    let seen: Vec<(&str, ToolKind, &str, ToolStatus, Option<i64>)> = calls
        .iter()
        .map(|c| {
            (
                c.name.as_str(),
                c.kind,
                c.input_summary.as_str(),
                c.status,
                c.exit_code,
            )
        })
        .collect();
    assert_eq!(
        seen,
        [
            ("write", Write, "/a/pump.ts", Ok, None),
            ("custom_probe", Other, "{\"foo\":\"bar\"}", Error, None),
            ("bash", Shell, "make check", Error, None),
            ("bash", Shell, "make check", Error, Some(3)),
            ("bash", Shell, "sleep 5", Unknown, None),
        ]
    );
    // The write's file change: the path, and the content as a hash only.
    let file = calls[0].file.as_ref().unwrap();
    assert_eq!(file.path.as_str(), "/a/pump.ts");
    assert!(file.before.is_none() && file.after.is_some());
    assert!(
        !serde_json::to_string(&session)
            .unwrap()
            .contains("export const x"),
        "the written content was kept"
    );
    // The cut-short call says so, and is classified from its output.
    assert_eq!(calls[1].output_excerpt.as_str(), "[interrupted]\ncut off");
    assert_eq!(calls[1].error_class, Some(ErrorClass::Interrupted));
    // A 1.x failure kept as a sentence.
    assert_eq!(calls[2].output_excerpt.as_str(), "plain failure");
    // A non-zero exit out of a "completed" call.
    assert_eq!(calls[3].output_excerpt.as_str(), "all good");
}

#[test]
fn rows_of_the_second_generation_read_part_rows_then_inline_content() {
    let session = rows(&[
        "u {\"time\":{\"created\":1795000010000},\"text\":\"hello from 2.x\"}",
        "a {\"time\":{\"created\":1795000011000},\"model\":{\"id\":\"gpt-5\"},\"content\":[{\"type\":\"text\",\"text\":\"inline words\"},{\"type\":\"tool\",\"name\":\"shell\",\"state\":{\"status\":\"completed\",\"input\":{\"command\":\"ls\"},\"content\":[{\"type\":\"text\",\"text\":\"a.txt\"},{\"type\":\"file\",\"path\":\"/x\"}],\"metadata\":{\"exit\":0}}}]}",
        "q {\"type\":\"text\",\"text\":\"part row words\"}",
    ])
    .expect("a session");

    let roles: Vec<Role> = session.turns.iter().map(|t| t.role).collect();
    assert_eq!(roles, [Role::User, Role::Assistant]);
    assert_eq!(session.turns[0].text.as_str(), "hello from 2.x");
    assert_eq!(session.turns[0].ts, Some(1795000010.0));
    // Part rows first, then whatever the row holds inline.
    assert_eq!(
        session.turns[1].text.as_str(),
        "part row words\n\ninline words"
    );
    assert_eq!(
        session
            .models
            .iter()
            .map(|m| m.as_str())
            .collect::<Vec<_>>(),
        ["gpt-5"]
    );
    let call = &session.turns[1].tool_calls[0];
    assert_eq!(call.name.as_str(), "shell");
    assert_eq!(call.kind, ToolKind::Shell);
    assert_eq!(call.input_summary.as_str(), "ls");
    // Only the text items of a 2.x `content` are output; the exit says it ran.
    assert_eq!(call.output_excerpt.as_str(), "a.txt");
    assert_eq!((call.status, call.exit_code), (ToolStatus::Ok, Some(0)));
}

#[test]
fn lines_that_say_nothing_and_a_message_with_nothing_spoken_change_nothing() {
    // Nothing at all is no session.
    assert!(fuzzing::opencode_rows(b"").is_none());
    // A message with no spoken part and no call is no turn, so no session.
    assert!(rows(&["m {\"role\":\"user\"}"]).is_none());
    // Empty lines, lines that aren't JSON, and kinds this doesn't read cost
    // themselves only.
    let session = rows(&[
        "",
        "m {\"role\":\"user\",\"time\":{\"created\":1795000000000}}",
        "p not json",
        "x {\"kind\":\"other\"}",
        "y nope",
        "p {\"type\":\"text\",\"text\":\"Only this says anything.\"}",
    ])
    .expect("a session");
    assert_eq!(session.turns.len(), 1);
    assert_eq!(session.turns[0].text.as_str(), "Only this says anything.");
}

#[test]
fn a_credential_in_a_row_stops_at_the_gate() {
    let mut data = String::new();
    data.push_str("m {\"role\":\"user\",\"time\":{\"created\":1795000000000}}\n");
    data.push_str(&format!(
        "p {{\"type\":\"text\",\"text\":\"the key is {}\"}}\n",
        PLANTED[0]
    ));
    let raw = fuzzing::opencode_rows(data.as_bytes()).expect("a session");
    let (session, report) = clean(raw, 0);
    none_planted(&serde_json::to_string(&session).unwrap());
    assert!(report.counts.values().sum::<u64>() >= 1);
    assert!(session.turns[0].text.as_str().contains("[redacted:"));
}

#[test]
fn a_tree_with_torn_files_costs_only_those_files() {
    let dir = scratch("opencode-shapes-tree");
    let session_dir = dir.join("storage/session/4b825dc642cb6eb9a060e54bf8d69288fbee4904");
    std::fs::create_dir_all(&session_dir).unwrap();
    let session_file = session_dir.join("ses_shapes1.json");
    std::fs::write(
        &session_file,
        r#"{"id":"ses_shapes1","projectID":"p","directory":"/home/dev/projects/pump-box","version":"1.1.65","time":{"created":1795000000000,"updated":1795000009000}}"#,
    )
    .unwrap();
    let message_dir = dir.join("storage/message/ses_shapes1");
    std::fs::create_dir_all(&message_dir).unwrap();
    std::fs::write(
        message_dir.join("msg_a.json"),
        r#"{"id":"msg_a","role":"user","time":{"created":1795000000100}}"#,
    )
    .unwrap();
    // Not JSON at all: the message costs itself only.
    std::fs::write(message_dir.join("msg_b.json"), "not json at all").unwrap();
    let part_dir = dir.join("storage/part/msg_a");
    std::fs::create_dir_all(&part_dir).unwrap();
    std::fs::write(
        part_dir.join("part1.json"),
        r#"{"type":"text","text":"Hello from the tree."}"#,
    )
    .unwrap();
    // JSON, but not an object: the part costs itself only.
    std::fs::write(part_dir.join("part2.json"), "[1,2,3]").unwrap();

    let parsed = OpenCode.parse_path(&session_file, &env()).unwrap();
    assert_eq!(parsed.skipped, 2);
    assert_eq!(
        parsed.consumed as usize,
        std::fs::metadata(&session_file).unwrap().len() as usize
    );
    let mut sessions = parsed.sessions.into_iter();
    let (session, _) = clean(sessions.next().unwrap(), 0);
    assert!(sessions.next().is_none());
    assert_eq!(session.id.as_str(), "ses_shapes1");
    assert_eq!(session.client_version.as_str(), "1.1.65");
    assert_eq!(session.project.as_str(), "pump-box");
    assert_eq!(session.started_at, Some(1795000000.0));
    assert_eq!(session.ended_at, Some(1795000009.0));
    assert_eq!(session.turns.len(), 1);
    assert_eq!(session.turns[0].role, Role::User);
    assert_eq!(session.turns[0].text.as_str(), "Hello from the tree.");
    assert_eq!(session.turns[0].ts, Some(1795000000.1));
}

#[test]
fn a_session_file_outside_the_tree_reads_as_nothing_and_one_that_isnt_one_is_refused() {
    let dir = scratch("opencode-shapes-lone");
    // A session record with no storage folder around it: read, and no
    // messages to be found, so no session.
    let lone = dir.join("ses_lone.json");
    std::fs::write(
        &lone,
        r#"{"id":"ses_lone","projectID":"p","directory":"/d","time":{"created":1}}"#,
    )
    .unwrap();
    let parsed = OpenCode.parse_path(&lone, &env()).unwrap();
    assert!(parsed.sessions.is_empty());
    assert_eq!(
        parsed.consumed as usize,
        std::fs::metadata(&lone).unwrap().len() as usize
    );
    // A JSON object that isn't a session record is refused, without quoting.
    let other = dir.join("other.json");
    std::fs::write(&other, r#"{"id":"not-a-session"}"#).unwrap();
    assert_eq!(
        OpenCode.parse_path(&other, &env()).unwrap_err(),
        ParseError::NotThisFormat("OpenCode session store")
    );
}

#[test]
fn a_second_generation_database_with_no_part_table_and_columns_gone_missing() {
    let path = shape_db(
        "opencode-shapes-v2bare",
        r#"
CREATE TABLE session_v2 (id TEXT PRIMARY KEY, time_created INTEGER, time_updated INTEGER);
CREATE TABLE session_message (id TEXT PRIMARY KEY, session_id TEXT, type TEXT, seq INTEGER, data TEXT);
INSERT INTO session_v2 (id, time_created, time_updated) VALUES ('ses_v2bare', 1795000000000, 1795000009000);
INSERT INTO session_message (id, session_id, type, seq, data) VALUES
  ('m1', 'ses_v2bare', 'user', 1, '{"time":{"created":1795000000100},"text":"Words in the row itself."}'),
  ('m2', 'ses_v2bare', 'assistant', 2, '{"time":{"created":1795000000200},"model":{"id":"gpt-5"},"content":[{"type":"text","text":"An answer with no part rows."},{"type":"tool","name":"read","state":{"status":"completed","input":{"path":"/a/b.txt"},"output":"file body"}}]}');
"#,
    );
    let parsed = OpenCode.parse_path(&path, &env()).unwrap();
    assert_eq!(parsed.skipped, 0);
    let mut sessions = parsed.sessions.into_iter();
    let (session, _) = clean(sessions.next().unwrap(), 0);
    assert!(sessions.next().is_none());
    assert_eq!(session.id.as_str(), "ses_v2bare");
    // The columns are gone: NULL reads as empty, not as an error.
    assert_eq!(session.client_version.as_str(), "");
    assert_eq!(session.project.as_str(), "");
    assert_eq!(session.started_at, Some(1795000000.0));
    assert_eq!(session.ended_at, Some(1795000009.0));
    assert_eq!(
        session
            .models
            .iter()
            .map(|m| m.as_str())
            .collect::<Vec<_>>(),
        ["gpt-5"]
    );
    let roles: Vec<Role> = session.turns.iter().map(|t| t.role).collect();
    assert_eq!(roles, [Role::User, Role::Assistant]);
    assert_eq!(session.turns[0].text.as_str(), "Words in the row itself.");
    assert_eq!(
        session.turns[1].text.as_str(),
        "An answer with no part rows."
    );
    let call = &session.turns[1].tool_calls[0];
    assert_eq!((call.name.as_str(), call.kind), ("read", ToolKind::Read));
    assert_eq!(call.input_summary.as_str(), "/a/b.txt");
    assert_eq!(
        (call.status, call.output_excerpt.as_str()),
        (ToolStatus::Ok, "file body")
    );
}

#[test]
fn a_file_is_recognised_by_its_schema_its_name_or_its_first_line() {
    let magic = b"SQLite format 3\0";
    // The 2.x schema, whatever the file is called.
    let mut v2 = magic.to_vec();
    v2.extend_from_slice(b"CREATE TABLE session_v2 (id); CREATE TABLE session_message (id);");
    assert_eq!(OpenCode.detect(&Input::whole("renamed.db", &v2)), 90);
    // The 1.x schema.
    let mut v1 = magic.to_vec();
    v1.extend_from_slice(
        b"CREATE TABLE `session` (id); CREATE TABLE `message` (id); CREATE TABLE `part` (id);",
    );
    assert_eq!(OpenCode.detect(&Input::whole("renamed.db", &v1)), 90);
    // No schema of either, but the name OpenCode gives its database.
    let mut bare = magic.to_vec();
    bare.extend_from_slice(b"nothing recognisable here");
    assert_eq!(OpenCode.detect(&Input::whole("opencode.db", &bare)), 60);
    assert_eq!(OpenCode.detect(&Input::whole("opencode-dev.db", &bare)), 60);
    assert_eq!(OpenCode.detect(&Input::whole("other.db", &bare)), 0);
    // A session record of the tree is a small file.
    let info = br#"{"id":"ses_x","projectID":"p","directory":"/d","time":{"created":1}}"#;
    assert_eq!(OpenCode.detect(&Input::whole("session.json", info)), 85);
    assert_eq!(
        OpenCode.detect(&Input::whole("session.json", b"{\"id\":\"no\"}")),
        0
    );
    assert_eq!(OpenCode.detect(&Input::whole("x.bin", b"hello")), 0);
}

#[test]
fn the_tree_is_listed_only_at_the_depth_opencode_keeps_it_and_format_names_the_log() {
    assert_eq!(OpenCode.format(), "OpenCode session store");
    let dir = scratch("opencode-shapes-files");
    let deep = dir.join("storage/session/proj");
    std::fs::create_dir_all(&deep).unwrap();
    std::fs::write(deep.join("ses_a.json"), "{}").unwrap();
    // Too shallow, and not JSON: neither is a session file.
    let shallow = dir.join("storage/session");
    std::fs::write(shallow.join("ses_b.json"), "{}").unwrap();
    std::fs::write(shallow.join("notes.txt"), "x").unwrap();
    assert_eq!(OpenCode.files(&dir), [deep.join("ses_a.json")]);
}

#[test]
fn with_no_home_there_is_nowhere_to_look() {
    assert!(OpenCode.roots(&Env::default()).is_empty());
}
