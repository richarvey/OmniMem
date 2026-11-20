-- Open Design's daemon store, <data root>/app.sqlite: the chat tables as
-- apps/daemon/src/db.ts migrate() leaves them at 667f1946 (CREATE TABLE plus
-- the columns its ALTER TABLEs add). Made by hand for OmniMem's tests; see
-- the README beside this folder. No real session is in it.
CREATE TABLE projects (
  id TEXT PRIMARY KEY, name TEXT NOT NULL, skill_id TEXT, design_system_id TEXT,
  pending_prompt TEXT, metadata_json TEXT, created_at INTEGER NOT NULL, updated_at INTEGER NOT NULL,
  custom_instructions TEXT, last_user_query_at INTEGER
);
CREATE TABLE conversations (
  id TEXT PRIMARY KEY, project_id TEXT NOT NULL, title TEXT,
  session_mode TEXT NOT NULL DEFAULT 'design', intent_signals_json TEXT,
  created_at INTEGER NOT NULL, updated_at INTEGER NOT NULL,
  FOREIGN KEY(project_id) REFERENCES projects(id) ON DELETE CASCADE
);
CREATE TABLE agent_sessions (
  conversation_id TEXT NOT NULL, agent_id TEXT NOT NULL, session_id TEXT NOT NULL,
  stable_prompt_hash TEXT, stable_prompt_sections TEXT,
  model TEXT, cwd TEXT, last_message_id TEXT, last_input_tokens INTEGER,
  updated_at INTEGER NOT NULL,
  PRIMARY KEY (conversation_id, agent_id),
  FOREIGN KEY(conversation_id) REFERENCES conversations(id) ON DELETE CASCADE
);
CREATE TABLE messages (
  id TEXT PRIMARY KEY, conversation_id TEXT NOT NULL, role TEXT NOT NULL, content TEXT NOT NULL,
  agent_id TEXT, agent_name TEXT, result_delivery_state TEXT, events_json TEXT,
  attachments_json TEXT, produced_files_json TEXT, trace_object_files_json TEXT, feedback_json TEXT,
  pre_turn_file_names_json TEXT, session_mode TEXT, run_context_json TEXT, task_analytics_json TEXT,
  applied_plugin_snapshot_json TEXT, telemetry_finalized_at INTEGER,
  started_at INTEGER, ended_at INTEGER, position INTEGER NOT NULL, created_at INTEGER NOT NULL,
  run_id TEXT, run_status TEXT, last_run_event_id TEXT, comment_attachments_json TEXT,
  forked_into_json TEXT, cancel_origin TEXT,
  FOREIGN KEY(conversation_id) REFERENCES conversations(id) ON DELETE CASCADE
);
CREATE INDEX idx_messages_conv ON messages(conversation_id, position);
CREATE TABLE message_event_batches (
  id INTEGER PRIMARY KEY, message_id TEXT NOT NULL, events_json TEXT NOT NULL, created_at INTEGER NOT NULL,
  FOREIGN KEY(message_id) REFERENCES messages(id) ON DELETE CASCADE
);
-- Not chat: here because the real file has it, and so a test can show it is never read.
CREATE TABLE app_settings (key TEXT PRIMARY KEY, value TEXT NOT NULL);

