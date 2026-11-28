//! The Mistral Vibe adapter over the shapes its fixtures have none of:
//! every tool and every way a result can end in 1.x and 2.x messages, the
//! 3.x transcript's entries and journal operations, and a Unified store
//! with pieces missing or misnamed.
//!
//! Everything here is built by hand from the shapes the adapter's module
//! comment lists (the models in Vibe's source), with made-up content. Like
//! the fixtures, none of it has been compared with a real install's files.

mod common;

use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicUsize, Ordering};

use common::{PLANTED, clean, none_planted, read};
use omnimem_transcripts::{
    Adapter, Env, ErrorClass, Input, ParseError, Role, Session, ToolCall, ToolKind, ToolStatus,
    Vibe, fuzzing,
};
use serde_json::{Value, json};

/// A folder of this test's own, removed when the test ends.
struct Scratch(PathBuf);

impl Drop for Scratch {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

fn scratch(name: &str) -> Scratch {
    static NEXT: AtomicUsize = AtomicUsize::new(0);
    let dir = std::env::temp_dir().join(format!(
        "omnimem-vibe-shapes-{name}-{}-{}",
        std::process::id(),
        NEXT.fetch_add(1, Ordering::Relaxed)
    ));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    Scratch(dir)
}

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

fn user(text: &str) -> Value {
    json!({"role": "user", "content": text, "injected": false})
}

/// An assistant message making one call.
fn calling(id: &str, name: &str, arguments: &Value) -> Value {
    json!({"role": "assistant", "content": "", "injected": false, "tool_calls": [
        {"id": id, "type": "function", "function": {"name": name, "arguments": arguments.to_string()}},
    ]})
}

fn result(id: &str, name: &str, content: &str) -> Value {
    json!({"role": "tool", "content": content, "name": name, "tool_call_id": id, "injected": false})
}

/// Read 2.x messages as an upload of `messages.jsonl`: a prompt, then `rest`.
fn messages(rest: &[Value]) -> Session {
    let mut all = vec![user("Sort out the seed catalogue.")];
    all.extend_from_slice(rest);
    read(
        &Vibe,
        "session_20261122_090000_ab12cd34/messages.jsonl",
        &jsonl(&all),
    )
    .0
}

fn calls(session: &Session) -> Vec<&ToolCall> {
    session
        .turns
        .iter()
        .flat_map(|turn| turn.tool_calls.iter())
        .collect()
}

/// A 3.x transcript from its entries and its journal's records, through
/// the gate.
fn unified(entries: &Value, journal: &[Value]) -> Option<Session> {
    let state = json!({"snapshot": {
        "session": {"id": "5e0f1a2b-3c4d-4e5f-8a9b-0c1d2e3f4a5b", "createdAt": 1_795_300_000_000_u64, "updatedAt": 1_795_300_600_500_u64},
        "history": {"entries": entries},
    }});
    let mut data = state.to_string().into_bytes();
    data.push(0);
    data.extend_from_slice(&jsonl(journal));
    fuzzing::vibe_unified(&data).map(|raw| clean(raw, 0).0)
}

fn entry(id: &str, role: &str, source: &str, text: &str) -> Value {
    json!({"id": id, "type": "message", "role": role, "source": source,
           "content": [{"type": "text", "text": text}], "createdAt": 1_795_300_100_000_u64})
}

fn effect(id: &str, tool: &str, input: &Value, state: &Value) -> Value {
    json!({"id": id, "type": "effect", "title": tool, "createdAt": 1_795_300_200_000_u64,
           "detail": {"kind": "tool", "toolName": tool, "input": input}, "state": state})
}

#[test]
fn every_tool_of_the_message_generations_has_its_kind_and_summary() {
    let made = |name: &str, arguments: Value| calling(&format!("call-{name}"), name, &arguments);
    let session = messages(&[
        made("bash", json!({"command": "ls seeds"})),
        made(
            "search_replace",
            json!({"file_path": "seeds/beans.md", "content": "<<<<<<< SEARCH\nrunner\n=======\nclimbing\n>>>>>>> REPLACE"}),
        ),
        made(
            "edit",
            json!({"path": "seeds/peas.md", "old_string": "sow in march", "new_string": "sow in april"}),
        ),
        made(
            "write_file",
            json!({"path": "seeds/index.md", "content": "# Seeds\n"}),
        ),
        made("read_file", json!({"path": "seeds/index.md"})),
        made("grep", json!({"pattern": "germinat", "path": "seeds"})),
        made("web_search", json!({"query": "runner bean spacing"})),
        made("search_tool_functions", json!({"query": "calendar"})),
        made("web_fetch", json!({"url": "https://seeds.example/beans"})),
        made("task", json!({"task": "Check every packet date"})),
        made("todo", json!({"action": "add", "item": "order onion sets"})),
        made("ask_user_question", json!({})),
    ]);
    let seen: Vec<(&str, ToolKind, &str)> = calls(&session)
        .iter()
        .map(|c| (c.name.as_str(), c.kind, c.input_summary.as_str()))
        .collect();
    use ToolKind::{Agent, Edit, Fetch, Other, Read, Search, Shell, Write};
    assert_eq!(
        seen,
        [
            ("bash", Shell, "ls seeds"),
            ("search_replace", Edit, "seeds/beans.md"),
            ("edit", Edit, "seeds/peas.md"),
            ("write_file", Write, "seeds/index.md"),
            ("read_file", Read, "seeds/index.md"),
            ("grep", Search, "germinat"),
            ("web_search", Search, "runner bean spacing"),
            ("search_tool_functions", Search, "calendar"),
            ("web_fetch", Fetch, "https://seeds.example/beans"),
            ("task", Agent, "Check every packet date"),
            (
                "todo",
                Other,
                r#"{"action":"add","item":"order onion sets"}"#
            ),
            ("ask_user_question", Other, "{}"),
        ]
    );
    let all = calls(&session);
    // 1.x's edit names the file and nothing of what changed.
    let blocks = all[1].file.as_ref().unwrap();
    assert!(blocks.before.is_none() && blocks.after.is_none());
    let edit = all[2].file.as_ref().unwrap();
    assert!(edit.before.is_some() && edit.after.is_some() && edit.before != edit.after);
    let write = all[3].file.as_ref().unwrap();
    assert!(write.before.is_none() && write.after.is_some());
    // No result came for any of them.
    assert!(all.iter().all(|c| c.status == ToolStatus::Unknown));
    let whole = serde_json::to_string(&session).unwrap();
    assert!(!whole.contains("sow in april") && !whole.contains("climbing"));
}

#[test]
fn a_result_says_how_its_call_ended_in_each_of_the_ways_vibe_writes_one() {
    let bash = |id: &str| calling(id, "bash", &json!({"command": "make catalogue"}));
    let with_fields = |id: &str, output: Value| {
        json!({"role": "tool", "content": "as text", "name": "bash", "tool_call_id": id,
               "injected": false, "tool_result": {"output": output}})
    };
    let session = messages(&[
        bash("b1"),
        with_fields(
            "b1",
            json!({"returncode": 0, "stdout": "built\n", "stderr": ""}),
        ),
        bash("b2"),
        with_fields(
            "b2",
            json!({"exit_code": 0, "stdout": "", "stderr": "warning: old format\n"}),
        ),
        bash("b3"),
        with_fields("b3", json!({"stdout": "built", "stderr": "with warnings"})),
        // No fields: the text is the output, and a result that isn't an error exited 0.
        bash("b4"),
        result("b4", "bash", "built from text"),
        bash("b5"),
        result(
            "b5",
            "bash",
            "<tool_error>bash failed: Command failed: 'make catalogue'\nReturn code: 2\nStderr: no rule</tool_error>",
        ),
        bash("b6"),
        result(
            "b6",
            "bash",
            "<user_cancellation>Tool execution skipped by user.</user_cancellation>",
        ),
        bash("b7"),
        result(
            "b7",
            "bash",
            "<user_cancellation>Tool execution interrupted.</user_cancellation>",
        ),
        bash("b8"),
        json!({"role": "tool", "content": "stopped part way", "name": "bash", "tool_call_id": "b8",
               "tool_result": {"cancelled": true}}),
        // A tool that isn't a command has no exit code, failed or not.
        calling("r1", "read_file", &json!({"path": "seeds/gone.md"})),
        result(
            "r1",
            "read_file",
            "<tool_error>read_file failed: no such file\nReturn code: 9</tool_error>",
        ),
        calling("r2", "read_file", &json!({"path": "seeds/index.md"})),
        json!({"role": "tool", "content": [{"type": "text", "text": "# Seeds"}, {"type": "text", "text": ""}, {"type": "text", "text": "beans"}],
               "name": "read_file", "tool_call_id": "r2", "tool_result": {"output": {"returncode": 5}}}),
    ]);
    let seen: Vec<(ToolStatus, Option<i64>, &str, Option<ErrorClass>)> = calls(&session)
        .iter()
        .map(|c| {
            (
                c.status,
                c.exit_code,
                c.output_excerpt.as_str(),
                c.error_class,
            )
        })
        .collect();
    use ToolStatus::{Error, Ok};
    assert_eq!(seen[0], (Ok, Some(0), "built\n", None));
    assert_eq!(seen[1], (Ok, Some(0), "warning: old format\n", None));
    assert_eq!(seen[2], (Ok, Some(0), "built\nwith warnings", None));
    assert_eq!(seen[3], (Ok, Some(0), "built from text", None));
    assert_eq!((seen[4].0, seen[4].1), (Error, Some(2)));
    assert!(seen[4].2.starts_with("bash failed: Command failed"));
    assert_eq!(
        (seen[5].0, seen[5].1, seen[5].3),
        (Error, None, Some(ErrorClass::Declined))
    );
    assert!(seen[5].2.starts_with("[declined by the user]\n"));
    assert_eq!(
        (seen[6].0, seen[6].3),
        (Error, Some(ErrorClass::Interrupted))
    );
    assert_eq!(
        (seen[7].0, seen[7].2, seen[7].3),
        (
            Error,
            "[interrupted]\nstopped part way",
            Some(ErrorClass::Interrupted)
        )
    );
    assert_eq!((seen[8].0, seen[8].1), (Error, None));
    assert_eq!(seen[9], (Ok, None, "# Seeds\nbeans", None));
}

#[test]
fn a_file_tools_result_does_not_repeat_what_was_written() {
    let body = "# Seeds\n\nBeans, peas and a secret row of garlic.\n";
    let session = messages(&[
        calling(
            "w1",
            "write_file",
            &json!({"path": "seeds/index.md", "content": body}),
        ),
        result(
            "w1",
            "write_file",
            &format!("path: seeds/index.md\nbytes_written: 47\ncontent: {body}"),
        ),
        calling(
            "e1",
            "edit",
            &json!({"path": "seeds/index.md", "old_string": "a secret row of garlic", "new_string": "three rows of garlic"}),
        ),
        result(
            "e1",
            "edit",
            "replaced a secret row of garlic with three rows of garlic in seeds/index.md",
        ),
        // Too short to be worth taking out, and it would match anywhere.
        calling(
            "e2",
            "edit",
            &json!({"path": "seeds/index.md", "old_string": "and", "new_string": "&"}),
        ),
        result("e2", "edit", "replaced and with & in seeds/index.md"),
        // A command's output is its own, whatever it echoes.
        calling(
            "b1",
            "bash",
            &json!({"command": "cat seeds/index.md", "content": "Beans, peas"}),
        ),
        result("b1", "bash", "Beans, peas & three rows of garlic."),
    ]);
    let outputs: Vec<&str> = calls(&session)
        .iter()
        .map(|c| c.output_excerpt.as_str())
        .collect();
    assert_eq!(
        outputs,
        [
            "path: seeds/index.md\nbytes_written: 47\ncontent: [...]",
            "replaced [...] with [...] in seeds/index.md",
            "replaced and with & in seeds/index.md",
            "Beans, peas & three rows of garlic.",
        ]
    );
}

#[test]
fn messages_that_are_not_the_conversation_and_results_with_no_call_are_told_apart() {
    let session = messages(&[
        json!({"role": "system", "content": "You are Vibe."}),
        json!({"role": "user", "content": "A summary of what came before.", "injected": true}),
        json!({"role": "user", "content": "!ls", "manual_shell": {"command": "ls", "returncode": 0}}),
        json!({"role": "user", "content": "   "}),
        json!({"role": "user"}),
        json!({"role": "assistant", "content": "", "tool_calls": []}),
        json!({"role": "assistant", "content": null}),
        // Words in parts, and calls whose arguments aren't what they should be.
        json!({"role": "assistant", "content": [{"type": "text", "text": "Looking at the beans."}, {"type": "text", "text": "Then the peas."}],
        "tool_calls": [
            {"type": "function", "function": {"name": "bash", "arguments": "{\"command\": \"ls seeds\"}"}},
            {"id": "odd", "type": "function", "function": {"name": "todo", "arguments": "not json at all"}},
            {"id": "bare"},
        ]}),
        result("odd", "todo", "noted"),
        // Results whose calls were before a rewind, or never written.
        result(
            "gone-1",
            "bash",
            "<tool_error>bash failed\nReturn code: 3</tool_error>",
        ),
        result("gone-2", "read_file", "contents of a file"),
        json!({"role": "tool", "content": "no id at all"}),
    ]);
    let roles: Vec<Role> = session.turns.iter().map(|t| t.role).collect();
    use Role::{Assistant, Tool, User};
    assert_eq!(roles, [User, Assistant, Tool, Tool, Tool]);
    let said = &session.turns[1];
    assert_eq!(said.text.as_str(), "Looking at the beans.\nThen the peas.");
    let made: Vec<(&str, &str, ToolStatus)> = said
        .tool_calls
        .iter()
        .map(|c| (c.name.as_str(), c.input_summary.as_str(), c.status))
        .collect();
    assert_eq!(
        made,
        [
            ("bash", "ls seeds", ToolStatus::Unknown),
            ("todo", "not json at all", ToolStatus::Ok),
            ("", "", ToolStatus::Unknown),
        ]
    );
    let orphans: Vec<&ToolCall> = session.turns[2..]
        .iter()
        .map(|turn| &turn.tool_calls[0])
        .collect();
    assert_eq!(
        (
            orphans[0].name.as_str(),
            orphans[0].kind,
            orphans[0].status,
            orphans[0].exit_code
        ),
        ("bash", ToolKind::Shell, ToolStatus::Error, Some(3))
    );
    assert_eq!(
        (
            orphans[1].name.as_str(),
            orphans[1].kind,
            orphans[1].status,
            orphans[1].exit_code
        ),
        ("read_file", ToolKind::Other, ToolStatus::Ok, None)
    );
    assert_eq!(orphans[1].output_excerpt.as_str(), "contents of a file");
    assert_eq!(orphans[2].name.as_str(), "");
    // With no meta.json beside it, the folder's name is all there is.
    assert_eq!(session.id.as_str(), "session_20261122_090000_ab12cd34");
    assert_eq!(session.project.as_str(), "");
    assert!(session.models.is_empty());
}

#[test]
fn the_single_file_of_1x_names_its_model_and_folder_its_own_way() {
    let session = |metadata: Value| {
        let whole =
            json!({"metadata": metadata, "messages": [user("Sort out the seed catalogue.")]});
        read(
            &Vibe,
            "session_20260110_090000_ab12cd34.json",
            whole.to_string().as_bytes(),
        )
        .0
    };
    // 1.x: `agent_config`, a local time with no zone, the folder it ran in.
    let old = session(json!({
        "session_id": "ab12cd34-0000-4000-8000-000000000001",
        "start_time": "2026-01-10T09:00:00",
        "end_time": "2026-01-10T09:30:00.500000",
        "username": "dev",
        "environment": {"working_directory": "/home/dev/projects/seed-catalogue"},
        "agent_config": {"active_model": "devstral-latest"},
    }));
    assert_eq!(old.id.as_str(), "ab12cd34-0000-4000-8000-000000000001");
    assert_eq!(old.project.as_str(), "seed-catalogue");
    assert_eq!(
        old.models.iter().map(|m| m.as_str()).collect::<Vec<_>>(),
        ["devstral-latest"]
    );
    assert_eq!(old.client_version.as_str(), "");
    let (started, ended) = (old.started_at.unwrap(), old.ended_at.unwrap());
    assert!(
        (ended - started - 1800.5).abs() < 0.001,
        "{started} to {ended}"
    );

    // Later: `config`, the provider's own name for the model over the alias,
    // and where the session began over where it has moved to.
    let new = session(json!({
        "session_id": "ab12cd34-0000-4000-8000-000000000002",
        "start_time": "2026-11-22T09:00:00+00:00",
        "username": "dev",
        "origin_directory": "/home/dev/projects/seed-catalogue",
        "environment": {"working_directory": "/home/dev/projects/somewhere-else"},
        "config": {"active_model": "devstral", "model_name": "devstral-medium-2611"},
        "agent_config": {"active_model": "ignored-when-config-says"},
    }));
    assert_eq!(new.project.as_str(), "seed-catalogue");
    assert_eq!(
        new.models.iter().map(|m| m.as_str()).collect::<Vec<_>>(),
        ["devstral-medium-2611"]
    );
    assert_eq!(new.ended_at, None);

    // Metadata that says nothing leaves the session unnamed, not unread.
    let bare = session(json!({}));
    assert_eq!(bare.id.as_str(), "");
    assert!(bare.models.is_empty() && bare.started_at.is_none());

    // And a session nobody said anything in is no session.
    let silent = json!({"metadata": {"session_id": "x"}, "messages": [{"role": "system", "content": "prompt"}]});
    let parsed = Vibe
        .parse(&Input::whole("session.json", silent.to_string().as_bytes()))
        .unwrap();
    assert!(parsed.sessions.is_empty());
    assert_eq!(parsed.consumed as usize, silent.to_string().len());
}

#[test]
fn a_file_is_taken_for_vibes_by_its_content_then_by_its_name() {
    let lines = jsonl(&[
        json!({"role": "user", "content": "Sort out the seed catalogue."}),
        json!({"role": "assistant", "content": "Done."}),
    ]);
    // Brought over from 1.x there is no `injected`: only the name says.
    assert_eq!(Vibe.detect(&Input::whole("s/messages.jsonl", &lines)), 60);
    assert_eq!(Vibe.detect(&Input::whole("export.jsonl", &lines)), 0);
    let marked = jsonl(&[user("Sort out the seed catalogue.")]);
    assert_eq!(Vibe.detect(&Input::whole("export.jsonl", &marked)), 85);
    // A line another client would write is not a message of Vibe's.
    for other in [
        json!({"role": "user", "content": "x", "type": "message"}),
        json!({"role": "user", "message": {"content": "x"}}),
        json!({"role": "developer", "content": "x"}),
        json!({"role": "user", "content": {"text": "x"}}),
    ] {
        let bytes = jsonl(&[user("first"), other]);
        assert_eq!(Vibe.detect(&Input::whole("messages.jsonl", &bytes)), 0);
        assert_eq!(
            Vibe.parse(&Input::whole("messages.jsonl", &bytes))
                .unwrap_err(),
            ParseError::NotThisFormat("Mistral Vibe session")
        );
    }
    assert_eq!(Vibe.detect(&Input::whole("messages.jsonl", b"[]")), 0);
    assert_eq!(Vibe.detect(&Input::whole("messages.jsonl", b"")), 0);

    // One message on one line is still a log of one message.
    let one = user("Only this.").to_string();
    let (session, _) = read(&Vibe, "s/messages.jsonl", one.as_bytes());
    assert_eq!(session.turns.len(), 1);
    // One object that is neither a session nor a message is refused, unquoted.
    let secret = json!({"token": PLANTED[1]}).to_string();
    let error = Vibe
        .parse(&Input::whole("messages.jsonl", secret.as_bytes()))
        .unwrap_err();
    assert_eq!(error, ParseError::NotThisFormat("Mistral Vibe session"));
    none_planted(&format!("{error} {error:?}"));
}

#[test]
fn in_the_unified_transcript_only_what_was_said_and_done_is_a_turn() {
    let ok = json!({"status": "completed", "outputText": "", "output": {"type": "success",
        "structured_content": {"returncode": 0, "stdout": "beans.md\n", "stderr": ""}}});
    let session = unified(
        &json!([
            entry("m1", "user", "turn_start", "Sort out the seed catalogue."),
            // The harness's own words, in the person's role.
            entry("m2", "user", "harness", "<system-reminder>be brief</system-reminder>"),
            {"id": "n1", "type": "notice", "text": "context compacted"},
            {"id": "k1", "type": "checkpoint", "kind": "model_change", "details": {"model": "devstral-medium-2611"}},
            {"id": "k2", "type": "checkpoint", "kind": "model_change", "details": {"model": "devstral-medium-2611"}},
            {"id": "k3", "type": "checkpoint", "kind": "rewind", "details": {"model": "never-used"}},
            {"id": "k4", "type": "checkpoint", "kind": "model_change"},
            // An effect with no answer before it opens a turn of its own.
            effect("e1", "file_system.bash", &json!({"command": "ls seeds"}), &ok),
            effect("e2", "file_system.read_file", &json!({"path": "seeds/beans.md"}), &json!({"status": "completed", "outputText": "# Beans"})),
            {"id": "r1", "type": "reasoning", "content": [{"type": "text", "text": "what next"}]},
            // After the model has thought, the next effect is a new step.
            effect("e3", "file_system.grep", &json!({"pattern": "sow"}), &json!({"status": "running", "outputText": "partial"})),
            entry("m3", "assistant", "model", "Two files need their dates fixing."),
            effect("e4", "file_system.bash", &json!({"command": "date"}), &ok),
            // An answer the harness threw away, and one with nothing in it.
            {"id": "m4", "type": "message", "role": "assistant", "source": "model", "outcome": {"type": "discarded"},
             "content": [{"type": "text", "text": "never shown"}]},
            entry("m5", "assistant", "model", "   "),
            effect("e5", "file_system.bash", &json!({"command": "true"}), &ok),
            entry("m6", "user", "turn_steer", "Leave the peas alone."),
            entry("m7", "tool", "model", "not a role that is read"),
        ]),
        &[],
    )
    .unwrap();
    let shape: Vec<(Role, &str, usize)> = session
        .turns
        .iter()
        .map(|t| (t.role, t.text.as_str(), t.tool_calls.len()))
        .collect();
    use Role::{Assistant, User};
    assert_eq!(
        shape,
        [
            (User, "Sort out the seed catalogue.", 0),
            (Assistant, "", 2),
            (Assistant, "", 1),
            (Assistant, "Two files need their dates fixing.", 1),
            (Assistant, "", 1),
            (User, "Leave the peas alone.", 0),
        ]
    );
    assert_eq!(session.id.as_str(), "5e0f1a2b-3c4d-4e5f-8a9b-0c1d2e3f4a5b");
    assert_eq!(
        session
            .models
            .iter()
            .map(|m| m.as_str())
            .collect::<Vec<_>>(),
        ["devstral-medium-2611"]
    );
    assert_eq!(session.started_at, Some(1_795_300_000.0));
    assert_eq!(session.ended_at, Some(1_795_300_600.5));
    assert_eq!(session.turns[0].ts, Some(1_795_300_100.0));
    let still_running = &session.turns[2].tool_calls[0];
    assert_eq!(
        (
            still_running.kind,
            still_running.status,
            still_running.output_excerpt.as_str()
        ),
        (ToolKind::Search, ToolStatus::Unknown, "partial")
    );
    let whole = serde_json::to_string(&session).unwrap();
    assert!(!whole.contains("never shown") && !whole.contains("system-reminder"));

    // A transcript with nothing said in it is no session at all.
    assert!(unified(&json!([{"id": "n", "type": "notice"}]), &[]).is_none());
    assert!(fuzzing::vibe_unified(b"{\"snapshot\": 7}").is_none());
    assert!(fuzzing::vibe_unified(b"{}").is_none());
    assert!(fuzzing::vibe_unified(b"not json").is_none());
}

#[test]
fn an_effect_says_how_its_tool_ended_and_why() {
    let bash = |state: Value| {
        effect(
            "e",
            "file_system.bash",
            &json!({"command": "make catalogue"}),
            &state,
        )
    };
    let entries = json!([
        entry("m1", "assistant", "model", "Building."),
        // Non-zero is still "completed": only the return code says it failed.
        bash(json!({"status": "completed", "outputText": "", "output": {"type": "success",
            "structured_content": {"returncode": 2, "stdout": "", "stderr": "make: no rule\n"}}})),
        bash(json!({"status": "completed", "outputText": "", "output": {"type": "success",
            "structured_content": {"returncode": null, "timed_out": true, "stdout": "half", "stderr": ""}}})),
        // When the output also arrives as text, the text is what is kept.
        bash(json!({"status": "completed", "outputText": "as text", "output": {"type": "failure",
            "structured_content": {"stdout": "as fields", "stderr": ""}}})),
        bash(json!({"status": "failed", "reason": "sandbox refused the command", "outputText": "partial output"})),
        bash(json!({"status": "failed", "error": {"message": "the shell went away"}})),
        bash(json!({"status": "failed", "outputText": "only what it printed"})),
        bash(json!({"status": "skipped", "approvalSource": "user", "reason": "not now"})),
        bash(json!({"status": "skipped", "approvalSource": "hook", "reason": "blocked by a hook"})),
        bash(json!({"status": "cancelled", "reason": "the turn was stopped"})),
        bash(json!({"status": "pending"})),
        // A background command, and a tool named only by the entry's title.
        effect("p", "process.start", &json!({"command": "npm run dev"}), &json!({"status": "completed", "outputText": "started"})),
        {"id": "t", "type": "effect", "title": "agents.spawn", "detail": {"input": {"description": "Proofread the catalogue"}},
         "state": {"status": "completed", "outputText": "done"}},
        {"id": "u", "type": "effect"},
        // A file tool's result without the text it was asked to write.
        effect("w", "file_system.write_file", &json!({"file_path": "seeds/index.md", "content": "# Seeds and their dates\n"}),
               &json!({"status": "completed", "outputText": "wrote # Seeds and their dates\n to seeds/index.md"})),
    ]);
    let session = unified(&entries, &[]).unwrap();
    assert_eq!(session.turns.len(), 1, "one answer, and everything it did");
    let all = &session.turns[0].tool_calls;
    let seen: Vec<(ToolStatus, Option<i64>, &str)> = all
        .iter()
        .map(|c| (c.status, c.exit_code, c.output_excerpt.as_str()))
        .collect();
    use ToolStatus::{Error, Ok, Unknown};
    assert_eq!(
        seen,
        [
            (Error, Some(2), "make: no rule\n"),
            (Error, None, "command timed out\nhalf"),
            (Error, None, "as text"),
            (Error, None, "sandbox refused the command\npartial output"),
            (Error, None, "the shell went away"),
            (Error, None, "only what it printed"),
            (Error, None, "[declined by the user]\nnot now"),
            (Error, None, "blocked by a hook"),
            (Error, None, "[interrupted]\nthe turn was stopped"),
            (Unknown, None, ""),
            (Ok, None, "started"),
            (Ok, None, "done"),
            (Unknown, None, ""),
            (Ok, None, "wrote [...] to seeds/index.md"),
        ]
    );
    assert_eq!(all[1].error_class, Some(ErrorClass::Timeout));
    assert_eq!(all[6].error_class, Some(ErrorClass::Declined));
    assert_eq!(all[8].error_class, Some(ErrorClass::Interrupted));
    assert_eq!(
        (
            all[10].name.as_str(),
            all[10].kind,
            all[10].input_summary.as_str()
        ),
        ("process.start", ToolKind::Shell, "npm run dev")
    );
    assert_eq!(
        (
            all[11].name.as_str(),
            all[11].kind,
            all[11].input_summary.as_str()
        ),
        ("agents.spawn", ToolKind::Agent, "Proofread the catalogue")
    );
    assert_eq!((all[12].name.as_str(), all[12].kind), ("", ToolKind::Other));
    let written = all[13].file.as_ref().unwrap();
    assert_eq!(written.path.as_str(), "seeds/index.md");
    assert!(written.before.is_none() && written.after.is_some());
}

#[test]
fn the_journals_operations_change_the_transcript_and_the_rest_are_passed_over() {
    let delta = |ops: Value| json!({"type": "projection_delta", "payload": {"delta": ops}});
    let session = unified(
        &json!([
            entry("a", "user", "turn_start", "first"),
            entry("b", "assistant", "model", "second"),
        ]),
        &[
            delta(json!([
                // Replaced under a new id, which is then the one to name it by.
                {"op": "replace_entry", "id": "b", "entry": entry("b2", "assistant", "model", "second, rewritten")},
                {"op": "replace_entry", "id": "b", "entry": entry("lost", "assistant", "model", "no entry has this id now")},
                {"op": "replace_entry", "id": "b2", "entry": entry("", "assistant", "model", "second, rewritten twice")},
                {"op": "replace_entry", "id": "a"},
                {"op": "append_entry", "entry": entry("c", "user", "turn_steer", "third")},
                {"op": "append_entry"},
                {"op": "remove_entry", "id": "nobody"},
                {"op": "reticulate_splines", "id": "a"},
                {"op": "set_envelope"},
                {"op": "set_history_entries", "entries": "not a list"},
            ])),
            // A move to another folder carries a delta of its own.
            json!({"type": "session_relocated", "payload": {"delta": [
                {"op": "append_entry", "entry": entry("d", "assistant", "model", "fourth")},
            ]}}),
            // Records that say nothing of the transcript.
            json!({"type": "projection_delta"}),
            json!({"type": "projection_delta", "payload": {"delta": {"op": "append_entry"}}}),
            json!({"type": "projection_advanced", "payload": {"watermark": 3}}),
            json!({"type": "action_started", "payload": {"delta": [{"op": "remove_entry", "id": "a"}]}}),
        ],
    )
    .unwrap();
    let said: Vec<&str> = session.turns.iter().map(|t| t.text.as_str()).collect();
    assert_eq!(
        said,
        ["first", "second, rewritten twice", "third", "fourth"]
    );

    // An older store's journal replaces the snapshot whole, envelope and all.
    let replaced = unified(
        &json!([entry("a", "user", "turn_start", "first")]),
        &[
            json!({"type": "projection_advanced", "payload": {"snapshot": {
                "session": {"id": "another-id", "updatedAt": 1_795_300_900_000_u64},
                "history": {"entries": [entry("z", "user", "turn_start", "a new beginning")]},
            }}}),
            // One whose history isn't a list changes the envelope alone.
            json!({"type": "projection_advanced", "payload": {"snapshot": {
                "session": {"id": "a-third-id"}, "history": {"entries": null},
            }}}),
        ],
    )
    .unwrap();
    assert_eq!(replaced.turns.len(), 1);
    assert_eq!(replaced.turns[0].text.as_str(), "a new beginning");
    assert_eq!(replaced.id.as_str(), "a-third-id");
    assert_eq!(replaced.started_at, None);
}

const GENERATION: &str = "0000000000000007";
const STORE_ID: &str = "7a8b9c0d-1e2f-4a3b-8c4d-5e6f7a8b9c0d";

/// A Unified store of the smallest kind: a pointer, one generation, its
/// manifest and the snapshot it names, with the entries in the snapshot.
fn store(dir: &Path, manifest: &Value) -> PathBuf {
    let root = dir.join("unified").join(STORE_ID);
    let folder = root.join("generations").join(GENERATION);
    std::fs::create_dir_all(&folder).unwrap();
    let write = |path: PathBuf, value: &Value| std::fs::write(path, value.to_string()).unwrap();
    write(
        root.join("CURRENT"),
        &json!({"generation": GENERATION, "session_id": STORE_ID,
                "store_format": "mistral.vibe.unified-session-store/v1", "store_format_minor": 4}),
    );
    write(folder.join("manifest.json"), manifest);
    write(
        folder.join("projection-state.json"),
        &json!({"snapshot": {"session": {"id": STORE_ID}, "history": {"entries": [
            entry("a", "user", "turn_start", "Sort out the seed catalogue."),
        ]}}}),
    );
    root
}

fn plain_manifest() -> Value {
    json!({"projection_state": {"path": "projection-state.json"}})
}

fn malformed(root: &Path) {
    assert_eq!(
        Vibe.parse_path(&root.join("CURRENT"), &env()).unwrap_err(),
        ParseError::Malformed("Vibe Unified session store")
    );
}

#[test]
fn a_new_store_with_no_meta_file_takes_its_folder_and_model_from_the_runtime_state() {
    let dir = scratch("runtime");
    let mut manifest = plain_manifest();
    manifest["runtime_state"] = json!({"path": "runtime-state.json"});
    let root = store(&dir.0, &manifest);
    let folder = root.join("generations").join(GENERATION);
    let runtime = |facts: Value| {
        std::fs::write(
            folder.join("runtime-state.json"),
            json!({"session_metadata": facts}).to_string(),
        )
        .unwrap();
        let parsed = Vibe.parse_path(&root.join("CURRENT"), &env()).unwrap();
        assert_eq!(parsed.sessions.len(), 1);
        assert!(parsed.consumed > 0);
        clean(parsed.sessions.into_iter().next().unwrap(), 0).0
    };

    let moved = runtime(json!({
        "origin_cwd": "/home/dev/projects/seed-catalogue",
        "cwd": "/home/dev/projects/somewhere-else",
        "active_model": "devstral",
    }));
    assert_eq!(moved.id.as_str(), STORE_ID);
    assert_eq!(moved.project.as_str(), "seed-catalogue");
    assert_eq!(
        moved.models.iter().map(|m| m.as_str()).collect::<Vec<_>>(),
        ["devstral"]
    );
    let stayed = runtime(json!({"cwd": "/home/dev/projects/allotment"}));
    assert_eq!(stayed.project.as_str(), "allotment");
    assert!(stayed.models.is_empty());

    // Vibe's own record wins where it says, and the runtime fills the rest.
    std::fs::write(
        root.join("meta.json"),
        json!({"session_id": "ignored: the pointer names the session",
               "environment": {"working_directory": "/home/dev/projects/from-meta"}})
        .to_string(),
    )
    .unwrap();
    let both = runtime(json!({"cwd": "/home/dev/projects/allotment", "active_model": "devstral"}));
    assert_eq!(both.project.as_str(), "from-meta");
    assert_eq!(
        both.models.iter().map(|m| m.as_str()).collect::<Vec<_>>(),
        ["devstral"]
    );
    assert_eq!(both.id.as_str(), STORE_ID);

    // A runtime state named outside the generation is not opened.
    std::fs::remove_file(root.join("meta.json")).unwrap();
    manifest["runtime_state"] = json!({"path": "../../../../elsewhere.json"});
    std::fs::write(folder.join("manifest.json"), manifest.to_string()).unwrap();
    let parsed = Vibe.parse_path(&root.join("CURRENT"), &env()).unwrap();
    let unnamed = clean(parsed.sessions.into_iter().next().unwrap(), 0).0;
    assert_eq!(unnamed.project.as_str(), "");
}

#[test]
fn pooled_entries_are_read_from_their_chunks_in_the_manifests_order() {
    let dir = scratch("chunks");
    let (first, second) = ("a".repeat(64), "b".repeat(64));
    let mut manifest = plain_manifest();
    manifest["projection_state"]["chunks"] = json!([second, first, second]);
    let root = store(&dir.0, &manifest);
    std::fs::create_dir_all(root.join("chunks")).unwrap();
    let chunk = |name: &str, value: Value| {
        std::fs::write(
            root.join("chunks").join(format!("{name}.json")),
            value.to_string(),
        )
        .unwrap();
    };
    chunk(
        &first,
        json!([entry("m1", "assistant", "model", "from the first chunk")]),
    );
    chunk(
        &second,
        json!([entry("m2", "user", "turn_start", "from the second chunk")]),
    );

    let parsed = Vibe.parse_path(&root.join("CURRENT"), &env()).unwrap();
    let session = clean(parsed.sessions.into_iter().next().unwrap(), 0).0;
    let said: Vec<&str> = session.turns.iter().map(|t| t.text.as_str()).collect();
    // The snapshot's own entry isn't in it: the chunks are the list.
    assert_eq!(
        said,
        [
            "from the second chunk",
            "from the first chunk",
            "from the second chunk"
        ]
    );

    // A chunk that isn't a list of entries, or isn't named by a hash.
    chunk(&first, json!({"entries": []}));
    malformed(&root);
    chunk(&first, json!([]));
    let folder = root.join("generations").join(GENERATION);
    for bad in [json!(["short"]), json!([7]), json!(["g".repeat(64)])] {
        manifest["projection_state"]["chunks"] = bad;
        std::fs::write(folder.join("manifest.json"), manifest.to_string()).unwrap();
        malformed(&root);
    }
    // More chunks than any session has is a manifest gone wrong.
    manifest["projection_state"]["chunks"] = json!(vec![first.as_str(); 4_097]);
    std::fs::write(folder.join("manifest.json"), manifest.to_string()).unwrap();
    malformed(&root);
    // No chunks at all, pooled: an empty transcript, and no session.
    manifest["projection_state"]["chunks"] = json!([]);
    std::fs::write(folder.join("manifest.json"), manifest.to_string()).unwrap();
    let parsed = Vibe.parse_path(&root.join("CURRENT"), &env()).unwrap();
    assert!(parsed.sessions.is_empty());
}

#[test]
fn a_store_with_a_piece_missing_or_of_the_wrong_shape_is_refused_as_malformed() {
    let dir = scratch("pieces");
    let root = store(&dir.0, &plain_manifest());
    let folder = root.join("generations").join(GENERATION);
    let current = std::fs::read_to_string(root.join("CURRENT")).unwrap();
    assert_eq!(
        Vibe.parse_path(&root.join("CURRENT"), &env())
            .unwrap()
            .sessions
            .len(),
        1
    );

    // The snapshot's file with no snapshot in it, then not there at all.
    std::fs::write(folder.join("projection-state.json"), "{\"history\": {}}").unwrap();
    malformed(&root);
    std::fs::write(folder.join("projection-state.json"), "[1, 2]").unwrap();
    malformed(&root);
    std::fs::remove_file(folder.join("projection-state.json")).unwrap();
    malformed(&root);
    // A manifest that names no snapshot, then one that isn't JSON.
    std::fs::write(folder.join("manifest.json"), "{}").unwrap();
    malformed(&root);
    std::fs::write(folder.join("manifest.json"), "{").unwrap();
    malformed(&root);

    // A pointer of another format, or of none, is not Vibe's to read.
    let not_ours = |pointer: &str| {
        std::fs::write(root.join("CURRENT"), pointer).unwrap();
        assert_eq!(
            Vibe.parse_path(&root.join("CURRENT"), &env()).unwrap_err(),
            ParseError::NotThisFormat("Mistral Vibe session")
        );
    };
    not_ours(&current.replace("unified-session-store/v1", "unified-session-store/v2"));
    not_ours("[]");
    not_ours("not json");
    // One with no minor at all can't be said to be old enough to read.
    std::fs::write(
        root.join("CURRENT"),
        current.replace("\"store_format_minor\":4", "\"store_format_minor\":\"4\""),
    )
    .unwrap();
    assert!(matches!(
        Vibe.parse_path(&root.join("CURRENT"), &env()).unwrap_err(),
        ParseError::Unsupported(_)
    ));
    std::fs::remove_file(root.join("CURRENT")).unwrap();
    assert_eq!(
        Vibe.parse_path(&root.join("CURRENT"), &env()).unwrap_err(),
        ParseError::NotThisFormat("Mistral Vibe session")
    );
}

#[test]
fn files_read_from_where_vibe_keeps_them_are_checked_like_any_upload() {
    let dir = scratch("paths");
    let session = dir.0.join("session_20261122_090000_ab12cd34");
    std::fs::create_dir_all(&session).unwrap();
    let log = session.join("messages.jsonl");

    // Lines that aren't messages, under the name messages have.
    std::fs::write(
        &log,
        jsonl(&[json!({"type": "user", "message": {"content": PLANTED[0]}})]),
    )
    .unwrap();
    let error = Vibe.parse_path(&log, &env()).unwrap_err();
    assert_eq!(error, ParseError::NotThisFormat("Mistral Vibe session"));
    none_planted(&format!("{error} {error:?}"));
    std::fs::write(&log, "").unwrap();
    assert_eq!(
        Vibe.parse_path(&log, &env()).unwrap_err(),
        ParseError::NotThisFormat("Mistral Vibe session")
    );
    assert_eq!(
        Vibe.parse_path(&session.join("gone").join("messages.jsonl"), &env())
            .unwrap_err(),
        ParseError::Unreadable
    );

    // With a meta.json that isn't an object, the folder's name is the id.
    std::fs::write(&log, jsonl(&[user("Sort out the seed catalogue.")])).unwrap();
    std::fs::write(session.join("meta.json"), "[]").unwrap();
    let parsed = Vibe.parse_path(&log, &env()).unwrap();
    let read = clean(parsed.sessions.into_iter().next().unwrap(), 0).0;
    assert_eq!(read.id.as_str(), "session_20261122_090000_ab12cd34");

    // Any other name is read as an upload of it would be.
    let single = dir.0.join("session_20260110_090000_ab12cd34.json");
    std::fs::write(
        &single,
        json!({"metadata": {"session_id": "from-the-file"}, "messages": [user("One file.")]})
            .to_string(),
    )
    .unwrap();
    let parsed = Vibe.parse_path(&single, &env()).unwrap();
    assert_eq!(
        clean(parsed.sessions.into_iter().next().unwrap(), 0)
            .0
            .id
            .as_str(),
        "from-the-file"
    );
    assert_eq!(
        Vibe.parse_path(&dir.0.join("gone.json"), &env())
            .unwrap_err(),
        ParseError::Unreadable
    );

    // Only a 2.x folder with its meta.json is listed, and hidden files aren't.
    std::fs::write(dir.0.join(".hidden.json"), "{}").unwrap();
    let bare = dir.0.join("session_without_meta");
    std::fs::create_dir_all(&bare).unwrap();
    std::fs::write(bare.join("messages.jsonl"), jsonl(&[user("x")])).unwrap();
    assert_eq!(Vibe.files(&dir.0), [single, log]);
}

#[test]
fn a_save_folder_setting_that_says_nothing_leaves_the_default() {
    let dir = scratch("config");
    let home = dir.0.join("vibe-home");
    std::fs::create_dir_all(&home).unwrap();
    let home_text = home.to_str().unwrap();
    let roots = |vars: &[(&str, &str)]| Vibe.roots(&Env::new("/home/dev", vars));
    let default = home.join("logs/session");

    for config in [
        "[session_logging]\nsave_dir = \"   \"\n",
        "[session_logging]\nsave_dir = 7\n",
        "[session_logging]\nenabled = true\n",
        "save_dir = \"/not/in/its/table\"\n",
        "this is not toml [",
    ] {
        std::fs::write(home.join("config.toml"), config).unwrap();
        assert_eq!(
            roots(&[("VIBE_HOME", home_text)]),
            std::slice::from_ref(&default),
            "{config}"
        );
    }
    std::fs::write(home.join("config.toml"), [0xff, 0xfe, 0xfd]).unwrap();
    assert_eq!(
        roots(&[("VIBE_HOME", home_text)]),
        std::slice::from_ref(&default)
    );
    // A config file far larger than any real one is not read for a setting.
    let mut huge = b"[session_logging]\nsave_dir = \"/from/a/huge/file\"\n".to_vec();
    huge.resize(1024 * 1024 + 1, b'\n');
    std::fs::write(home.join("config.toml"), &huge).unwrap();
    assert_eq!(roots(&[("VIBE_HOME", home_text)]), [default]);

    // A folder under the home folder is written with a tilde.
    std::fs::write(
        home.join("config.toml"),
        "[session_logging]\nsave_dir = \"~/vibe-sessions\"\n",
    )
    .unwrap();
    assert_eq!(
        roots(&[("VIBE_HOME", home_text)]),
        [PathBuf::from("/home/dev/vibe-sessions")]
    );
}

#[test]
fn credentials_in_any_of_these_shapes_stop_at_the_gate() {
    let from_messages = messages(&[
        calling(
            "b1",
            "bash",
            &json!({"command": format!("curl -u dev:{} https://seeds.example", PLANTED[0])}),
        ),
        json!({"role": "tool", "content": "", "name": "bash", "tool_call_id": "b1",
               "tool_result": {"output": {"returncode": 0, "stdout": format!("token={}", PLANTED[1]), "stderr": ""}}}),
        result(
            "gone",
            "bash",
            &format!(
                "<tool_error>leaked {}\nReturn code: 1</tool_error>",
                PLANTED[0]
            ),
        ),
        calling(
            "o1",
            "todo",
            &json!({"item": format!("rotate {}", PLANTED[1])}),
        ),
    ]);
    none_planted(&serde_json::to_string(&from_messages).unwrap());

    let from_store = unified(
        &json!([
            entry("m1", "user", "turn_start", &format!("the key is {}", PLANTED[0])),
            effect("e1", "file_system.bash", &json!({"command": "env"}),
                   &json!({"status": "failed", "reason": format!("refused: {}", PLANTED[1]), "outputText": format!("KEY={}", PLANTED[0])})),
            effect("e2", "mcp.vault.read", &json!({"name": PLANTED[1]}), &json!({"status": "running"})),
        ]),
        &[],
    )
    .unwrap();
    assert_eq!(from_store.turns.len(), 2);
    none_planted(&serde_json::to_string(&from_store).unwrap());
}
