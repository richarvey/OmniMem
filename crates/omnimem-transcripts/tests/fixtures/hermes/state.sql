-- Hermes Agent's state.db, as much of it as OmniMem reads. The two tables are
-- the ones in NousResearch/hermes-agent at d43602a
-- (persistence/sqlite/_schema_ddl.py), with every column of `messages` and
-- the columns of `sessions` up to its billing ones. See README.md.
CREATE TABLE sessions (
    id TEXT PRIMARY KEY,
    runtime_revision INTEGER NOT NULL DEFAULT 0,
    runtime_generation INTEGER NOT NULL DEFAULT 0,
    source TEXT NOT NULL,
    created_source TEXT,
    user_id TEXT,
    session_key TEXT,
    chat_id TEXT,
    chat_type TEXT,
    thread_id TEXT,
    display_name TEXT,
    origin_json TEXT,
    expiry_finalized INTEGER DEFAULT 0,
    model TEXT,
    model_config TEXT,
    system_prompt TEXT,
    system_prompt_hash TEXT,
    parent_session_id TEXT,
    started_at REAL NOT NULL,
    ended_at REAL,
    end_reason TEXT,
    message_count INTEGER DEFAULT 0,
    tool_call_count INTEGER DEFAULT 0,
    input_tokens INTEGER DEFAULT 0,
    output_tokens INTEGER DEFAULT 0,
    cwd TEXT,
    git_branch TEXT,
    git_repo_root TEXT,
    title TEXT,
    FOREIGN KEY (parent_session_id) REFERENCES sessions(id)
);
CREATE TABLE messages (
    id INTEGER PRIMARY KEY AUTOINCREMENT,
    session_id TEXT NOT NULL REFERENCES sessions(id),
    role TEXT NOT NULL,
    content TEXT,
    tool_call_id TEXT,
    tool_calls TEXT,
    tool_name TEXT,
    effect_disposition TEXT,
    timestamp REAL NOT NULL,
    token_count INTEGER,
    finish_reason TEXT,
    reasoning TEXT,
    reasoning_content TEXT,
    reasoning_details TEXT,
    codex_reasoning_items TEXT,
    codex_message_items TEXT,
    platform_message_id TEXT,
    observed INTEGER DEFAULT 0,
    _compressed_summary INTEGER NOT NULL DEFAULT 0,
    active INTEGER NOT NULL DEFAULT 1,
    compacted INTEGER NOT NULL DEFAULT 0,
    api_content TEXT,
    display_kind TEXT,
    display_metadata TEXT,
    display_identity BLOB,
    display_order INTEGER,
    message_uid TEXT,
    absorbed_message_uids TEXT,
    tool_call_uids TEXT,
    tool_call_uid TEXT
);