INSERT INTO projects (id, name, created_at, updated_at) VALUES ('3f6a1c52-8d0b-4e7a-9c41-5b2e7d9f0a11', 'Ledger landing page', 1795166035000, 1795166440000);
INSERT INTO app_settings (key, value) VALUES ('provider_api_key', 'never-read-by-omnimem');
INSERT INTO conversations (id, project_id, title, session_mode, created_at, updated_at) VALUES ('9a4d2e10-6b7c-4f35-a1d8-0c3e5f7b9d22', '3f6a1c52-8d0b-4e7a-9c41-5b2e7d9f0a11', 'Hero section', 'design', 1795166036000, 1795166440000);
INSERT INTO conversations (id, project_id, title, session_mode, created_at, updated_at) VALUES ('5d1b8c33-2e4f-4a61-b7d9-6f0a1c2e3b44', '3f6a1c52-8d0b-4e7a-9c41-5b2e7d9f0a11', 'Headline', 'design', 1795166036001, 1795166440000);
INSERT INTO conversations (id, project_id, title, session_mode, created_at, updated_at) VALUES ('c7e2a9f0-1b3d-4c5e-8f60-a1b2c3d4e5f6', '3f6a1c52-8d0b-4e7a-9c41-5b2e7d9f0a11', 'Fonts', 'design', 1795166036002, 1795166440000);
INSERT INTO conversations (id, project_id, title, session_mode, created_at, updated_at) VALUES ('0e9d8c7b-6a5f-4e3d-9c2b-1a0f9e8d7c6b', '3f6a1c52-8d0b-4e7a-9c41-5b2e7d9f0a11', NULL, 'design', 1795166036003, 1795166440000);
INSERT INTO agent_sessions (conversation_id, agent_id, session_id, model, cwd, updated_at) VALUES ('9a4d2e10-6b7c-4f35-a1d8-0c3e5f7b9d22', 'qwen', 'qw-7f3a2b1c', 'qwen3-coder-plus', '/home/dev/od-data/projects/3f6a1c52-8d0b-4e7a-9c41-5b2e7d9f0a11', 1795166440000);
INSERT INTO agent_sessions (conversation_id, agent_id, session_id, model, cwd, updated_at) VALUES ('5d1b8c33-2e4f-4a61-b7d9-6f0a1c2e3b44', 'codex', '019a2b7c-4d5e-7f60-8a91-b2c3d4e5f607', 'gpt-5.5', '/home/dev/od-data/projects/3f6a1c52-8d0b-4e7a-9c41-5b2e7d9f0a11', 1795166440000);
INSERT INTO agent_sessions (conversation_id, agent_id, session_id, model, cwd, updated_at) VALUES ('c7e2a9f0-1b3d-4c5e-8f60-a1b2c3d4e5f6', 'amr', 'amr-0001', NULL, '/home/dev/od-data/projects/3f6a1c52-8d0b-4e7a-9c41-5b2e7d9f0a11', 1795166440000);
INSERT INTO messages (id, conversation_id, role, content, agent_id, agent_name, run_status, events_json, session_mode, started_at, ended_at, position, created_at) VALUES ('11111111-aaaa-4bbb-8ccc-000000000001', '9a4d2e10-6b7c-4f35-a1d8-0c3e5f7b9d22', 'user', 'Build the landing page and add a centred hero section. If the payment widget needs a key, the test one is sk_live_Zq8LkP0vXa9TbNq8Zr2LkP0v.', NULL, NULL, NULL, NULL, 'design', NULL, NULL, 0, 1795166040000);
INSERT INTO messages (id, conversation_id, role, content, agent_id, agent_name, run_status, events_json, session_mode, started_at, ended_at, position, created_at) VALUES ('11111111-aaaa-4bbb-8ccc-000000000002', '9a4d2e10-6b7c-4f35-a1d8-0c3e5f7b9d22', 'assistant', 'I''ll build the page first to see where it stands.The build fails because `src/main.js` imports `./hero.css`, which doesn''t exist yet. I''ll create it and build again.The build passes now. I added `src/hero.css` with a centred, 70vh hero block.', 'qwen', 'Qwen', 'succeeded', '[{"kind":"status","label":"initializing","detail":"qwen3-coder-plus"},{"kind":"status","label":"thinking"},{"kind":"thinking","text":"The build has to pass before I touch the hero. Run it first."},{"kind":"text","text":"I''ll build the page first to see where it stands."},{"kind":"tool_use","id":"item_1","name":"Bash","input":{"command":"npm run build"},"startedAt":1795166081000},{"kind":"tool_result","toolUseId":"item_1","content":"> ledger-site@0.1.0 build\n> vite build\n\nvite v7.2.1 building for production...\nerror during build:\n[vite]: Rollup failed to resolve import \"./hero.css\" from \"src/main.js\".\nnpm error code 1\nnpm error publish token ghp_Zq8LkP0vXa9TbNq8Zr2LkP0vXa9TbNq8Zr2L was not used\n","isError":true,"completedAt":1795166084000},{"kind":"text","text":"The build fails because `src/main.js` imports `./hero.css`, which doesn''t exist yet. I''ll create it and build again."},{"kind":"tool_use","id":"item_2","name":"Write","input":{"file_path":"src/hero.css","content":".hero {\n  min-height: 70vh;\n  display: grid;\n  place-items: center;\n  padding: 48px 24px;\n}\n"}},{"kind":"tool_result","toolUseId":"item_2","content":"Wrote src/hero.css","isError":false},{"kind":"tool_use","id":"item_3","name":"Bash","input":{"command":"npm run build"}},{"kind":"tool_result","toolUseId":"item_3","content":"> ledger-site@0.1.0 build\n> vite build\n\nvite v7.2.1 building for production...\n✓ 14 modules transformed.\n✓ built in 412ms\n","isError":false},{"kind":"text","text":"The build passes now. I added `src/hero.css` with a centred, 70vh hero block."},{"kind":"usage","inputTokens":18234,"outputTokens":512,"durationMs":61000,"stopReason":"end_turn"},{"kind":"done_key","key":"hero-1","runStartedAt":1795166080500,"runEndedAt":1795166141500},{"kind":"next_steps","suggestions":["Add a call to action","Pick a typeface"]}]', 'design', 1795166080000, 1795166110000, 1, 1795166080000);
INSERT INTO messages (id, conversation_id, role, content, agent_id, agent_name, run_status, events_json, session_mode, started_at, ended_at, position, created_at) VALUES ('11111111-aaaa-4bbb-8ccc-000000000003', '9a4d2e10-6b7c-4f35-a1d8-0c3e5f7b9d22', 'user', 'No, use rem for the spacing, not px.', NULL, NULL, NULL, NULL, 'design', NULL, NULL, 2, 1795166120000);
INSERT INTO messages (id, conversation_id, role, content, agent_id, agent_name, run_status, events_json, session_mode, started_at, ended_at, position, created_at) VALUES ('11111111-aaaa-4bbb-8ccc-000000000004', '9a4d2e10-6b7c-4f35-a1d8-0c3e5f7b9d22', 'assistant', 'Switching the padding to rem. The spacing is in rem now and the build still passes.', 'qwen', 'Qwen', 'running', '[{"kind":"status","label":"initializing","detail":"qwen3-coder-plus"},{"kind":"text","text":"Switching the padding to rem."},{"kind":"tool_use","id":"item_4","name":"Edit","input":{"file_path":"src/hero.css","old_string":"  padding: 48px 24px;","new_string":"  padding: 3rem 1.5rem;"}}]', 'design', 1795166160000, 1795166190000, 3, 1795166160000);
INSERT INTO message_event_batches (id, message_id, events_json, created_at) VALUES (1, '11111111-aaaa-4bbb-8ccc-000000000004', '[{"kind":"tool_result","toolUseId":"item_4","content":"Edited src/hero.css","isError":false}]', 1795166160001);
INSERT INTO message_event_batches (id, message_id, events_json, created_at) VALUES (2, '11111111-aaaa-4bbb-8ccc-000000000004', '[{"kind":"tool_use","id":"item_5","name":"Bash","input":{"command":"npm run build"}},{"kind":"tool_result","toolUseId":"item_5","content":"> ledger-site@0.1.0 build\n> vite build\n\nvite v7.2.1 building for production...\n✓ 14 modules transformed.\n✓ built in 412ms\n","isError":false}]', 1795166160002);
INSERT INTO message_event_batches (id, message_id, events_json, created_at) VALUES (3, '11111111-aaaa-4bbb-8ccc-000000000004', '[{"kind":"text","text":" The spacing is in rem now and the build still passes."},{"kind":"some_later_kind","note":"an event kind this adapter has never heard of"}]', 1795166160003);
INSERT INTO messages (id, conversation_id, role, content, agent_id, agent_name, run_status, events_json, session_mode, started_at, ended_at, position, created_at) VALUES ('11111111-aaaa-4bbb-8ccc-000000000005', '5d1b8c33-2e4f-4a61-b7d9-6f0a1c2e3b44', 'user', 'Change the headline to "Books that balance themselves".', NULL, NULL, NULL, NULL, 'design', NULL, NULL, 0, 1795166200000);
INSERT INTO messages (id, conversation_id, role, content, agent_id, agent_name, run_status, events_json, session_mode, started_at, ended_at, position, created_at) VALUES ('11111111-aaaa-4bbb-8ccc-000000000006', '5d1b8c33-2e4f-4a61-b7d9-6f0a1c2e3b44', 'assistant', 'Done. The headline now reads "Books that balance themselves".', 'codex', 'Codex', 'succeeded', '[{"kind":"status","label":"initializing","detail":"gpt-5.5"},{"kind":"tool_use","id":"item_1","name":"Bash","input":{"command":"sed -i ''s/Ledger/Books that balance themselves/'' index.html"}},{"kind":"tool_result","toolUseId":"item_1","content":"","isError":false},{"kind":"text","text":"Done. The headline now reads \"Books that balance themselves\"."}]', 'design', 1795166240000, 1795166270000, 1, 1795166240000);
INSERT INTO messages (id, conversation_id, role, content, agent_id, agent_name, run_status, events_json, session_mode, started_at, ended_at, position, created_at) VALUES ('11111111-aaaa-4bbb-8ccc-000000000007', 'c7e2a9f0-1b3d-4c5e-8f60-a1b2c3d4e5f6', 'user', 'Which fonts does the page use?', NULL, NULL, NULL, NULL, 'design', NULL, NULL, 0, 1795166280000);
INSERT INTO messages (id, conversation_id, role, content, agent_id, agent_name, run_status, events_json, session_mode, started_at, ended_at, position, created_at) VALUES ('11111111-aaaa-4bbb-8ccc-000000000008', 'c7e2a9f0-1b3d-4c5e-8f60-a1b2c3d4e5f6', 'assistant', 'Two: Inter for body text and Fraunces for the headline, both loaded from `src/fonts.css`.', 'amr', 'Amr', 'succeeded', '[{"kind":"text","text":"Two: Inter for body text and Fraunces for the headline, both loaded from `src/fonts.css`."}]', 'design', 1795166320000, 1795166350000, 1, 1795166320000);
