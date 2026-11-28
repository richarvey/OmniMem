//! The Codex adapter over the line shapes its fixture has none of: the
//! older shell tools, searches, MCP calls, results with no call to belong
//! to, and logs cut where nothing can be carried on from.
//!
//! Every line here is built by hand from the shapes the adapter's module
//! comment lists (the types in Codex's source), with made-up content. Like
//! the fixture, none of it has been compared with a rollout a real install
//! wrote.

mod common;

use common::{PLANTED, none_planted, read};
use omnimem_transcripts::{
    Adapter, Codex, ErrorClass, Input, ParseError, Role, Session, ToolCall, ToolKind, ToolStatus,
};
use serde_json::{Value, json};

const ID: &str = "01b2c3d4-e5f6-7a8b-9c0d-1e2f3a4b5c6d";

/// A rollout from its lines, each given a time a second after the last. A
/// paginated one numbers them too.
fn rollout(paginated: bool, lines: &[Value]) -> Vec<u8> {
    let mut out = Vec::new();
    for (n, line) in lines.iter().enumerate() {
        let mut line = line.clone();
        line["timestamp"] = json!(format!("2026-11-21T09:{:02}:{:02}.000Z", n / 60, n % 60));
        if paginated {
            line["ordinal"] = json!(n);
        }
        out.extend_from_slice(line.to_string().as_bytes());
        out.push(b'\n');
    }
    out
}

fn meta() -> Value {
    json!({"type": "session_meta", "payload": {
        "id": ID,
        "timestamp": "2026-11-21T08:59:58.000Z",
        "cwd": "/home/dev/projects/kiln-notes",
        "cli_version": "0.100.0",
    }})
}

fn item(payload: Value) -> Value {
    json!({"type": "response_item", "payload": payload})
}

fn event(payload: Value) -> Value {
    json!({"type": "event_msg", "payload": payload})
}

fn said(text: &str) -> Value {
    event(json!({"type": "user_message", "message": text}))
}

fn call(name: &str, call_id: &str, arguments: &Value) -> Value {
    item(json!({
        "type": "function_call",
        "name": name,
        "call_id": call_id,
        "arguments": arguments.to_string(),
    }))
}

fn output(call_id: &str, text: &str) -> Value {
    item(json!({"type": "function_call_output", "call_id": call_id, "output": text}))
}

/// Read a legacy rollout: the session's meta line, a prompt, then `lines`.
fn legacy(lines: &[Value]) -> Session {
    let mut all = vec![meta(), said("Tidy the firing log.")];
    all.extend_from_slice(lines);
    read(&Codex, "rollout.jsonl", &rollout(false, &all)).0
}

/// Every call the session made, in order.
fn calls(session: &Session) -> Vec<&ToolCall> {
    session
        .turns
        .iter()
        .flat_map(|turn| turn.tool_calls.iter())
        .collect()
}

