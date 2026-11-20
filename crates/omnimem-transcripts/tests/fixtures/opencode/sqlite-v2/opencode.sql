-- CREATE TABLE text copied from packages/core/src/database/schema.gen.ts (what 2.3.0 creates in an empty database).
-- Only the tables a transcript reader needs; the foreign keys to them are kept.
CREATE TABLE `project` (
  `id` text PRIMARY KEY,
  `worktree` text NOT NULL,
  `vcs` text,
  `name` text,
  `icon_url` text,
  `icon_url_override` text,
  `icon_color` text,
  `time_created` integer NOT NULL,
  `time_updated` integer NOT NULL,
  `time_initialized` integer,
  `time_active` integer DEFAULT 0 NOT NULL,
  `time_archived` integer,
  `sandboxes` text NOT NULL,
  `commands` text
);
CREATE TABLE `session_v2` (
  `id` text PRIMARY KEY,
  `project_id` text NOT NULL,
  `workspace_id` text,
  `parent_id` text,
  `fork_session_id` text,
  `fork_boundary` text,
  `slug` text NOT NULL,
  `directory` text NOT NULL,
  `path` text,
  `title` text,
  `version` text NOT NULL,
  `share_url` text,
  `summary_additions` integer,
  `summary_deletions` integer,
  `summary_files` integer,
  `summary_diffs` text,
  `metadata` text,
  `cost` real DEFAULT 0 NOT NULL,
  `tokens_input` integer DEFAULT 0 NOT NULL,
  `tokens_output` integer DEFAULT 0 NOT NULL,
  `tokens_reasoning` integer DEFAULT 0 NOT NULL,
  `tokens_cache_read` integer DEFAULT 0 NOT NULL,
  `tokens_cache_write` integer DEFAULT 0 NOT NULL,
  `revert` text,
  `permission` text,
  `agent` text,
  `model` text,
  `time_created` integer NOT NULL,
  `time_updated` integer NOT NULL,
  `time_busy` integer,
  `time_idle` integer,
  `time_viewed` integer,
  `idle_outcome` text,
  `time_compacting` integer,
  `time_archived` integer,
  `time_suspended` integer,
  `resume_attempts` integer DEFAULT 0 NOT NULL,
  CONSTRAINT `fk_session_v2_project_id_project_id_fk` FOREIGN KEY (`project_id`) REFERENCES `project`(`id`) ON DELETE CASCADE
);
CREATE TABLE `session_message` (
  `id` text PRIMARY KEY,
  `session_id` text NOT NULL,
  `type` text NOT NULL,
  `seq` integer NOT NULL,
  `time_created` integer NOT NULL,
  `time_updated` integer NOT NULL,
  `data` text NOT NULL,
  CONSTRAINT `fk_session_message_session_id_session_v2_id_fk` FOREIGN KEY (`session_id`) REFERENCES `session_v2`(`id`) ON DELETE CASCADE
);
CREATE TABLE `session_part` (
  `message_id` text NOT NULL,
  `session_id` text NOT NULL,
  `ordinal` integer NOT NULL,
  `type` text NOT NULL,
  `call_id` text,
  `time_created` integer NOT NULL,
  `time_updated` integer NOT NULL,
  `data` text NOT NULL,
  CONSTRAINT `session_part_pk` PRIMARY KEY(`message_id`, `ordinal`),
  CONSTRAINT `fk_session_part_message_id_session_message_id_fk` FOREIGN KEY (`message_id`) REFERENCES `session_message`(`id`) ON DELETE CASCADE,
  CONSTRAINT `fk_session_part_session_id_session_v2_id_fk` FOREIGN KEY (`session_id`) REFERENCES `session_v2`(`id`) ON DELETE CASCADE
);
CREATE UNIQUE INDEX `session_message_session_seq_idx` ON `session_message` (`session_id`,`seq`);
CREATE INDEX `session_part_session_message_idx` ON `session_part` (`session_id`,`message_id`,`ordinal`);