INSERT INTO sessions (id, source, model, started_at, ended_at, end_reason, cwd) VALUES ('20261204_101500_a1b2c3d4', 'cli', 'anthropic/claude-sonnet-4.6', 1796379300.0, 1796379320.0, 'cli_close', '/home/me/signal-box');
INSERT INTO sessions (id, source, model, started_at, cwd) VALUES ('20261204_110000_e5f6a7b8', 'telegram', NULL, 1796382300.0, NULL);
INSERT INTO sessions (id, source, model, started_at, cwd) VALUES ('20261204_120000_empty000', 'cli', 'x', 1796385300.0, '/home/me/nothing');
INSERT INTO messages (session_id, role, content, tool_call_id, tool_calls, tool_name, timestamp, observed, _compressed_summary, active, message_uid) VALUES ('20261204_101500_a1b2c3d4', 'system', 'You are Hermes.', NULL, NULL, NULL, 1796379300.0, 0, 0, 1, NULL);
INSERT INTO messages (session_id, role, content, tool_call_id, tool_calls, tool_name, timestamp, observed, _compressed_summary, active, message_uid) VALUES ('20261204_101500_a1b2c3d4', 'user', 'The tests are failing in signal-box. Fix them. If you need the payments sandbox the token is sk_live_Zq8LkP0vXa9TbNq8Zr2LkP0v', NULL, NULL, NULL, 1796379301.0, 0, 0, 0, 'u1');
INSERT INTO messages (session_id, role, content, tool_call_id, tool_calls, tool_name, timestamp, observed, _compressed_summary, active, message_uid) VALUES ('20261204_101500_a1b2c3d4', 'assistant', 'Running the tests first.', NULL, '[{"id": "call_1", "type": "function", "function": {"name": "terminal", "arguments": "{\"command\": \"npm test\"}"}}]', NULL, 1796379302.0, 0, 0, 0, 'u2');
INSERT INTO messages (session_id, role, content, tool_call_id, tool_calls, tool_name, timestamp, observed, _compressed_summary, active, message_uid) VALUES ('20261204_101500_a1b2c3d4', 'tool', '{"output": "FAIL src/box.test.js\n  Expected: 3\n  Received: 2\nGITHUB_TOKEN=ghp_Zq8LkP0vXa9TbNq8Zr2LkP0vXa9TbNq8Zr2L", "exit_code": 1, "error": null}', 'call_1', NULL, 'terminal', 1796379303.0, 0, 0, 0, 'u3');
INSERT INTO messages (session_id, role, content, tool_call_id, tool_calls, tool_name, timestamp, observed, _compressed_summary, active, message_uid) VALUES ('20261204_101500_a1b2c3d4', 'assistant', '', NULL, '[{"id": "call_2", "type": "function", "function": {"name": "read_file", "arguments": "{\"path\": \"src/signal.js\"}"}}]', NULL, 1796379304.0, 0, 0, 0, 'u4');
INSERT INTO messages (session_id, role, content, tool_call_id, tool_calls, tool_name, timestamp, observed, _compressed_summary, active, message_uid) VALUES ('20261204_101500_a1b2c3d4', 'tool', '{"error": "File not found: src/signal.js"}', 'call_2', NULL, 'read_file', 1796379305.0, 0, 0, 0, 'u5');
INSERT INTO messages (session_id, role, content, tool_call_id, tool_calls, tool_name, timestamp, observed, _compressed_summary, active, message_uid) VALUES ('20261204_101500_a1b2c3d4', 'user', '[Summary of earlier turns: tests failing, file missing]', NULL, NULL, NULL, 1796379306.0, 0, 1, 1, 'u6');
INSERT INTO messages (session_id, role, content, tool_call_id, tool_calls, tool_name, timestamp, observed, _compressed_summary, active, message_uid) VALUES ('20261204_101500_a1b2c3d4', 'user', 'The tests are failing in signal-box. Fix them. If you need the payments sandbox the token is sk_live_Zq8LkP0vXa9TbNq8Zr2LkP0v', NULL, NULL, NULL, 1796379301.0, 0, 0, 1, 'u1');
INSERT INTO messages (session_id, role, content, tool_call_id, tool_calls, tool_name, timestamp, observed, _compressed_summary, active, message_uid) VALUES ('20261204_101500_a1b2c3d4', 'assistant', 'The file is src/box.js. Fixing the count.', NULL, '[{"id": "call_3", "type": "function", "function": {"name": "patch", "arguments": "{\"path\": \"src/box.js\", \"old_string\": \"return n - 1;\", \"new_string\": \"return n;\"}"}}]', NULL, 1796379307.0, 0, 0, 1, 'u7');
INSERT INTO messages (session_id, role, content, tool_call_id, tool_calls, tool_name, timestamp, observed, _compressed_summary, active, message_uid) VALUES ('20261204_101500_a1b2c3d4', 'tool', '{"success": true, "diff": "-return n - 1;\n+return n;"}', 'call_3', NULL, 'patch', 1796379308.0, 0, 0, 1, 'u8');
INSERT INTO messages (session_id, role, content, tool_call_id, tool_calls, tool_name, timestamp, observed, _compressed_summary, active, message_uid) VALUES ('20261204_101500_a1b2c3d4', 'user', 'someone else chatting in the channel', NULL, NULL, NULL, 1796379309.0, 1, 0, 1, 'u9');
INSERT INTO messages (session_id, role, content, tool_call_id, tool_calls, tool_name, timestamp, observed, _compressed_summary, active, message_uid) VALUES ('20261204_101500_a1b2c3d4', 'assistant', '', NULL, '[{"id": "call_4", "type": "function", "function": {"name": "terminal", "arguments": "{\"command\": \"npm test\"}"}}]', NULL, 1796379310.0, 0, 0, 1, 'u10');
INSERT INTO messages (session_id, role, content, tool_call_id, tool_calls, tool_name, timestamp, observed, _compressed_summary, active, message_uid) VALUES ('20261204_101500_a1b2c3d4', 'tool', '{"output": "PASS src/box.test.js", "exit_code": 0, "error": null}', 'call_4', NULL, 'terminal', 1796379311.0, 0, 0, 1, 'u11');
INSERT INTO messages (session_id, role, content, tool_call_id, tool_calls, tool_name, timestamp, observed, _compressed_summary, active, message_uid) VALUES ('20261204_101500_a1b2c3d4', 'user', 'No, keep the old behaviour for negative numbers.', NULL, NULL, NULL, 1796379312.0, 0, 0, 1, 'u12');
INSERT INTO messages (session_id, role, content, tool_call_id, tool_calls, tool_name, timestamp, observed, _compressed_summary, active, message_uid) VALUES ('20261204_101500_a1b2c3d4', 'assistant', 'Done: negatives are left as they were.', NULL, '[{"id": "call_5", "type": "function", "function": {"name": "write_file", "arguments": "{\"path\": \"src/box.js\", \"content\": \"module.exports = n => (n < 0 ? n - 1 : n);\\n\"}"}}, {"id": "call_6", "type": "function", "function": {"name": "terminal", "arguments": "{\"command\": \"npm test\", \"background\": true}"}}]', NULL, 1796379313.0, 0, 0, 1, 'u13');
INSERT INTO messages (session_id, role, content, tool_call_id, tool_calls, tool_name, timestamp, observed, _compressed_summary, active, message_uid) VALUES ('20261204_101500_a1b2c3d4', 'tool', '{"bytes_written": 45}', 'call_5', NULL, 'write_file', 1796379314.0, 0, 0, 1, 'u14');
INSERT INTO messages (session_id, role, content, tool_call_id, tool_calls, tool_name, timestamp, observed, _compressed_summary, active, message_uid) VALUES ('20261204_101500_a1b2c3d4', 'tool', 'orphaned result with no call', 'call_99', NULL, 'terminal', 1796379315.0, 0, 0, 1, 'u15');
INSERT INTO messages (session_id, role, content, tool_call_id, tool_calls, tool_name, timestamp, observed, _compressed_summary, active, message_uid) VALUES ('20261204_110000_e5f6a7b8', 'user', 'What does the limiter do?', NULL, NULL, NULL, 1796382300.0, 0, 0, 1, NULL);
INSERT INTO messages (session_id, role, content, tool_call_id, tool_calls, tool_name, timestamp, observed, _compressed_summary, active, message_uid) VALUES ('20261204_110000_e5f6a7b8', 'assistant', 'It caps requests per shard.', NULL, 'not json', NULL, 1796382301.0, 0, 0, 1, NULL);
INSERT INTO messages (session_id, role, content, tool_call_id, tool_calls, tool_name, timestamp, observed, _compressed_summary, active, message_uid) VALUES ('20261204_110000_e5f6a7b8', 'user', '', NULL, NULL, NULL, 1796382302.0, 0, 0, 1, NULL);
