//! The Copilot adapter over the shapes its fixtures have none of: every
//! tool it knows by name, calls it can only describe from VS Code's own
//! summary, each way a call can end, the response parts that are and aren't
//! words, and mutation logs that stop making sense part way.
//!
//! Everything here is built by hand from the shapes the adapter's module
//! comment lists (the types in VS Code's source), with made-up content. Like
//! the fixtures, none of it has been compared with a file a real install
//! wrote.

mod common;

use std::path::PathBuf;
use std::sync::atomic::{AtomicUsize, Ordering};

use common::{PLANTED, clean, none_planted, read};
use omnimem_transcripts::{
    Adapter, Copilot, Env, ErrorClass, Input, ParseError, Role, Session, ToolCall, ToolKind,
    ToolStatus,
};
use serde_json::{Value, json};

const SESSION: &str = "c0ffee00-1a2b-4c3d-8e4f-5a6b7c8d9e0f";
const NOT_OURS: ParseError = ParseError::NotThisFormat("VS Code chat session");

struct Scratch(PathBuf);

impl Drop for Scratch {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

fn scratch(name: &str) -> Scratch {
    static NEXT: AtomicUsize = AtomicUsize::new(0);
    let dir = std::env::temp_dir().join(format!(
        "omnimem-copilot-shapes-{name}-{}-{}",
        std::process::id(),
        NEXT.fetch_add(1, Ordering::Relaxed)
    ));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    Scratch(dir)
}

/// A flat session file holding `requests`.
fn flat(requests: Value) -> Value {
    json!({
        "version": 3,
        "requesterUsername": "dev",
        "responderUsername": "GitHub Copilot",
        "sessionId": SESSION,
        "creationDate": 1_795_400_000_000_u64,
        "requests": requests,
    })
}

fn session_of(state: &Value) -> Session {
    read(&Copilot, "chat.json", state.to_string().as_bytes()).0
}

/// One request: what the person typed, the response's parts, and what the
/// model asked each tool for (call id, then its arguments).
fn request(said: &str, response: Value, asked: &[(&str, Value)]) -> Value {
    let tool_calls: Vec<Value> = asked
        .iter()
        .map(
            |(id, arguments)| json!({"id": id, "name": "tool", "arguments": arguments.to_string()}),
        )
        .collect();
    json!({
        "requestId": "request_1",
        "message": {"text": said},
        "timestamp": 1_795_400_010_000_u64,
        "response": response,
        "result": {"metadata": {"toolCallRounds": [{"toolCalls": tool_calls}]}},
        "modelId": "copilot/gpt-5.2",
        "agent": {"id": "github.copilot.editsAgent", "extensionVersion": "0.76.0"},
    })
}

/// A tool invocation part, with whatever else the test says of it.
fn invocation(tool: &str, call_id: &str, more: Value) -> Value {
    let mut part = json!({
        "kind": "toolInvocationSerialized",
        "toolId": tool,
        "toolCallId": call_id,
        "isConfirmed": true,
        "isComplete": true,
    });
    for (key, value) in more.as_object().unwrap() {
        part[key] = value.clone();
    }
    part
}

fn calls(session: &Session) -> Vec<&ToolCall> {
    session
        .turns
        .iter()
        .flat_map(|turn| turn.tool_calls.iter())
        .collect()
}

/// One session whose single response makes each of `tools` in turn.
fn making(tools: &[(&str, Value, Value)]) -> Session {
    let mut parts = Vec::new();
    let mut asked = Vec::new();
    let ids: Vec<String> = (0..tools.len()).map(|n| format!("call_{n}")).collect();
    for ((tool, arguments, more), id) in tools.iter().zip(&ids) {
        parts.push(invocation(tool, id, more.clone()));
        if !arguments.is_null() {
            asked.push((id.as_str(), arguments.clone()));
        }
    }
    session_of(&flat(json!([request(
        "Tidy the tide tables.",
        Value::Array(parts),
        &asked
    )])))
}

#[test]
fn each_tool_copilot_names_has_its_kind_and_what_it_was_asked() {
    let none = json!({});
    let session = making(&[
        (
            "run_in_terminal",
            json!({"command": "npm test", "explanation": "run the tests"}),
            none.clone(),
        ),
        (
            "copilot_readFile",
            json!({"filePath": "/work/tides/src/dover.ts", "startLine": 1}),
            none.clone(),
        ),
        (
            "copilot_viewImage",
            json!({"filePath": "/work/tides/chart.png"}),
            none.clone(),
        ),
        (
            "copilot_replaceString",
            json!({"filePath": "/work/tides/src/dover.ts", "oldString": "high water", "newString": "HW"}),
            none.clone(),
        ),
        (
            "copilot_insertEdit",
            json!({"filePath": "/work/tides/src/calais.ts", "code": "export const port = 'Calais';"}),
            none.clone(),
        ),
        (
            "copilot_multiReplaceString",
            json!({"replacements": [
                {"filePath": "/work/tides/src/a.ts", "oldString": "ebb", "newString": "flood"},
            ]}),
            none.clone(),
        ),
        (
            "copilot_multiReplaceString",
            json!({"replacements": [
                {"filePath": "/work/tides/src/b.ts", "oldString": "one", "newString": "two"},
                {"filePath": "/work/tides/src/c.ts", "oldString": "three", "newString": "four"},
            ]}),
            none.clone(),
        ),
        (
            "copilot_applyPatch",
            json!({"input": "*** Begin Patch", "explanation": "Rename the port constant"}),
            none.clone(),
        ),
        (
            "copilot_createFile",
            json!({"filePath": "/work/tides/src/ports.ts", "content": "export const ports = [];\n"}),
            none.clone(),
        ),
        (
            "copilot_findTextInFiles",
            json!({"query": "springs|neaps", "isRegexp": true}),
            none.clone(),
        ),
        (
            "copilot_searchWorkspaceSymbols",
            json!({"symbolName": "TideTable"}),
            none.clone(),
        ),
        (
            "copilot_listDirectory",
            json!({"path": "/work/tides/src"}),
            none.clone(),
        ),
        (
            "copilot_fetchWebPage",
            json!({"urls": ["https://tides.example/dover", "https://tides.example/calais", 7], "query": "times"}),
            none.clone(),
        ),
        (
            "runSubagent",
            json!({"prompt": "Check every port's offsets", "description": "Offsets check"}),
            none.clone(),
        ),
        (
            "search_subagent",
            json!({"query": "where are offsets applied"}),
            none.clone(),
        ),
        (
            "mcp_almanac_moon_phase",
            json!({"date": "2026-11-24"}),
            none,
        ),
    ]);
    let seen: Vec<(&str, ToolKind, &str)> = calls(&session)
        .iter()
        .map(|c| (c.name.as_str(), c.kind, c.input_summary.as_str()))
        .collect();
    use ToolKind::{Agent, Edit, Fetch, Other, Read, Search, Shell, Write};
    assert_eq!(
        seen,
        [
            ("run_in_terminal", Shell, "npm test"),
            ("copilot_readFile", Read, "/work/tides/src/dover.ts"),
            ("copilot_viewImage", Read, "/work/tides/chart.png"),
            ("copilot_replaceString", Edit, "/work/tides/src/dover.ts"),
            ("copilot_insertEdit", Edit, "/work/tides/src/calais.ts"),
            ("copilot_multiReplaceString", Edit, "/work/tides/src/a.ts"),
            ("copilot_multiReplaceString", Edit, "/work/tides/src/b.ts"),
            ("copilot_applyPatch", Edit, "Rename the port constant"),
            ("copilot_createFile", Write, "/work/tides/src/ports.ts"),
            ("copilot_findTextInFiles", Search, "springs|neaps"),
            ("copilot_searchWorkspaceSymbols", Search, "TideTable"),
            ("copilot_listDirectory", Search, "/work/tides/src"),
            (
                "copilot_fetchWebPage",
                Fetch,
                "https://tides.example/dover\nhttps://tides.example/calais"
            ),
            ("runSubagent", Agent, "Offsets check"),
            ("search_subagent", Agent, "where are offsets applied"),
            ("mcp_almanac_moon_phase", Other, r#"{"date":"2026-11-24"}"#),
        ]
    );
    let all = calls(&session);
    assert!(
        all.iter()
            .all(|c| c.status == ToolStatus::Ok && c.exit_code.is_none())
    );
    // What changed is a pair of hashes where one change was made to one file.
    let replaced = all[3].file.as_ref().unwrap();
    assert!(replaced.before.is_some() && replaced.after.is_some());
    let inserted = all[4].file.as_ref().unwrap();
    assert!(inserted.before.is_none() && inserted.after.is_none());
    let single = all[5].file.as_ref().unwrap();
    assert!(single.before.is_some() && single.before != single.after);
    let several = all[6].file.as_ref().unwrap();
    assert_eq!(several.path.as_str(), "/work/tides/src/b.ts");
    assert!(several.before.is_none() && several.after.is_none());
    let created = all[8].file.as_ref().unwrap();
    assert!(created.before.is_none() && created.after.is_some());
    assert!(all[7].file.is_none());
    let whole = serde_json::to_string(&session).unwrap();
    assert!(!whole.contains("export const ports") && !whole.contains("'Calais'"));
    // One answer made them all.
    assert_eq!(session.turns.len(), 2);
    assert_eq!(session.client_version.as_str(), "0.76.0");
    assert_eq!(
        session
            .models
            .iter()
            .map(|m| m.as_str())
            .collect::<Vec<_>>(),
        ["gpt-5.2"]
    );
}

#[test]
fn a_call_with_no_arguments_kept_is_described_by_vs_codes_own_summary() {
    let resource = |uri: Value| json!([{"uri": uri}]);
    let session = making(&[
        // Another participant's tools: no record of what was asked.
        (
            "vendor_openFile",
            Value::Null,
            json!({"summary": {"kind": "read",
            "resources": resource(json!({"scheme": "file", "path": "/work/tides/README.md"}))}}),
        ),
        (
            "vendor_patchFile",
            Value::Null,
            json!({"summary": {"kind": "edit",
            "resources": resource(json!({"scheme": "file", "fsPath": "/work/tides/src/dover.ts"}))}}),
        ),
        (
            "vendor_ls",
            Value::Null,
            json!({"summary": {"kind": "list",
            "resources": resource(json!("file:///work/tides/src"))}}),
        ),
        (
            "vendor_find",
            Value::Null,
            json!({"summary": {"kind": "search", "queries": ["neap", "spring", 3]}}),
        ),
        (
            "vendor_run",
            Value::Null,
            json!({"summary": {"kind": "command"},
            "invocationMessage": {"value": "Running the build"}}),
        ),
        // A tool known by name whose arguments weren't kept takes the summary's path.
        (
            "copilot_readFile",
            Value::Null,
            json!({"summary": {"kind": "read",
            "resources": resource(json!({"path": "/work/tides/src/calais.ts"}))}}),
        ),
        (
            "copilot_replaceString",
            Value::Null,
            json!({"summary": {"kind": "edit",
            "resources": resource(json!({"path": "/work/tides/src/calais.ts"}))}}),
        ),
        // No summary either: what the tool showed, what it was sent, or the
        // line the person saw while it ran.
        (
            "mcp_almanac_sunrise",
            Value::Null,
            json!({"resultDetails": {"input": "{\"port\": \"Dover\"}", "output": []}}),
        ),
        (
            "mcp_almanac_sunset",
            Value::Null,
            json!({"toolSpecificData": {"kind": "input", "rawInput": {"port": "Calais"}}}),
        ),
        (
            "vendor_think",
            Value::Null,
            json!({"toolSpecificData": {"kind": "input", "rawInput": null},
            "invocationMessage": "Weighing it up"}),
        ),
        (
            "vendor_silent",
            Value::Null,
            json!({"summary": {"kind": "search"}}),
        ),
        ("vendor_nothing", Value::Null, json!({})),
    ]);
    let seen: Vec<(&str, ToolKind, &str)> = calls(&session)
        .iter()
        .map(|c| (c.name.as_str(), c.kind, c.input_summary.as_str()))
        .collect();
    use ToolKind::{Edit, Other, Read, Search, Shell};
    assert_eq!(
        seen,
        [
            ("vendor_openFile", Read, "/work/tides/README.md"),
            ("vendor_patchFile", Edit, "/work/tides/src/dover.ts"),
            ("vendor_ls", Search, "file:///work/tides/src"),
            ("vendor_find", Search, "neap\nspring"),
            ("vendor_run", Shell, "Running the build"),
            ("copilot_readFile", Read, "/work/tides/src/calais.ts"),
            ("copilot_replaceString", Edit, "/work/tides/src/calais.ts"),
            ("mcp_almanac_sunrise", Other, "{\"port\": \"Dover\"}"),
            ("mcp_almanac_sunset", Other, r#"{"port":"Calais"}"#),
            ("vendor_think", Other, "Weighing it up"),
            ("vendor_silent", Search, ""),
            ("vendor_nothing", Other, ""),
        ]
    );
    let all = calls(&session);
    // An edit named only by its summary still says which file.
    let patched = all[1].file.as_ref().unwrap();
    assert_eq!(patched.path.as_str(), "/work/tides/src/dover.ts");
    assert!(patched.before.is_none() && patched.after.is_none());
    assert!(all[0].file.is_none());
}

#[test]
fn a_terminal_command_is_the_line_that_ran_and_its_exit_code_says_how() {
    let terminal = |line: Value, state: Value, more: Value| {
        let mut data = json!({"kind": "terminal", "language": "sh", "commandLine": line});
        if !state.is_null() {
            data["terminalCommandState"] = state;
        }
        let mut part = json!({"toolSpecificData": data});
        for (key, value) in more.as_object().unwrap() {
            if key == "terminalCommandOutput" {
                part["toolSpecificData"][key] = value.clone();
            } else {
                part[key] = value.clone();
            }
        }
        (
            "run_in_terminal",
            json!({"command": "what the model first asked for"}),
            part,
        )
    };
    let session = making(&[
        // The person's edit of the command is what ran.
        terminal(
            json!({"original": "npm test", "toolEdited": "npm test --silent", "userEdited": "npm test -- dover"}),
            json!({"exitCode": 0}),
            json!({"terminalCommandOutput": {"text": "12 passing\n"}}),
        ),
        terminal(
            json!({"original": "npm test", "toolEdited": "npm test --silent"}),
            json!({"exitCode": 1}),
            json!({"terminalCommandOutput": {"text": "1 failing\n"},
                   "resultDetails": {"output": [{"isText": true, "value": "not used when the terminal's own text was saved"}]}}),
        ),
        terminal(
            json!({"original": "npm run build"}),
            json!({"exitCode": -1}),
            json!({}),
        ),
        // Nothing saved from the terminal: what the tool showed.
        terminal(
            json!({"original": "npm run lint"}),
            json!({}),
            json!({"resultDetails": {"output": [
                {"isText": true, "value": "2 warnings"},
                {"isText": false, "value": "AAAA", "mimeType": "image/png"},
                {"isText": true, "value": "0 errors"},
            ]}}),
        ),
        // Older data has the command and nothing else.
        (
            "copilot_runInTerminal",
            Value::Null,
            json!({"toolSpecificData": {"kind": "terminal", "command": "ls src"}}),
        ),
        // An exit code on a call that isn't a terminal's is not one.
        (
            "mcp_almanac_moon_phase",
            json!({"date": "2026-11-24"}),
            json!({"toolSpecificData": {"kind": "input", "terminalCommandState": {"exitCode": 3}}}),
        ),
    ]);
    let seen: Vec<(&str, ToolStatus, Option<i64>, &str)> = calls(&session)
        .iter()
        .map(|c| {
            (
                c.input_summary.as_str(),
                c.status,
                c.exit_code,
                c.output_excerpt.as_str(),
            )
        })
        .collect();
    use ToolStatus::{Error, Ok};
    assert_eq!(
        seen,
        [
            ("npm test -- dover", Ok, Some(0), "12 passing\n"),
            ("npm test --silent", Error, Some(1), "1 failing\n"),
            ("npm run build", Error, Some(-1), "[interrupted]\n"),
            ("npm run lint", Ok, None, "2 warnings\n0 errors"),
            ("ls src", Ok, None, ""),
            (r#"{"date":"2026-11-24"}"#, Ok, None, ""),
        ]
    );
    let all = calls(&session);
    assert!(all[..5].iter().all(|c| c.kind == ToolKind::Shell));
    assert_eq!(all[2].error_class, Some(ErrorClass::Interrupted));
}

#[test]
fn a_call_says_whether_it_was_let_run_and_whether_it_worked() {
    let read = |more: Value| {
        (
            "copilot_readFile",
            json!({"filePath": "/work/tides/src/dover.ts"}),
            more,
        )
    };
    let session = making(&[
        read(json!({"isConfirmed": false})),
        read(json!({"isConfirmed": {"type": 0}})),
        read(json!({"isConfirmed": {"type": 5, "source": "user"}})),
        // Refused by something other than the person.
        read(
            json!({"isConfirmed": {"type": 0, "source": "hook"}, "resultError": "blocked by a pre-tool hook"}),
        ),
        read(json!({"summary": {"kind": "denied"}})),
        read(json!({"summary": {"kind": "skipped"}})),
        // Allowed, and it failed, said four ways.
        read(json!({"isConfirmed": {"type": 1}, "resultError": "ENOENT: no such file"})),
        read(json!({"resultError": true})),
        read(
            json!({"resultDetails": {"isError": true, "output": [{"isText": true, "value": "permission denied"}]}}),
        ),
        read(
            json!({"summary": {"kind": "failed"}, "resultError": "timed out",
                    "resultDetails": {"output": [{"isText": true, "value": "after 30 s"}]}}),
        ),
        // Still running when the file was saved.
        read(json!({"summary": {"kind": "incomplete"}, "isConfirmed": false, "isComplete": false})),
        // A flag that says nothing is not a failure.
        read(json!({"resultError": false, "isConfirmed": {"type": 4}})),
    ]);
    let seen: Vec<(ToolStatus, &str, Option<ErrorClass>)> = calls(&session)
        .iter()
        .map(|c| (c.status, c.output_excerpt.as_str(), c.error_class))
        .collect();
    use ToolStatus::{Error, Ok, Unknown};
    let declined = (
        Error,
        "[declined by the user]\n",
        Some(ErrorClass::Declined),
    );
    assert_eq!(seen[0], declined);
    assert_eq!(seen[1], declined);
    assert_eq!(seen[2], declined);
    assert_eq!(
        (seen[3].0, seen[3].1),
        (Error, "blocked by a pre-tool hook")
    );
    assert_eq!(seen[4], declined);
    assert_eq!(seen[5], declined);
    assert_eq!(
        seen[6],
        (Error, "ENOENT: no such file", Some(ErrorClass::NotFound))
    );
    assert_eq!((seen[7].0, seen[7].1), (Error, ""));
    assert_eq!(
        seen[8],
        (
            Error,
            "permission denied",
            Some(ErrorClass::PermissionDenied)
        )
    );
    assert_eq!((seen[9].0, seen[9].1), (Error, "timed out\nafter 30 s"));
    assert_eq!(seen[10], (Unknown, "", None));
    assert_eq!(seen[11], (Ok, "", None));
}

#[test]
fn a_responses_parts_are_words_calls_or_furniture() {
    let look = invocation(
        "copilot_readFile",
        "call_a",
        json!({"startedAt": 1_795_400_020_000_u64, "completedAt": 1_795_400_021_500_u64}),
    );
    let response = json!([
        "Old data kept the Markdown itself. ",
        {"value": "Newer data wraps it: see "},
        {"kind": "inlineReference", "name": "dover.ts", "inlineReference": {"path": "/work/tides/src/dover.ts"}},
        {"value": " and "},
        {"kind": "inlineReference", "inlineReference": {"uri": {"scheme": "file", "path": "/work/tides/src/calais.ts"}, "range": {}}},
        {"value": " then "},
        {"kind": "inlineReference", "inlineReference": "file:///work/tides/src/ostend.ts"},
        {"value": "."},
        // Furniture: none of it is said.
        {"kind": "thinking", "value": "the model's own working"},
        {"kind": "progressMessage", "content": {"value": "Reading files"}},
        {"kind": "warning", "content": {"value": "Rate limited"}},
        {"kind": "textEditGroup", "uri": {"path": "/work/tides/src/dover.ts"}, "edits": []},
        {"kind": "treeData", "treeData": {"label": "src"}},
        {"treeData": {"label": "a file tree has no value"}},
        look,
        // Words after a call are the model's next step.
        {"value": "Now the other files."},
        {"kind": "toolInvocationSerialized", "toolId": "copilot_findFiles", "toolCallId": "call_b", "isConfirmed": true},
        {"value": "A draft the model takes back."},
        {"kind": "clearToPreviousToolInvocation"},
        {"kind": "markdownVuln", "content": {"value": "Use a parameterised query."}, "vulnerabilities": []},
        {"kind": "markdownVuln", "content": " As plain text too."},
    ]);
    let session = session_of(&flat(json!([request(
        "Explain the tide modules.",
        response,
        &[]
    )])));
    let shape: Vec<(Role, &str, usize)> = session
        .turns
        .iter()
        .map(|t| (t.role, t.text.as_str(), t.tool_calls.len()))
        .collect();
    use Role::{Assistant, User};
    assert_eq!(
        shape,
        [
            (User, "Explain the tide modules.", 0),
            (
                Assistant,
                "Old data kept the Markdown itself. Newer data wraps it: see dover.ts and calais.ts then ostend.ts.",
                1
            ),
            // What was said before a call stands with it; only the words
            // since the last call are taken back.
            (Assistant, "Now the other files.", 1),
            (
                Assistant,
                "Use a parameterised query. As plain text too.",
                0
            ),
        ]
    );
    // A turn is timed from where it began: the response, then each call.
    assert_eq!(session.turns[0].ts, Some(1_795_400_010.0));
    assert_eq!(session.turns[1].ts, Some(1_795_400_010.0));
    assert_eq!(session.turns[2].ts, Some(1_795_400_021.5));
    assert_eq!(session.started_at, Some(1_795_400_000.0));
    assert_eq!(session.ended_at, Some(1_795_400_021.5));

    // With no call since, a clear takes back everything said so far.
    let cleared = json!([
        {"value": "Let me think about that differently."},
        {"kind": "clearToPreviousToolInvocation"},
        {"value": "Here is the answer."},
    ]);
    let session = session_of(&flat(json!([request("And the offsets?", cleared, &[])])));
    assert_eq!(session.turns[1].text.as_str(), "Here is the answer.");
}

#[test]
fn requests_nobody_typed_and_answers_with_nothing_in_them_are_not_turns() {
    let answered = |more: Value| {
        let mut one = request("Typed by the person.", json!([{"value": "Answered."}]), &[]);
        for (key, value) in more.as_object().unwrap() {
            one[key] = value.clone();
        }
        one
    };
    let state = json!({
        "version": 2,
        "sessionId": SESSION,
        "workingDirectory": "file:///work/tide%20tables/",
        "requests": [
            // VS Code's own, the participant's, and one hidden: their answers still count.
            answered(json!({"isSystemInitiated": true, "message": {"text": "Set up the workspace."}})),
            answered(json!({"hiddenFromTranscript": true})),
            answered(json!({"requestHiddenFromTranscript": true})),
            // The oldest data kept the message as text and the answer as one string.
            answered(json!({"message": "Typed, in the old shape.", "response": "Answered, in the old shape.",
                            "modelId": "copilot/claude/opus-5", "timestamp": 1_795_400_050_000_u64,
                            "responseTimestamp": 1_795_400_052_000_u64,
                            "modelState": {"completedAt": 1_795_400_058_250_u64}})),
            answered(json!({"message": {"text": "   "}, "response": [{"value": "  "}, {"kind": "thinking"}], "modelId": ""})),
            answered(json!({"message": null, "response": null})),
            {"requestId": "request_bare"},
        ],
    });
    let session = session_of(&state);
    let shape: Vec<(Role, &str)> = session
        .turns
        .iter()
        .map(|t| (t.role, t.text.as_str()))
        .collect();
    use Role::{Assistant, User};
    assert_eq!(
        shape,
        [
            (Assistant, "Answered."),
            (Assistant, "Answered."),
            (Assistant, "Answered."),
            (User, "Typed, in the old shape."),
            (Assistant, "Answered, in the old shape."),
        ]
    );
    assert_eq!(session.project.as_str(), "tide tables");
    assert_eq!(
        session
            .models
            .iter()
            .map(|m| m.as_str())
            .collect::<Vec<_>>(),
        ["gpt-5.2", "opus-5"]
    );
    // With no creation date, the session starts at the first time in it.
    assert_eq!(session.started_at, Some(1_795_400_010.0));
    assert_eq!(session.ended_at, Some(1_795_400_058.25));
    assert_eq!(session.turns[4].ts, Some(1_795_400_052.0));

    // A session nobody said anything in is no session, and not an error.
    for empty in [
        flat(json!([])),
        flat(json!([{"requestId": "r", "message": {"text": ""}}])),
    ] {
        let text = empty.to_string();
        let parsed = Copilot
            .parse(&Input::whole("chat.json", text.as_bytes()))
            .unwrap();
        assert!(parsed.sessions.is_empty());
        assert_eq!(parsed.consumed as usize, text.len());
    }
}

#[test]
fn an_upload_has_only_the_session_itself_to_name_its_project_and_its_id() {
    let terminal = invocation(
        "run_in_terminal",
        "call_a",
        json!({"toolSpecificData": {"kind": "terminal", "command": "pwd",
               "cwd": {"scheme": "file", "path": "/work/harbour-lights"}}}),
    );
    let mut state = flat(json!([request("Where are we?", json!([terminal]), &[])]));
    // No working directory: the folder a terminal ran in.
    assert_eq!(session_of(&state).project.as_str(), "harbour-lights");
    // A workspace file names the workspace, without its extension.
    state["workingDirectory"] =
        json!("file:///work/Coastal%20Charts.code-workspace?query#fragment");
    assert_eq!(session_of(&state).project.as_str(), "Coastal Charts");
    state["workingDirectory"] = json!("C:\\work\\tide-tables");
    assert_eq!(session_of(&state).project.as_str(), "tide-tables");

    // An export has no id: the file's name when that is one, else a hash of it.
    let mut export = state.clone();
    export.as_object_mut().unwrap().remove("sessionId");
    let bytes = export.to_string().into_bytes();
    let named = read(&Copilot, &format!("/downloads/{SESSION}.json"), &bytes).0;
    assert_eq!(named.id.as_str(), SESSION);
    let exported = read(&Copilot, "chat.json", &bytes).0;
    let id = exported.id.as_str().to_owned();
    assert!(
        id.starts_with("export-") && id.len() == "export-".len() + 16,
        "{id}"
    );
    assert_eq!(
        read(&Copilot, "another name.json", &bytes).0.id.as_str(),
        id
    );
    export["requests"][0]["message"]["text"] = json!("Where are we now?");
    let other = read(&Copilot, "chat.json", export.to_string().as_bytes()).0;
    assert_ne!(other.id.as_str(), id, "another file, another id");
}

fn log(lines: &[Value]) -> Vec<u8> {
    let mut out = Vec::new();
    for line in lines {
        out.extend_from_slice(line.to_string().as_bytes());
        out.push(b'\n');
    }
    out
}

fn initial() -> Value {
    json!({"kind": 0, "v": flat(json!([]))})
}

#[test]
fn a_mutation_log_builds_the_session_a_line_at_a_time() {
    let first = request("Add Ostend to the ports.", json!([]), &[]);
    let bytes = log(&[
        initial(),
        // Pushed onto the list, then changed in place, a property at a time.
        json!({"kind": 2, "k": ["requests"], "v": [first, {"requestId": "request_dropped"}]}),
        json!({"kind": 2, "k": ["requests"], "i": 1}),
        json!({"kind": 2, "k": ["requests", 0, "response"], "v": [{"value": "Adding it"}, {"value": " now."}]}),
        json!({"kind": 1, "k": ["requests", 0, "response", 0], "v": {"value": "Adding Ostend"}}),
        json!({"kind": 1, "k": ["requests", 0, "response", 2], "v": {"value": " Done."}}),
        json!({"kind": 1, "k": ["requests", 0, "message", "text"], "v": "Add Ostend to the list of ports."}),
        // A property that became undefined, one deleted, and an array made
        // where there was none.
        json!({"kind": 1, "k": ["requests", 0, "modelId"]}),
        json!({"kind": 3, "k": ["requests", 0, "agent"]}),
        json!({"kind": 2, "k": ["requests", 0, "followups"], "v": [{"message": "Add Zeebrugge too?"}]}),
        json!({"kind": 2, "k": ["requests", 0, "followups", 0, "tags"], "v": ["port"]}),
        json!({"kind": 1, "k": ["customTitle"], "v": "Ports"}),
        // A set with no path names nothing and changes nothing.
        json!({"kind": 1, "k": [], "v": {"requests": "would replace the lot"}}),
    ]);
    let parsed = Copilot
        .parse(&Input::whole(&format!("{SESSION}.jsonl"), &bytes))
        .unwrap();
    assert_eq!(parsed.skipped, 0);
    assert_eq!(parsed.consumed as usize, bytes.len());
    let session = clean(parsed.sessions.into_iter().next().unwrap(), 0).0;
    let said: Vec<&str> = session.turns.iter().map(|t| t.text.as_str()).collect();
    assert_eq!(
        said,
        [
            "Add Ostend to the list of ports.",
            "Adding Ostend now. Done."
        ]
    );
    assert!(session.models.is_empty(), "the model was unset");
    assert_eq!(session.client_version.as_str(), "", "the agent was deleted");

    // A file that is one entry, the whole object, is a log of one line.
    let one =
        json!({"kind": 0, "v": flat(json!([request("Just this.", json!([]), &[])]))}).to_string();
    let session = read(&Copilot, "chat.jsonl", one.as_bytes()).0;
    assert_eq!(session.turns[0].text.as_str(), "Just this.");
    assert_eq!(
        Copilot.detect(&Input::whole("chat.jsonl", one.as_bytes())),
        90
    );
}

#[test]
fn a_log_stops_at_the_first_line_that_cannot_be_applied() {
    let said =
        |text: &str| json!({"kind": 2, "k": ["requests"], "v": [request(text, json!([]), &[])]});
    let lost = said("Never read: it comes after the break.");
    for broken in [
        // A path through something that isn't there, or isn't a container.
        json!({"kind": 1, "k": ["requests", 4, "message"], "v": {}}),
        json!({"kind": 1, "k": ["sessionId", "inner"], "v": 1}),
        json!({"kind": 1, "k": ["requests", "first"], "v": 1}),
        json!({"kind": 1, "k": ["requests", -1], "v": 1}),
        json!({"kind": 1, "k": ["requests", 9], "v": 1}),
        json!({"kind": 1, "k": [7], "v": 1}),
        json!({"kind": 3, "k": ["requests", 0, "message", "text", "x"]}),
        // A push onto something that isn't an array, or onto nothing named.
        json!({"kind": 2, "k": ["sessionId"], "v": [1]}),
        json!({"kind": 2, "k": [], "v": [1]}),
        json!({"kind": 2, "k": ["requests", 3], "v": [1]}),
        json!({"kind": 2, "k": ["requests", 0, "message", "text", "x"], "v": [1]}),
        json!({"kind": 2, "k": ["sessionId", "x"], "v": [1]}),
        // Entries of no kind the writer has.
        json!({"kind": 7, "k": ["requests"], "v": []}),
        json!({"kind": "set", "k": ["requests"], "v": []}),
        json!({"k": ["requests"], "v": []}),
        json!({"kind": 1, "k": "requests", "v": []}),
        json!({"kind": 1, "v": []}),
        json!({"kind": 0}),
        json!(["not", "an", "entry"]),
    ] {
        let bytes = log(&[
            initial(),
            said("Read: it comes before the break."),
            broken.clone(),
            lost.clone(),
            lost.clone(),
        ]);
        let parsed = Copilot.parse(&Input::whole("chat.jsonl", &bytes)).unwrap();
        assert_eq!(parsed.skipped, 3, "{broken}");
        let session = clean(parsed.sessions.into_iter().next().unwrap(), 0).0;
        assert_eq!(session.turns.len(), 1, "{broken}");
        assert_eq!(
            session.turns[0].text.as_str(),
            "Read: it comes before the break."
        );
    }
    // A line that isn't JSON breaks it the same way, blank lines don't count.
    let mut bytes = log(&[initial(), said("Read.")]);
    bytes.extend_from_slice(b"\n   \n{\"kind\":2,\"k\":[\"requests\"],\"v\":[{\"mess\n\n");
    bytes.extend_from_slice(&log(&[lost]));
    let parsed = Copilot.parse(&Input::whole("chat.jsonl", &bytes)).unwrap();
    assert_eq!(parsed.skipped, 2);
    assert_eq!(parsed.sessions[0].turns.len(), 1);
}

#[test]
fn a_log_still_being_written_is_read_up_to_its_last_whole_line() {
    let mut bytes = log(&[
        initial(),
        json!({"kind": 2, "k": ["requests"], "v": [request("First.", json!([]), &[])]}),
    ]);
    let whole_lines = bytes.len();
    bytes.extend_from_slice(
        json!({"kind": 2, "k": ["requests"], "v": [request("Second, half written.", json!([]), &[])]})
            .to_string()
            .as_bytes(),
    );
    let growing = Copilot
        .parse(&Input {
            name: "chat.jsonl",
            bytes: &bytes,
            offset: 0,
            head: &bytes,
            settled: false,
        })
        .unwrap();
    assert_eq!(growing.skipped, 0);
    assert_eq!(growing.sessions[0].turns.len(), 1);
    // The file is replaced whole from time to time, so it is never carried on.
    assert!(!Copilot.append_only());
    assert_eq!(growing.consumed as usize, bytes.len());
    // Settled, a last line with no newline is a line like any other.
    let settled = Copilot.parse(&Input::whole("chat.jsonl", &bytes)).unwrap();
    assert_eq!(settled.sessions[0].turns.len(), 2);
    assert!(whole_lines < bytes.len());
}

#[test]
fn what_is_not_a_chat_session_is_refused_and_never_quoted() {
    let secret = PLANTED[1];
    let refused = |name: &str, bytes: &[u8], want: ParseError| {
        let error = Copilot.parse(&Input::whole(name, bytes)).unwrap_err();
        assert_eq!(error, want, "{name}");
        none_planted(&format!("{error} {error:?}"));
    };
    // One document that is JSON and not a session.
    refused("a.json", format!("[\"{secret}\"]").as_bytes(), NOT_OURS);
    refused("a.json", format!("\"{secret}\"").as_bytes(), NOT_OURS);
    refused(
        "a.json",
        json!({"requests": [], "token": secret})
            .to_string()
            .as_bytes(),
        NOT_OURS,
    );
    refused(
        "a.json",
        json!({"requests": "none", "sessionId": secret})
            .to_string()
            .as_bytes(),
        NOT_OURS,
    );
    // A log whose first entry holds something else.
    refused(
        "a.jsonl",
        &log(&[json!({"kind": 0, "v": {"token": secret}})]),
        NOT_OURS,
    );
    refused(
        "a.jsonl",
        &log(&[
            json!({"kind": 0, "v": {"token": secret}}),
            json!({"kind": 1, "k": ["a"], "v": 1}),
        ]),
        NOT_OURS,
    );
    refused(
        "a.jsonl",
        &log(&[
            json!({"kind": 0, "v": [secret]}),
            json!({"kind": 1, "k": [0], "v": 1}),
        ]),
        NOT_OURS,
    );
    // Entries with no first one to build on: a log, and a broken one.
    let malformed = ParseError::Malformed("VS Code chat session log");
    refused(
        "a.jsonl",
        &log(&[json!({"kind": 1, "k": ["token"], "v": secret})]),
        malformed.clone(),
    );
    refused(
        "a.jsonl",
        &log(&[
            json!({"kind": 2, "k": ["requests"], "v": [secret]}),
            json!({"kind": 1, "k": ["a"], "v": 1}),
        ]),
        malformed,
    );
    // Lines of something else altogether.
    refused(
        "a.jsonl",
        format!("{{\"type\":\"user\",\"text\":\"{secret}\"}}\n{{\"type\":\"assistant\"}}\n")
            .as_bytes(),
        NOT_OURS,
    );
    refused(
        "a.jsonl",
        format!("token {secret}\nmore\n").as_bytes(),
        NOT_OURS,
    );
    refused("a.jsonl", b"", NOT_OURS);

    for other in [
        &b"[{\"requests\": []}]"[..],
        b"",
        b"{\"requests\": []}",
        b"{\"kind\":0}\n{\"requests\":1}\n",
    ] {
        assert_eq!(Copilot.detect(&Input::whole("a.json", other)), 0);
    }
    // The flat file and the export are known by who is asking or answering.
    let export = json!({"requesterUsername": "dev", "requests": []}).to_string();
    assert_eq!(
        Copilot.detect(&Input::whole("chat.json", export.as_bytes())),
        85
    );
}

#[test]
fn the_project_is_the_folder_or_workspace_the_storage_folder_names() {
    let dir = scratch("workspace");
    let storage = dir
        .0
        .join("workspaceStorage")
        .join("0123456789abcdef0123456789abcdef");
    let sessions = storage.join("chatSessions");
    std::fs::create_dir_all(&sessions).unwrap();
    let file = sessions.join(format!("{SESSION}.json"));
    let mut state = flat(json!([request(
        "Where are we?",
        json!([{"value": "Here."}]),
        &[]
    )]));
    state["workingDirectory"] = json!("file:///work/from-the-session");
    std::fs::write(&file, state.to_string()).unwrap();
    let env = Env::new("/nowhere", &[]);
    let project = || {
        let parsed = Copilot.parse_path(&file, &env).unwrap();
        clean(parsed.sessions.into_iter().next().unwrap(), 0)
            .0
            .project
            .as_str()
            .to_owned()
    };

    // Nothing beside it says, so the session's own folder stands.
    assert_eq!(project(), "from-the-session");
    let workspace = storage.join("workspace.json");
    for (meta, want) in [
        (
            json!({"folder": "file:///work/tide%20tables"}),
            "tide tables",
        ),
        (
            json!({"workspace": "file:///work/Coastal%20Charts.code-workspace"}),
            "Coastal Charts",
        ),
        (
            json!({"folder": "vscode-remote://ssh-remote%2Bharbour/srv/charts/"}),
            "charts",
        ),
        // A file that names nothing leaves the session's own.
        (json!({"folder": ""}), "from-the-session"),
        (json!({"configuration": {}}), "from-the-session"),
        (json!(["file:///work/elsewhere"]), "from-the-session"),
    ] {
        std::fs::write(&workspace, meta.to_string()).unwrap();
        assert_eq!(project(), want, "{meta}");
    }
    std::fs::write(&workspace, "not json").unwrap();
    assert_eq!(project(), "from-the-session");
    // Far larger than a file holding one address ever is: not read.
    let mut huge = json!({"folder": "file:///work/from-a-huge-file"})
        .to_string()
        .into_bytes();
    huge.resize(1024 * 1024 + 1, b' ');
    std::fs::write(&workspace, &huge).unwrap();
    assert_eq!(project(), "from-the-session");

    // Outside a chatSessions folder there is no workspace.json to ask.
    std::fs::write(
        &workspace,
        json!({"folder": "file:///work/tide%20tables"}).to_string(),
    )
    .unwrap();
    let loose = storage.join(format!("{SESSION}.json"));
    std::fs::write(&loose, state.to_string()).unwrap();
    let parsed = Copilot.parse_path(&loose, &env).unwrap();
    assert_eq!(
        clean(parsed.sessions.into_iter().next().unwrap(), 0)
            .0
            .project
            .as_str(),
        "from-the-session"
    );
    assert_eq!(
        Copilot
            .parse_path(&sessions.join("gone.json"), &env)
            .unwrap_err(),
        ParseError::Unreadable
    );
    // Only sessions where VS Code keeps them are listed.
    std::fs::write(sessions.join("notes.txt"), "x").unwrap();
    let root = dir.0.join("workspaceStorage");
    assert_eq!(Copilot.files(&root), [file]);
}

#[test]
fn credentials_in_any_of_these_shapes_stop_at_the_gate() {
    let session = making(&[
        (
            "run_in_terminal",
            json!({"command": "npm publish"}),
            json!({"toolSpecificData": {"kind": "terminal",
                "commandLine": {"original": format!("NPM_TOKEN={} npm publish", PLANTED[0])},
                "terminalCommandState": {"exitCode": 1},
                "terminalCommandOutput": {"text": format!("401 for token {}", PLANTED[1])}}}),
        ),
        (
            "vendor_fetch",
            Value::Null,
            json!({"resultDetails": {"input": format!("Authorization: Bearer {}", PLANTED[0]),
            "output": [{"isText": true, "value": format!("echoed {}", PLANTED[1])}]}}),
        ),
        (
            "vendor_vault",
            Value::Null,
            json!({"toolSpecificData": {"rawInput": {"secret": PLANTED[0]}},
            "resultError": format!("refused {}", PLANTED[1])}),
        ),
        (
            "vendor_say",
            Value::Null,
            json!({"invocationMessage": {"value": format!("Using {}", PLANTED[0])}}),
        ),
        (
            "copilot_createFile",
            json!({"filePath": "/work/.env", "content": format!("KEY={}", PLANTED[1])}),
            json!({}),
        ),
    ]);
    assert_eq!(calls(&session).len(), 5);
    none_planted(&serde_json::to_string(&session).unwrap());
}