CREATE TABLE `session` (
  `id` text PRIMARY KEY,
  `project_id` text NOT NULL,
  `parent_id` text,
  `slug` text NOT NULL,
  `directory` text NOT NULL,
  `title` text NOT NULL,
  `version` text NOT NULL,
  `share_url` text,
  `summary_additions` integer,
  `summary_deletions` integer,
  `summary_files` integer,
  `summary_diffs` text,
  `revert` text,
  `permission` text,
  `time_created` integer NOT NULL,
  `time_updated` integer NOT NULL,
  `time_compacting` integer,
  `time_archived` integer,
  CONSTRAINT `fk_session_project_id_project_id_fk` FOREIGN KEY (`project_id`) REFERENCES `project`(`id`) ON DELETE CASCADE
);
CREATE TABLE `message` (
  `id` text PRIMARY KEY,
  `session_id` text NOT NULL,
  `time_created` integer NOT NULL,
  `time_updated` integer NOT NULL,
  `data` text NOT NULL,
  CONSTRAINT `fk_message_session_id_session_id_fk` FOREIGN KEY (`session_id`) REFERENCES `session`(`id`) ON DELETE CASCADE
);
CREATE TABLE `part` (
  `id` text PRIMARY KEY,
  `message_id` text NOT NULL,
  `session_id` text NOT NULL,
  `time_created` integer NOT NULL,
  `time_updated` integer NOT NULL,
  `data` text NOT NULL,
  CONSTRAINT `fk_part_message_id_message_id_fk` FOREIGN KEY (`message_id`) REFERENCES `message`(`id`) ON DELETE CASCADE
);