#[test]
fn each_generation_of_shell_tool_reads_as_a_shell_command() {
    let session = legacy(&[
        call("shell_command", "c1", &json!({"command": "ls firings"})),
        output(
            "c1",
            "Exit code: 0\nWall time: 0.1 seconds\nOutput:\nmay.csv\n",
        ),
        call("shell", "c2", &json!({"command": ["ls", "-la", "firings"]})),
        output("c2", r#"{"output":"total 0\n","metadata":{"exit_code":0}}"#),
        call(
            "container.exec",
            "c3",
            &json!({"command": ["/bin/bash", "-lc", "wc -l firings/may.csv"]}),
        ),
        output(
            "c3",
            r#"{"output":"wc: no such file\n","metadata":{"exit_code":1}}"#,
        ),
        // A model with a shell of its own: the id is the call's own.
        item(json!({
            "type": "local_shell_call",
            "id": "ls-1",
            "status": "completed",
            "action": {"type": "exec", "command": ["bash", "-c", "cat firings/may.csv"]},
        })),
        output(
            "ls-1",
            "Exit code: 2\nOutput:\ncat: firings/may.csv: No such file or directory\n",
        ),
        item(json!({
            "type": "local_shell_call",
            "call_id": "ls-2",
            "id": "ignored-when-there-is-a-call-id",
            "action": {"type": "exec", "command": "pwd"},
        })),
        output("ls-2", "/home/dev/projects/kiln-notes\n"),
        // Typing into a command that is still running.
        call(
            "write_stdin",
            "c4",
            &json!({"session_id": 7, "chars": "y\n"}),
        ),
        output(
            "c4",
            "Wall time: 1.0 seconds\nProcess running with session ID 7\nOutput:\n",
        ),
    ]);
    let calls = calls(&session);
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
    use ToolKind::Shell;
    use ToolStatus::{Error, Ok};
    assert_eq!(
        seen,
        [
            ("shell_command", Shell, "ls firings", Ok, Some(0)),
            ("shell", Shell, "ls -la firings", Ok, Some(0)),
            (
                "container.exec",
                Shell,
                "wc -l firings/may.csv",
                Error,
                Some(1)
            ),
            ("local_shell", Shell, "cat firings/may.csv", Error, Some(2)),
            ("local_shell", Shell, "pwd", Ok, None),
            ("write_stdin", Shell, "y\n", Ok, None),
        ]
    );
    // The output is the command's own, without the header before it.
    assert_eq!(calls[0].output_excerpt.as_str(), "may.csv\n");
    assert_eq!(calls[2].output_excerpt.as_str(), "wc: no such file\n");
    assert_eq!(calls[3].error_class, Some(ErrorClass::NotFound));
    assert_eq!(calls[5].output_excerpt.as_str(), "");
    // Each result ends the answer it belonged to: a turn a call.
    let roles: Vec<Role> = session.turns.iter().map(|t| t.role).collect();
    assert_eq!(roles.len(), 7);
    assert_eq!(roles[0], Role::User);
    assert!(roles[1..].iter().all(|r| *r == Role::Assistant));
}

#[test]
fn a_patch_run_through_the_shell_tool_is_a_file_change() {
    let patch = "*** Begin Patch\n*** Add File: firings/june.csv\n+cone,hours\n+6,9\n*** End Patch";
    let session = legacy(&[
        call("shell", "p1", &json!({"command": ["apply_patch", patch]})),
        event(json!({"type": "patch_apply_end", "call_id": "p1", "success": true})),
        output(
            "p1",
            "Success. Updated the following files:\nA firings/june.csv\n",
        ),
        // The same patch as a function with an `input` argument, refused.
        call("apply_patch", "p2", &json!({"input": patch})),
        event(json!({"type": "patch_apply_end", "call_id": "p2", "success": false})),
        output("p2", "the file is already there\n"),
        // And one the person turned down.
        call("apply_patch", "p3", &json!({"input": patch})),
        event(json!({"type": "patch_apply_end", "call_id": "p3", "status": "declined"})),
        output("p3", "patch rejected by user"),
    ]);
    let calls = calls(&session);
    assert_eq!(calls.len(), 3);
    for call in &calls {
        assert_eq!(call.name.as_str(), "apply_patch");
        assert_eq!(call.kind, ToolKind::Write);
        assert_eq!(call.input_summary.as_str(), "firings/june.csv");
        let change = call.file.as_ref().unwrap();
        assert_eq!(change.path.as_str(), "firings/june.csv");
        assert!(change.before.is_none() && change.after.is_some());
    }
    assert_eq!(calls[0].status, ToolStatus::Ok);
    // What the end event said stands, whatever the result's text reads as.
    assert_eq!(calls[1].status, ToolStatus::Error);
    assert_eq!(calls[2].status, ToolStatus::Error);
    assert_eq!(calls[2].error_class, Some(ErrorClass::Declined));
    let whole = serde_json::to_string(&session).unwrap();
    assert!(!whole.contains("cone,hours"), "a patch's content was kept");
}

#[test]
fn searches_have_no_result_line_and_say_themselves_how_they_ended() {
    let session = legacy(&[
        item(json!({
            "type": "web_search_call",
            "status": "completed",
            "action": {"type": "search", "query": "cone 6 firing schedule"},
        })),
        item(json!({
            "type": "web_search_call",
            "status": "failed",
            "action": {"type": "open_page", "url": "https://kiln.example/schedules"},
        })),
        item(json!({
            "type": "web_search_call",
            "status": "in_progress",
            "action": {"type": "search", "queries": ["slow cool", "crystal glaze", 7]},
        })),
        item(json!({
            "type": "web_search_call",
            "action": {"type": "find_in_page", "url": "https://kiln.example/glossary", "pattern": "soak"},
        })),
        // A search with nothing said of what it did.
        item(json!({"type": "web_search_call", "status": "completed"})),
        // The tool search has a result line of its own, by call id.
        item(
            json!({"type": "tool_search_call", "call_id": "t1", "arguments": {"query": "calendar"}}),
        ),
        item(
            json!({"type": "tool_search_output", "call_id": "t1", "status": "completed", "tools": []}),
        ),
        item(json!({"type": "tool_search_call", "call_id": "t2", "arguments": {"query": "kiln"}})),
        item(json!({"type": "tool_search_output", "call_id": "t2", "status": "failed"})),
        // One with no arguments at all, and a result for a search never made.
        item(json!({"type": "tool_search_call", "call_id": "t3"})),
        item(json!({"type": "tool_search_output", "call_id": "t9", "status": "failed"})),
    ]);
    let seen: Vec<(&str, ToolKind, &str, ToolStatus)> = calls(&session)
        .iter()
        .map(|c| (c.name.as_str(), c.kind, c.input_summary.as_str(), c.status))
        .collect();
    use ToolKind::{Fetch, Search};
    use ToolStatus::{Error, Ok, Unknown};
    assert_eq!(
        seen,
        [
            ("web_search", Search, "cone 6 firing schedule", Ok),
            ("web_search", Fetch, "https://kiln.example/schedules", Error),
            ("web_search", Search, "slow cool\ncrystal glaze", Unknown),
            (
                "web_search",
                Fetch,
                "https://kiln.example/glossary",
                Unknown
            ),
            ("web_search", Search, "", Ok),
            ("tool_search", Search, r#"{"query":"calendar"}"#, Ok),
            ("tool_search", Search, r#"{"query":"kiln"}"#, Error),
            ("tool_search", Search, "", Unknown),
        ]
    );
    // Five searches in one answer, then each tool search's result ends one.
    assert_eq!(session.turns[1].tool_calls.len(), 6);
    assert_eq!(session.turns.len(), 4);
}

#[test]
fn other_tools_are_kept_by_name_with_their_arguments_as_they_came() {
    let session = legacy(&[
        call("view_image", "v1", &json!({"path": "photos/shelf-3.jpg"})),
        output("v1", "attached"),
        call(
            "spawn_agent",
            "a1",
            &json!({"message": "Check the glaze notes for typos"}),
        ),
        output("a1", "started"),
        call(
            "send_input",
            "a2",
            &json!({"id": "agent-1", "message": "Only the June page"}),
        ),
        output("a2", "sent"),
        call(
            "mcp__calendar__list_events",
            "m1",
            &json!({"month": "june", "limit": 5}),
        ),
        event(
            json!({"type": "mcp_tool_call_end", "call_id": "m1", "result": {"Ok": {"content": [], "isError": false}}}),
        ),
        output("m1", "[]"),
        call(
            "mcp__calendar__add_event",
            "m2",
            &json!({"title": "Glaze firing"}),
        ),
        event(
            json!({"type": "mcp_tool_call_end", "call_id": "m2", "result": {"Ok": {"content": [], "isError": true}}}),
        ),
        output("m2", "no such calendar"),
        call("mcp__calendar__remove_event", "m3", &json!({"id": 4})),
        event(
            json!({"type": "mcp_tool_call_end", "call_id": "m3", "result": {"Err": "the server went away"}}),
        ),
        output("m3", "the server went away"),
        // Arguments that aren't JSON are kept as the text they were.
        item(
            json!({"type": "function_call", "name": "update_plan", "call_id": "u1", "arguments": "step one, then two"}),
        ),
        output("u1", "ok"),
        // A freeform tool's input is text, never JSON.
        item(
            json!({"type": "custom_tool_call", "name": "notebook", "call_id": "n1", "input": "remember the cone packs"}),
        ),
        item(json!({"type": "custom_tool_call_output", "call_id": "n1", "output": "noted"})),
    ]);
    let seen: Vec<(&str, ToolKind, &str, ToolStatus)> = calls(&session)
        .iter()
        .map(|c| (c.name.as_str(), c.kind, c.input_summary.as_str(), c.status))
        .collect();
    use ToolKind::{Agent, Other, Read};
    use ToolStatus::{Error, Ok};
    assert_eq!(
        seen,
        [
            ("view_image", Read, "photos/shelf-3.jpg", Ok),
            ("spawn_agent", Agent, "Check the glaze notes for typos", Ok),
            ("send_input", Agent, "Only the June page", Ok),
            (
                "mcp__calendar__list_events",
                Other,
                r#"{"month":"june","limit":5}"#,
                Ok
            ),
            (
                "mcp__calendar__add_event",
                Other,
                r#"{"title":"Glaze firing"}"#,
                Error
            ),
            ("mcp__calendar__remove_event", Other, r#"{"id":4}"#, Error),
            ("update_plan", Other, "step one, then two", Ok),
            ("notebook", Other, "remember the cone packs", Ok),
        ]
    );
    assert_eq!(calls(&session)[7].output_excerpt.as_str(), "noted");
}

#[test]
fn a_result_in_parts_is_joined_and_one_cut_short_by_the_person_is_interrupted() {
    let session = legacy(&[
        call(
            "shell_command",
            "c1",
            &json!({"command": "python fit_curve.py"}),
        ),
        item(
            json!({"type": "function_call_output", "call_id": "c1", "output": [
                {"type": "input_text", "text": "fitting 40 points"},
                {"type": "input_image", "image_url": "data:image/png;base64,AAAA"},
                {"type": "input_text", "text": "residual 0.02"},
            ]}),
        ),
        call("shell_command", "c2", &json!({"command": "sleep 600"})),
        output("c2", "waiting\naborted by user after 12.4s"),
        call("shell_command", "c3", &json!({"command": "make all"})),
        output("c3", "aborted before dispatch"),
        call("shell_command", "c4", &json!({"command": "rm -rf firings"})),
        output("c4", "exec command rejected by user"),
        // A result that is neither text nor parts reads as no output.
        call("shell_command", "c5", &json!({"command": "true"})),
        item(json!({"type": "function_call_output", "call_id": "c5", "output": {"content": "x"}})),
        // With an exit code in it, the same sentence is just output.
        call(
            "shell_command",
            "c6",
            &json!({"command": "echo aborted by user"}),
        ),
        output("c6", "Exit code: 0\nOutput:\naborted by user\n"),
    ]);
    let calls = calls(&session);
    assert_eq!(
        calls[0].output_excerpt.as_str(),
        "fitting 40 points\nresidual 0.02"
    );
    assert_eq!(calls[0].status, ToolStatus::Ok);
    for interrupted in [calls[1], calls[2]] {
        assert_eq!(interrupted.status, ToolStatus::Error);
        assert_eq!(interrupted.error_class, Some(ErrorClass::Interrupted));
        assert!(
            interrupted
                .output_excerpt
                .as_str()
                .starts_with("[interrupted]")
        );
    }
    assert_eq!(calls[3].error_class, Some(ErrorClass::Declined));
    assert_eq!(
        (calls[4].status, calls[4].output_excerpt.as_str()),
        (ToolStatus::Ok, "")
    );
    assert_eq!(
        (calls[5].status, calls[5].exit_code, calls[5].error_class),
        (ToolStatus::Ok, Some(0), None)
    );
}

#[test]
fn a_result_with_no_call_in_reach_is_kept_as_a_turn_of_its_own() {
    let session = legacy(&[
        // The call is in what a fork inherited, or before where a read began.
        output("gone-1", "Exit code: 3\nOutput:\nstale lock\n"),
        // A call whose turn ended before its result came isn't waiting any more.
        call(
            "shell_command",
            "late",
            &json!({"command": "make glaze-chart"}),
        ),
        event(json!({"type": "task_complete", "last_agent_message": "Stopped."})),
        output("late", "chart written"),
    ]);
    let roles: Vec<Role> = session.turns.iter().map(|t| t.role).collect();
    assert_eq!(roles, [Role::User, Role::Tool, Role::Assistant, Role::Tool]);
    let orphan = &session.turns[1].tool_calls[0];
    assert_eq!(orphan.name.as_str(), "");
    assert_eq!(orphan.kind, ToolKind::Other);
    assert_eq!(orphan.output_excerpt.as_str(), "stale lock\n");
    assert_eq!(
        (orphan.status, orphan.exit_code),
        (ToolStatus::Error, Some(3))
    );
    assert!(session.turns[1].ts.is_some());
    // The call that never got its result says nothing of how it ended.
    assert_eq!(session.turns[2].tool_calls[0].status, ToolStatus::Unknown);
    assert_eq!(
        session.turns[3].tool_calls[0].output_excerpt.as_str(),
        "chart written"
    );
}

#[test]
fn in_a_paginated_rollout_the_item_says_how_an_mcp_call_or_a_command_ended() {
    let completed = |item: Value| event(json!({"type": "item_completed", "item": item}));
    let lines = [
        meta(),
        // Not the person's words in this shape: only a UserMessage item is.
        said("a legacy event in a paginated file"),
        completed(json!({"type": "UserMessage", "id": "u1", "content": [
            {"type": "text", "text": "What is on the calendar for June?"},
            {"type": "image", "image_url": "data:image/png;base64,AAAA"},
            {"type": "text", "text": "And add the glaze firing."},
        ]})),
        call(
            "mcp__calendar__list_events",
            "m1",
            &json!({"month": "june"}),
        ),
        completed(
            json!({"type": "McpToolCall", "id": "m1", "status": "completed", "result": {"content": [], "isError": false}}),
        ),
        output("m1", "[]"),
        call(
            "mcp__calendar__add_event",
            "m2",
            &json!({"title": "Glaze firing"}),
        ),
        completed(
            json!({"type": "McpToolCall", "id": "m2", "status": "completed", "result": {"content": [], "isError": true}}),
        ),
        output("m2", "no such calendar"),
        call(
            "mcp__calendar__add_event",
            "m3",
            &json!({"title": "Glaze firing"}),
        ),
        completed(
            json!({"type": "McpToolCall", "id": "m3", "status": "failed", "error": {"message": "timed out"}}),
        ),
        output("m3", "timed out"),
        call(
            "mcp__calendar__add_event",
            "m4",
            &json!({"title": "Glaze firing"}),
        ),
        completed(
            json!({"type": "McpToolCall", "id": "m4", "status": "completed", "error": {"message": "refused"}}),
        ),
        output("m4", "refused"),
        // Still running says nothing yet, and the result's text is read.
        call(
            "mcp__calendar__add_event",
            "m5",
            &json!({"title": "Glaze firing"}),
        ),
        completed(json!({"type": "McpToolCall", "id": "m5", "status": "in_progress"})),
        output("m5", "added"),
        call("exec_command", "c1", &json!({"cmd": "make chart"})),
        completed(
            json!({"type": "CommandExecution", "id": "c1", "status": "in_progress", "exit_code": null}),
        ),
        completed(
            json!({"type": "CommandExecution", "id": "c1", "status": "failed", "exit_code": 2, "aggregated_output": "make: no rule\n"}),
        ),
        // The turn ends with no result line: what the item kept is the output.
        event(json!({"type": "turn_complete"})),
        call(
            "apply_patch",
            "p1",
            &json!({"input": "*** Begin Patch\n*** Delete File: old.csv\n*** End Patch"}),
        ),
        completed(json!({"type": "FileChange", "id": "p1", "status": "declined"})),
        output("p1", "patch rejected by user"),
        // An event with no item, and one for a call nobody made.
        event(json!({"type": "item_completed"})),
        completed(json!({"type": "McpToolCall", "id": "nobody", "status": "failed"})),
        completed(json!({"type": "AgentMessage", "id": "a1", "content": []})),
    ];
    let (session, _) = read(&Codex, "rollout.jsonl", &rollout(true, &lines));
    assert_eq!(session.turns[0].role, Role::User);
    assert_eq!(
        session.turns[0].text.as_str(),
        "What is on the calendar for June?\n\nAnd add the glaze firing."
    );
    assert_eq!(
        session
            .turns
            .iter()
            .filter(|t| t.role == Role::User)
            .count(),
        1
    );
    let calls = calls(&session);
    let statuses: Vec<ToolStatus> = calls.iter().map(|c| c.status).collect();
    use ToolStatus::{Error, Ok};
    assert_eq!(statuses, [Ok, Error, Error, Error, Ok, Error, Error]);
    let command = calls[5];
    assert_eq!(command.exit_code, Some(2));
    assert_eq!(command.output_excerpt.as_str(), "make: no rule\n");
    assert_eq!(calls[6].error_class, Some(ErrorClass::Declined));
}

#[test]
fn lines_that_say_nothing_of_the_conversation_change_nothing() {
    let quiet = legacy(&[]);
    let noisy = {
        let lines = [
            meta(),
            // History copied in from another thread names another session.
            json!({"type": "session_meta", "payload": {"id": "another-thread", "cwd": "/somewhere/else"}}),
            json!({"type": "turn_context", "payload": {"model": "gpt-5.2-codex", "cwd": "/somewhere/else"}}),
            json!({"type": "turn_context", "payload": {"model": "gpt-5.2-codex"}}),
            json!({"type": "turn_context", "payload": {"model": ""}}),
            said("Tidy the firing log."),
            said("   "),
            // No payload, a kind this doesn't read, and the model's own working.
            json!({"type": "event_msg"}),
            json!({"type": "compacted", "payload": {"message": "earlier turns"}}),
            item(
                json!({"type": "reasoning", "summary": [{"type": "summary_text", "text": "thinking"}]}),
            ),
            item(
                json!({"type": "message", "role": "developer", "content": [{"type": "input_text", "text": "rules"}]}),
            ),
            item(
                json!({"type": "message", "role": "user", "content": [{"type": "input_text", "text": "<environment_context>"}]}),
            ),
            item(
                json!({"type": "message", "role": "assistant", "content": [{"type": "output_text", "text": "  "}]}),
            ),
            item(json!({"type": "message", "role": "assistant"})),
            event(json!({"type": "token_count", "info": null})),
            event(
                json!({"type": "item_completed", "item": {"type": "UserMessage", "id": "u", "content": [{"type": "text", "text": "a paginated item in a legacy file"}]}}),
            ),
        ];
        read(&Codex, "rollout.jsonl", &rollout(false, &lines)).0
    };
    assert_eq!(noisy.id.as_str(), ID);
    assert_eq!(noisy.project.as_str(), "kiln-notes");
    assert_eq!(
        noisy.models.iter().map(|m| m.as_str()).collect::<Vec<_>>(),
        ["gpt-5.2-codex"]
    );
    assert_eq!(noisy.turns.len(), 1);
    assert_eq!(noisy.turns[0].text, quiet.turns[0].text);
    assert!(quiet.models.is_empty());
    // The start is the session's own, the end its last line's.
    assert_eq!(noisy.started_at, quiet.started_at);
    assert!(noisy.ended_at > quiet.ended_at);
}

#[test]
fn a_file_with_no_session_line_takes_its_id_from_its_name_and_its_folder_from_the_turn() {
    let lines = [
        json!({"type": "turn_context", "payload": {"model": "gpt-5.2-codex", "cwd": "/home/dev/projects/kiln-notes"}}),
        said("Carry on from yesterday."),
        item(json!({"type": "message", "role": "assistant", "content": [
            {"type": "output_text", "text": "Picking up at the June page."},
            {"type": "refusal", "refusal": "not text"},
            {"type": "text", "text": "Two entries left."},
        ]})),
    ];
    let bytes = rollout(false, &lines);
    let name = format!("/x/sessions/2026/11/21/rollout-2026-11-21T09-00-00-{ID}.jsonl");
    // With no session line first it is still recognised, a little less surely.
    assert_eq!(Codex.detect(&Input::whole(&name, &bytes)), 80);
    let (session, _) = read(&Codex, &name, &bytes);
    assert_eq!(session.id.as_str(), ID);
    assert_eq!(session.project.as_str(), "kiln-notes");
    assert_eq!(session.client_version.as_str(), "");
    assert_eq!(
        session.turns[1].text.as_str(),
        "Picking up at the June page.\n\nTwo entries left."
    );
    // Under a name that says nothing, there is no id to give.
    let (unnamed, _) = read(&Codex, "upload.jsonl", &bytes);
    assert_eq!(unnamed.id.as_str(), "");
}

#[test]
fn a_growing_log_with_nowhere_safe_to_stop_is_left_for_the_next_read() {
    // The model has made a call and its result hasn't been written yet.
    let waiting = rollout(
        false,
        &[call(
            "shell_command",
            "c1",
            &json!({"command": "make chart"}),
        )],
    );
    let growing = |bytes: &[u8]| {
        Codex
            .parse(&Input {
                name: "rollout.jsonl",
                bytes,
                offset: 0,
                head: bytes,
                settled: false,
            })
            .unwrap()
    };
    let parsed = growing(&waiting);
    assert!(parsed.sessions.is_empty());
    assert_eq!(
        parsed.consumed, 0,
        "nothing is taken until it can be carried on"
    );

    // Settled, the same bytes are the whole of it: a call with no result.
    let settled = Codex
        .parse(&Input::whole("rollout.jsonl", &waiting))
        .unwrap();
    assert_eq!(settled.consumed as usize, waiting.len());
    assert_eq!(settled.sessions.len(), 1);

    // Nothing at all is not an error either way.
    let empty = growing(b"");
    assert!(empty.sessions.is_empty());
    assert_eq!((empty.consumed, empty.skipped), (0, 0));
    // And lines with the envelope but no turns give no session.
    let only_meta = rollout(false, &[meta()]);
    let parsed = Codex
        .parse(&Input::whole("rollout.jsonl", &only_meta))
        .unwrap();
    assert!(parsed.sessions.is_empty());
    assert_eq!(parsed.consumed as usize, only_meta.len());
}

#[test]
fn bytes_that_only_start_like_a_compressed_rollout_are_not_one() {
    // The four bytes a zstd frame starts with, then nothing a frame has.
    let mut bytes = vec![0x28, 0xb5, 0x2f, 0xfd];
    bytes.extend_from_slice(PLANTED[0].as_bytes());
    assert_eq!(
        Codex.detect(&Input::whole("rollout-x.jsonl.zst", &bytes)),
        0
    );
    let parsed = Codex
        .parse(&Input::whole("rollout-x.jsonl.zst", &bytes))
        .unwrap();
    assert!(parsed.sessions.is_empty());
    assert_eq!(parsed.consumed as usize, bytes.len());

    // A compressed file of something else is refused as the plain one is,
    // and without a word of what was in it.
    let other = zstd::encode_all(format!("token {}\nmore\n", PLANTED[1]).as_bytes(), 3).unwrap();
    let error = Codex
        .parse(&Input::whole("rollout-x.jsonl.zst", &other))
        .unwrap_err();
    assert_eq!(error, ParseError::NotThisFormat("Codex rollout JSONL"));
    none_planted(&format!("{error} {error:?}"));
}

#[test]
fn credentials_in_any_of_these_shapes_stop_at_the_gate() {
    let session = legacy(&[
        call(
            "shell_command",
            "c1",
            &json!({"command": format!("curl -H 'Authorization: Bearer {}' https://kiln.example", PLANTED[0])}),
        ),
        item(
            json!({"type": "function_call_output", "call_id": "c1", "output": [
                {"type": "input_text", "text": format!("token={}", PLANTED[1])},
            ]}),
        ),
        item(
            json!({"type": "web_search_call", "status": "completed", "action": {"type": "search", "query": format!("what is {}", PLANTED[1])}}),
        ),
        output(
            "nobody",
            &format!("Exit code: 1\nOutput:\nleaked {}\n", PLANTED[0]),
        ),
        item(
            json!({"type": "custom_tool_call", "name": "notebook", "call_id": "n1", "input": format!("key {}", PLANTED[0])}),
        ),
    ]);
    assert_eq!(calls(&session).len(), 4);
    none_planted(&serde_json::to_string(&session).unwrap());
}