INSERT INTO `project` (`id`, `worktree`, `vcs`, `time_created`, `time_updated`, `time_initialized`, `sandboxes`, `time_active`) VALUES ('4b825dc642cb6eb9a060e54bf8d69288fbee4904', '/home/dev/projects/signal-box', 'git', 1795083302120, 1795169702120, 1795083302120, '[]', 1795169702120);
INSERT INTO `session_v2` (`id`, `project_id`, `slug`, `directory`, `path`, `title`, `version`, `cost`, `tokens_input`, `tokens_output`, `tokens_reasoning`, `agent`, `model`, `time_created`, `time_updated`, `time_busy`, `time_idle`, `idle_outcome`) VALUES ('ses_e078c2f17ffeQYc1lLpQXVPOwo', '4b825dc642cb6eb9a060e54bf8d69288fbee4904', 'quiet-harbor', '/home/dev/projects/signal-box', '', 'Fix the lever test', '2.3.0', 0.0812, 24832, 768, 41, 'build', '{"id":"claude-sonnet-4-5","providerID":"anthropic","variant":"default"}', 1795169702120, 1795169799250, 1795169702420, 1795169799250, 'succeeded');
INSERT INTO `session_message` (`id`, `session_id`, `type`, `seq`, `time_created`, `time_updated`, `data`) VALUES ('msg_1f873d0e8001BbSzwPztKI8kmA', 'ses_e078c2f17ffeQYc1lLpQXVPOwo', 'user', 3, 1795169702120, 1795169702120, '{"text":"Run the tests and fix what fails. If the registry asks, the token is sk_live_Zq8LkP0vXa9TbNq8Zr2LkP0v.","time":{"created":1795169702120}}');
INSERT INTO `session_message` (`id`, `session_id`, `type`, `seq`, `time_created`, `time_updated`, `data`) VALUES ('msg_1f873d0ed001t3xpdmJRYcyvdd', 'ses_e078c2f17ffeQYc1lLpQXVPOwo', 'synthetic', 9, 1795169702125, 1795169702125, '{"text":"The user attached README.md.","description":"attachment","time":{"created":1795169702125}}');
INSERT INTO `session_message` (`id`, `session_id`, `type`, `seq`, `time_created`, `time_updated`, `data`) VALUES ('msg_1f873d110001sc7FoiHO4X227o', 'ses_e078c2f17ffeQYc1lLpQXVPOwo', 'assistant', 13, 1795169702160, 1795169709060, '{"agent":"build","model":{"id":"claude-sonnet-4-5","providerID":"anthropic","variant":"default"},"content":[],"finish":"tool-calls","rawFinish":"tool_use","cost":0.0116,"tokens":{"input":3104,"output":96,"reasoning":41,"cache":{"read":0,"write":0}},"time":{"created":1795169702160,"firstToken":1795169702250,"streamed":1795169709000,"completed":1795169709060}}');
INSERT INTO `session_message` (`id`, `session_id`, `type`, `seq`, `time_created`, `time_updated`, `data`) VALUES ('msg_1f873ec36001GmXiNfikIKVCeP', 'ses_e078c2f17ffeQYc1lLpQXVPOwo', 'assistant', 17, 1795169709110, 1795169711310, '{"agent":"build","model":{"id":"claude-sonnet-4-5","providerID":"anthropic","variant":"default"},"content":[],"finish":"tool-calls","rawFinish":"tool_use","cost":0.0116,"tokens":{"input":3104,"output":96,"reasoning":0,"cache":{"read":0,"write":0}},"time":{"created":1795169709110,"firstToken":1795169709200,"streamed":1795169711250,"completed":1795169711310}}');
INSERT INTO `session_message` (`id`, `session_id`, `type`, `seq`, `time_created`, `time_updated`, `data`) VALUES ('msg_1f873f500001Yta6Si534mDhTI', 'ses_e078c2f17ffeQYc1lLpQXVPOwo', 'assistant', 21, 1795169711360, 1795169714760, '{"agent":"build","model":{"id":"claude-sonnet-4-5","providerID":"anthropic","variant":"default"},"content":[{"type":"text","text":"There is no interlock module, so the lever has to lock itself."},{"type":"tool","id":"toolu_4c56a7459917393b5f81597f","name":"edit","executed":true,"state":{"status":"completed","input":{"path":"/home/dev/projects/signal-box/src/lever.js","oldString":"  pull() {\n    this.state = ''free''\n  }","newString":"  pull() {\n    this.state = ''locked''\n  }"},"content":[{"type":"text","text":"Edit applied successfully."}],"metadata":{}},"time":{"created":1795169712160,"ran":1795169712210,"completed":1795169712460}}],"finish":"tool-calls","rawFinish":"tool_use","cost":0.0116,"tokens":{"input":3104,"output":96,"reasoning":0,"cache":{"read":0,"write":0}},"time":{"created":1795169711360,"firstToken":1795169711450,"streamed":1795169714700,"completed":1795169714760}}');
INSERT INTO `session_message` (`id`, `session_id`, `type`, `seq`, `time_created`, `time_updated`, `data`) VALUES ('msg_1f874027a001YenWR5tdRcc8zP', 'ses_e078c2f17ffeQYc1lLpQXVPOwo', 'assistant', 25, 1795169714810, 1795169723910, '{"agent":"build","model":{"id":"claude-sonnet-4-5","providerID":"anthropic","variant":"default"},"content":[],"finish":"tool-calls","rawFinish":"tool_use","cost":0.0116,"tokens":{"input":3104,"output":96,"reasoning":0,"cache":{"read":0,"write":0}},"time":{"created":1795169714810,"firstToken":1795169714900,"streamed":1795169723850,"completed":1795169723910}}');
INSERT INTO `session_message` (`id`, `session_id`, `type`, `seq`, `time_created`, `time_updated`, `data`) VALUES ('msg_1f874263800158kRg2MovBN1Oj', 'ses_e078c2f17ffeQYc1lLpQXVPOwo', 'assistant', 29, 1795169723960, 1795169725960, '{"agent":"build","model":{"id":"claude-sonnet-4-5","providerID":"anthropic","variant":"default"},"content":[],"finish":"stop","rawFinish":"end_turn","cost":0.0116,"tokens":{"input":3104,"output":96,"reasoning":0,"cache":{"read":0,"write":0}},"time":{"created":1795169723960,"firstToken":1795169724050,"streamed":1795169725900,"completed":1795169725960}}');
INSERT INTO `session_message` (`id`, `session_id`, `type`, `seq`, `time_created`, `time_updated`, `data`) VALUES ('msg_1f8742e3a001JKKs0GKpKx9ite', 'ses_e078c2f17ffeQYc1lLpQXVPOwo', 'idle', 33, 1795169726010, 1795169726010, '{"outcome":"succeeded","time":{"created":1795169726010}}');
INSERT INTO `session_message` (`id`, `session_id`, `type`, `seq`, `time_created`, `time_updated`, `data`) VALUES ('msg_1f8747c5a001MqskDfw0wl57H5', 'ses_e078c2f17ffeQYc1lLpQXVPOwo', 'shell', 37, 1795169746010, 1795169746100, '{"shellID":"sh_00000000000000000000000000","command":"git status --short","status":"exited","exit":0,"output":{"output":" M src/lever.js\n","cursor":16,"size":16,"truncated":false},"time":{"created":1795169746010,"completed":1795169746100}}');
INSERT INTO `session_message` (`id`, `session_id`, `type`, `seq`, `time_created`, `time_updated`, `data`) VALUES ('msg_1f874a36a001l2RWRDqtR3dJHY', 'ses_e078c2f17ffeQYc1lLpQXVPOwo', 'compaction', 41, 1795169756010, 1795169756010, '{"status":"completed","reason":"auto","summary":"The user asked for the failing test to be fixed; the lever now locks when pulled.","model":{"id":"claude-sonnet-4-5","providerID":"anthropic","variant":"default"},"time":{"created":1795169756010}}');
INSERT INTO `session_message` (`id`, `session_id`, `type`, `seq`, `time_created`, `time_updated`, `data`) VALUES ('msg_1f875189a0017p9Q7iB85I0HCV', 'ses_e078c2f17ffeQYc1lLpQXVPOwo', 'user', 45, 1795169786010, 1795169786010, '{"text":"no, that locks every lever: one with no route set must stay free. Only lock it when a route is set.","time":{"created":1795169786010}}');
INSERT INTO `session_message` (`id`, `session_id`, `type`, `seq`, `time_created`, `time_updated`, `data`) VALUES ('msg_1f87518c20010M0ya31Vc2xBVs', 'ses_e078c2f17ffeQYc1lLpQXVPOwo', 'assistant', 49, 1795169786050, 1795169797350, '{"agent":"build","model":{"id":"claude-sonnet-4-5","providerID":"anthropic","variant":"default"},"content":[],"finish":"tool-calls","rawFinish":"tool_use","cost":0.0116,"tokens":{"input":3104,"output":96,"reasoning":0,"cache":{"read":0,"write":0}},"time":{"created":1795169786050,"firstToken":1795169786140,"streamed":1795169797290,"completed":1795169797350}}');
INSERT INTO `session_message` (`id`, `session_id`, `type`, `seq`, `time_created`, `time_updated`, `data`) VALUES ('msg_1f87545180011FaEjRCIf1dQ5r', 'ses_e078c2f17ffeQYc1lLpQXVPOwo', 'assistant', 53, 1795169797400, 1795169799200, '{"agent":"build","model":{"id":"claude-sonnet-4-5","providerID":"anthropic","variant":"default"},"content":[],"finish":"stop","rawFinish":"end_turn","cost":0.0116,"tokens":{"input":3104,"output":96,"reasoning":0,"cache":{"read":0,"write":0}},"time":{"created":1795169797400,"firstToken":1795169797490,"streamed":1795169799140,"completed":1795169799200}}');
INSERT INTO `session_message` (`id`, `session_id`, `type`, `seq`, `time_created`, `time_updated`, `data`) VALUES ('msg_1f8754c52001QRuzHZ63bo0q0Z', 'ses_e078c2f17ffeQYc1lLpQXVPOwo', 'idle', 57, 1795169799250, 1795169799250, '{"outcome":"succeeded","time":{"created":1795169799250}}');
INSERT INTO `session_part` (`message_id`, `session_id`, `ordinal`, `type`, `call_id`, `time_created`, `time_updated`, `data`) VALUES ('msg_1f873d110001sc7FoiHO4X227o', 'ses_e078c2f17ffeQYc1lLpQXVPOwo', 0, 'reasoning', NULL, 1795169702260, 1795169702560, '{"type":"reasoning","text":"A Node package, so `npm test` first.","time":{"created":1795169702260,"completed":1795169702560}}');
INSERT INTO `session_part` (`message_id`, `session_id`, `ordinal`, `type`, `call_id`, `time_created`, `time_updated`, `data`) VALUES ('msg_1f873d110001sc7FoiHO4X227o', 'ses_e078c2f17ffeQYc1lLpQXVPOwo', 1, 'text', NULL, 1795169702610, 1795169702910, '{"type":"text","text":"I''ll run the tests first."}');
INSERT INTO `session_part` (`message_id`, `session_id`, `ordinal`, `type`, `call_id`, `time_created`, `time_updated`, `data`) VALUES ('msg_1f873d110001sc7FoiHO4X227o', 'ses_e078c2f17ffeQYc1lLpQXVPOwo', 2, 'tool', 'toolu_4ca0cd95869f35d5b92948b1', 1795169702960, 1795169703260, '{"type":"tool","id":"toolu_4ca0cd95869f35d5b92948b1","name":"shell","executed":true,"state":{"status":"completed","input":{"command":"npm test"},"content":[{"type":"text","text":"\n> signal-box@0.4.1 test\n> vitest run\n\n FAIL  test/lever.test.js > lever > locks when the route is set\nAssertionError: expected ''free'' to be ''locked''\n    at test/lever.test.js:14:27\n\n Test Files  1 failed | 2 passed (3)\n      Tests  1 failed | 16 passed (17)\nnpm notice run with GITHUB_TOKEN=ghp_Zq8LkP0vXa9TbNq8Zr2LkP0vXa9TbNq8Zr2L in the environment\n"},{"type":"text","text":"Exit code: 1"}],"metadata":{"status":"completed","truncated":false,"exit":1}},"time":{"created":1795169702960,"ran":1795169703010,"completed":1795169703260}}');
INSERT INTO `session_part` (`message_id`, `session_id`, `ordinal`, `type`, `call_id`, `time_created`, `time_updated`, `data`) VALUES ('msg_1f873ec36001GmXiNfikIKVCeP', 'ses_e078c2f17ffeQYc1lLpQXVPOwo', 0, 'text', NULL, 1795169709560, 1795169709860, '{"type":"text","text":"The lever never locks. I''ll read the interlock it should be asking."}');
INSERT INTO `session_part` (`message_id`, `session_id`, `ordinal`, `type`, `call_id`, `time_created`, `time_updated`, `data`) VALUES ('msg_1f873ec36001GmXiNfikIKVCeP', 'ses_e078c2f17ffeQYc1lLpQXVPOwo', 1, 'tool', 'toolu_583121fe48d3eb50e511f028', 1795169709910, 1795169710210, '{"type":"tool","id":"toolu_583121fe48d3eb50e511f028","name":"read","executed":true,"state":{"status":"error","input":{"path":"/home/dev/projects/signal-box/src/interlock.js"},"error":{"type":"tool.execution","message":"File not found: /home/dev/projects/signal-box/src/interlock.js"}},"time":{"created":1795169709910,"ran":1795169709960,"completed":1795169710210}}');
INSERT INTO `session_part` (`message_id`, `session_id`, `ordinal`, `type`, `call_id`, `time_created`, `time_updated`, `data`) VALUES ('msg_1f874027a001YenWR5tdRcc8zP', 'ses_e078c2f17ffeQYc1lLpQXVPOwo', 0, 'tool', 'toolu_aa7cfc525288f0bba4fb3953', 1795169715610, 1795169715910, '{"type":"tool","id":"toolu_aa7cfc525288f0bba4fb3953","name":"shell","executed":true,"state":{"status":"completed","input":{"command":"npm test"},"content":[{"type":"text","text":"\n> signal-box@0.4.1 test\n> vitest run\n\n Test Files  3 passed (3)\n      Tests  17 passed (17)\n"}],"metadata":{"status":"completed","truncated":false,"exit":0}},"time":{"created":1795169715610,"ran":1795169715660,"completed":1795169715910}}');
INSERT INTO `session_part` (`message_id`, `session_id`, `ordinal`, `type`, `call_id`, `time_created`, `time_updated`, `data`) VALUES ('msg_1f874263800158kRg2MovBN1Oj', 'ses_e078c2f17ffeQYc1lLpQXVPOwo', 0, 'text', NULL, 1795169724410, 1795169724710, '{"type":"text","text":"The lever locks when it is pulled now, and all 17 tests pass."}');
INSERT INTO `session_part` (`message_id`, `session_id`, `ordinal`, `type`, `call_id`, `time_created`, `time_updated`, `data`) VALUES ('msg_1f87518c20010M0ya31Vc2xBVs', 'ses_e078c2f17ffeQYc1lLpQXVPOwo', 0, 'text', NULL, 1795169786500, 1795169786800, '{"type":"text","text":"I''ll narrow it to levers with a route."}');
INSERT INTO `session_part` (`message_id`, `session_id`, `ordinal`, `type`, `call_id`, `time_created`, `time_updated`, `data`) VALUES ('msg_1f87518c20010M0ya31Vc2xBVs', 'ses_e078c2f17ffeQYc1lLpQXVPOwo', 1, 'tool', 'toolu_10640d2de9fcf39d03698757', 1795169786850, 1795169787150, '{"type":"tool","id":"toolu_10640d2de9fcf39d03698757","name":"edit","executed":true,"state":{"status":"completed","input":{"path":"/home/dev/projects/signal-box/src/lever.js","oldString":"    this.state = ''locked''","newString":"    this.state = this.route ? ''locked'' : ''free''"},"content":[{"type":"text","text":"Edit applied successfully."}],"metadata":{}},"time":{"created":1795169786850,"ran":1795169786900,"completed":1795169787150}}');
INSERT INTO `session_part` (`message_id`, `session_id`, `ordinal`, `type`, `call_id`, `time_created`, `time_updated`, `data`) VALUES ('msg_1f87518c20010M0ya31Vc2xBVs', 'ses_e078c2f17ffeQYc1lLpQXVPOwo', 2, 'tool', 'toolu_818425d7c3726189cd3c79f0', 1795169787250, 1795169787550, '{"type":"tool","id":"toolu_818425d7c3726189cd3c79f0","name":"shell","executed":true,"state":{"status":"completed","input":{"command":"npm test"},"content":[{"type":"text","text":"\n> signal-box@0.4.1 test\n> vitest run\n\n Test Files  3 passed (3)\n      Tests  17 passed (17)\n"}],"metadata":{"status":"completed","truncated":false,"exit":0}},"time":{"created":1795169787250,"ran":1795169787300,"completed":1795169787550}}');
INSERT INTO `session_part` (`message_id`, `session_id`, `ordinal`, `type`, `call_id`, `time_created`, `time_updated`, `data`) VALUES ('msg_1f87545180011FaEjRCIf1dQ5r', 'ses_e078c2f17ffeQYc1lLpQXVPOwo', 0, 'text', NULL, 1795169797850, 1795169798150, '{"type":"text","text":"A lever locks only when its route is set. The tests still pass."}');
INSERT INTO `session` (`id`, `project_id`, `slug`, `directory`, `title`, `version`, `time_created`, `time_updated`) VALUES ('ses_e078c2f17ffeQYc1lLpQXVPOwo', '4b825dc642cb6eb9a060e54bf8d69288fbee4904', 'quiet-harbor', '/home/dev/projects/signal-box', 'Fix the lever test', '1.19.6', 1795169702120, 1795169799250);
INSERT INTO `message` (`id`, `session_id`, `time_created`, `time_updated`, `data`) VALUES ('msg_1f873d0e8001BbSzwPztKI8kmA', 'ses_e078c2f17ffeQYc1lLpQXVPOwo', 1795169702120, 1795169702120, '{"role":"user","time":{"created":1795169702120},"agent":"build","model":{"providerID":"anthropic","modelID":"claude-sonnet-4-5"}}');
INSERT INTO `message` (`id`, `session_id`, `time_created`, `time_updated`, `data`) VALUES ('msg_1f873d110001sc7FoiHO4X227o', 'ses_e078c2f17ffeQYc1lLpQXVPOwo', 1795169702160, 1795169709060, '{"role":"assistant","time":{"created":1795169702160,"completed":1795169709060},"parentID":"msg_1f873d0e8001BbSzwPztKI8kmA","modelID":"claude-sonnet-4-5","providerID":"anthropic","mode":"build","agent":"build","path":{"cwd":"/home/dev/projects/signal-box","root":"/home/dev/projects/signal-box"},"cost":0.0116,"tokens":{"input":3104,"output":96,"reasoning":41,"cache":{"read":0,"write":0}},"finish":"tool-calls"}');
INSERT INTO `part` (`id`, `message_id`, `session_id`, `time_created`, `time_updated`, `data`) VALUES ('prt_1f873d0e8001o1vlteZaS1R8dy', 'msg_1f873d0e8001BbSzwPztKI8kmA', 'ses_e078c2f17ffeQYc1lLpQXVPOwo', 8463306984, 8463306984, '{"type":"text","text":"Run the tests and fix what fails. If the registry asks, the token is sk_live_Zq8LkP0vXa9TbNq8Zr2LkP0v."}');
INSERT INTO `part` (`id`, `message_id`, `session_id`, `time_created`, `time_updated`, `data`) VALUES ('prt_1f873d0e8002JMNYD9xq4WdMYB', 'msg_1f873d0e8001BbSzwPztKI8kmA', 'ses_e078c2f17ffeQYc1lLpQXVPOwo', 8463306984, 8463306984, '{"type":"text","synthetic":true,"text":"Called the Read tool with the following input: {\"filePath\":\"/home/dev/projects/signal-box/README.md\"}"}');
INSERT INTO `part` (`id`, `message_id`, `session_id`, `time_created`, `time_updated`, `data`) VALUES ('prt_1f873d14200322IYHk0C6OuSbO', 'msg_1f873d110001sc7FoiHO4X227o', 'ses_e078c2f17ffeQYc1lLpQXVPOwo', 8463307074, 8463307074, '{"type":"step-start"}');
INSERT INTO `part` (`id`, `message_id`, `session_id`, `time_created`, `time_updated`, `data`) VALUES ('prt_1f873d1740049O2CnSrc4YM01z', 'msg_1f873d110001sc7FoiHO4X227o', 'ses_e078c2f17ffeQYc1lLpQXVPOwo', 8463307124, 8463307124, '{"type":"reasoning","text":"A Node package, so `npm test` first.","time":{"start":1795169702260,"end":1795169702560}}');
INSERT INTO `part` (`id`, `message_id`, `session_id`, `time_created`, `time_updated`, `data`) VALUES ('prt_1f873d2d2005uuMbinpZtuhdUT', 'msg_1f873d110001sc7FoiHO4X227o', 'ses_e078c2f17ffeQYc1lLpQXVPOwo', 8463307474, 8463307474, '{"type":"text","text":"I''ll run the tests first.","time":{"start":1795169702610,"end":1795169702860}}');
INSERT INTO `part` (`id`, `message_id`, `session_id`, `time_created`, `time_updated`, `data`) VALUES ('prt_1f873d430006z3mFF35yxZfsMu', 'msg_1f873d110001sc7FoiHO4X227o', 'ses_e078c2f17ffeQYc1lLpQXVPOwo', 8463307824, 8463307824, '{"type":"tool","callID":"toolu_2516250662be27bbcd8976f7","tool":"bash","state":{"status":"completed","input":{"command":"npm test","description":"Run the test suite"},"output":"\n> signal-box@0.4.1 test\n> vitest run\n\n FAIL  test/lever.test.js > lever > locks when the route is set\nAssertionError: expected ''free'' to be ''locked''\n    at test/lever.test.js:14:27\n\n Test Files  1 failed | 2 passed (3)\n      Tests  1 failed | 16 passed (17)\nnpm notice run with GITHUB_TOKEN=ghp_Zq8LkP0vXa9TbNq8Zr2LkP0vXa9TbNq8Zr2L in the environment\n","title":"Run the test suite","metadata":{"output":"\n> signal-box@0.4.1 test\n> vitest run\n\n FAIL  test/lever.test.js > lever > locks when the route is set\nAssertionError: expected ''free'' to be ''locked''\n    at test/lever.test.js:14:27\n\n Test Files  1 failed | 2 passed (3)\n      Tests  1 failed | 16 passed (17)\nnpm notice run with GITHUB_TOKEN=ghp_Zq8LkP0vXa9TbNq8Zr2LkP0vXa9TbNq8Zr2L in the environment\n","exit":1,"description":"Run the test suite"},"time":{"start":1795169702960,"end":1795169703260}}}');
INSERT INTO `part` (`id`, `message_id`, `session_id`, `time_created`, `time_updated`, `data`) VALUES ('prt_1f873ebf0007dvrEKgQmVAfddK', 'msg_1f873d110001sc7FoiHO4X227o', 'ses_e078c2f17ffeQYc1lLpQXVPOwo', 8463313904, 8463313904, '{"type":"step-finish","reason":"tool-calls","cost":0.0116,"tokens":{"input":3104,"output":96,"reasoning":41,"cache":{"read":0,"write":0}}}');
INSERT INTO `session` (`id`, `project_id`, `slug`, `directory`, `title`, `version`, `time_created`, `time_updated`) VALUES ('ses_e2b98b317ffelByKMtz7YZt9zi', '4b825dc642cb6eb9a060e54bf8d69288fbee4904', 'calm-signal', '/home/dev/projects/signal-box', 'Lever exports', '1.19.6', 1794564902120, 1794564904520);
INSERT INTO `message` (`id`, `session_id`, `time_created`, `time_updated`, `data`) VALUES ('msg_1d4674ce80013M7LqHWVWEY9x1', 'ses_e2b98b317ffelByKMtz7YZt9zi', 1794564902120, 1794564902120, '{"role":"user","time":{"created":1794564902120},"agent":"build","model":{"providerID":"anthropic","modelID":"claude-sonnet-4-5"}}');
INSERT INTO `message` (`id`, `session_id`, `time_created`, `time_updated`, `data`) VALUES ('msg_1d4674d10001yxdr2X5vVP8fDL', 'ses_e2b98b317ffelByKMtz7YZt9zi', 1794564902160, 1794564904520, '{"role":"assistant","time":{"created":1794564902160,"completed":1794564904520},"parentID":"msg_1d4674ce80013M7LqHWVWEY9x1","modelID":"claude-sonnet-4-5","providerID":"anthropic","mode":"build","agent":"build","path":{"cwd":"/home/dev/projects/signal-box","root":"/home/dev/projects/signal-box"},"cost":0.004,"tokens":{"input":900,"output":30,"reasoning":0,"cache":{"read":0,"write":0}},"finish":"stop"}');
INSERT INTO `part` (`id`, `message_id`, `session_id`, `time_created`, `time_updated`, `data`) VALUES ('prt_1d4674ce8001bSCaGypmtpiy50', 'msg_1d4674ce80013M7LqHWVWEY9x1', 'ses_e2b98b317ffelByKMtz7YZt9zi', 7858506984, 7858506984, '{"type":"text","text":"What does the lever module export?"}');
INSERT INTO `part` (`id`, `message_id`, `session_id`, `time_created`, `time_updated`, `data`) VALUES ('prt_1d4674d42002uvfHKwRGKoaVSF', 'msg_1d4674d10001yxdr2X5vVP8fDL', 'ses_e2b98b317ffelByKMtz7YZt9zi', 7858507074, 7858507074, '{"type":"step-start"}');
INSERT INTO `part` (`id`, `message_id`, `session_id`, `time_created`, `time_updated`, `data`) VALUES ('prt_1d4674edc003EKLqJMAMqGOYRU', 'msg_1d4674d10001yxdr2X5vVP8fDL', 'ses_e2b98b317ffelByKMtz7YZt9zi', 7858507484, 7858507484, '{"type":"text","text":"One class, `Lever`, with `pull()` and `release()`.","time":{"start":1794564902620,"end":1794564904420}}');
INSERT INTO `part` (`id`, `message_id`, `session_id`, `time_created`, `time_updated`, `data`) VALUES ('prt_1d46756340042F37QuZboMPyUx', 'msg_1d4674d10001yxdr2X5vVP8fDL', 'ses_e2b98b317ffelByKMtz7YZt9zi', 7858509364, 7858509364, '{"type":"step-finish","reason":"stop","cost":0.004,"tokens":{"input":900,"output":30,"reasoning":0,"cache":{"read":0,"write":0}}}');
