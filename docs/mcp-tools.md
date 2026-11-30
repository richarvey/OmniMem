# MCP Tool Reference

All 50 tools, grouped by what they're for. The names, parameters and defaults of the 48 that came from 6.x are what 6.x sent, plus a few optional parameters, so an agent that knew OmniMem 6 knows OmniMem 7. Two are new: `end_validity` (7.0.12) and `submit_session_log` (7.2). Each tool's description says what it is for, when to use it and not its neighbour, what comes back and what it changes; each parameter carries its own description in the schema; and each tool is marked read-only, repeatable or destructive (MCP's tool annotations), so a client knows which calls it can make without asking. The longer guidance is in `docs/agent-guide.md`.

You don't have to teach your agent any of this. The server sends its operating instructions in the MCP `instructions` field on connect, and each tool carries its own description, so agents pick most of it up by themselves. This page is for you.

The server lives at `http://127.0.0.1:8765/mcp` (streamable HTTP; SSE has gone). Writing your own client? A response sent as an event stream opens with an empty `data:` event, the priming event the MCP spec allows so a client can resume, so skip events with no data rather than taking the first `data:` line.

## Core memory

| Tool | What it does |
|---|---|
| `remember(content, project?, tags?, namespace?, force?, mode?, licence?, provenance?, valid_from?, valid_to?)` | Store a memory with automatic dedup. `valid_from` says when the claim became true if not now, and `valid_to` when it stopped, as an ISO date, a timestamp or a phrase ([bi-temporal memory](bitemporal.md)). When the new memory says something changed ("moved to", "switched to", "now") and a close neighbour is still believed, the result carries `may_supersede` (its key, content and similarity), so you can propose a `supersedes` resolution. It changes nothing by itself. `namespace` is `episodic` (default), `project`, `knowledge` or `preference`. In `full` mode (the default, from `INGEST_MODE`) facts are extracted in the background and preferences routed to the preference namespace; `raw` stores it verbatim. Returns the near-duplicate instead of storing when one exists, unless `force=True`. `licence` defaults to `own` (or `unknown` for knowledge) and `provenance` to `concluded` (`asserted` for preferences, `retrieved` for knowledge) |
| `remember_document(content, chunk_strategy?, project?, tags?, namespace?, chunk_size?, mode?, licence?, provenance?)` | Index a long document as linked chunks sharing a `doc_id`. Strategies: `turn_pairs`, `sentences`, `paragraphs` (default) or `fixed_tokens` (`chunk_size` words, default 200). `licence` and `provenance` apply to every chunk |
| `recall(query, top_k?, namespaces?, project_filter?, expand_queries?, domain_filter?, valid_at?, known_at?)` | Semantic search across the namespaces, abandoned-approach warnings first. `top_k` (default 5) is a ceiling: results under `RECALL_MIN_SCORE` are dropped and ones in the weak band are flagged `weak_match`. `domain_filter` searches every project declaring a work-type domain. `expand_queries` rephrases the query with Claude Haiku when `ANTHROPIC_API_KEY` is set; without it the original query is searched alone. Each result's `score` is what it was ranked by, after recency, experience, lifecycle and the rest; `similarity` is the raw similarity that `RECALL_MIN_SCORE` and `RECALL_WEAK_SCORE` are compared with. An extracted fact or preference carries `as_of`, the day its source was written. Every hit carries `trust` ([trust](features.md#trust)): an unconfirmed `candidate` or a `disputed` memory ranks a little lower, a `rejected` one never comes back, and a superseded one is folded into the memory that replaced it, listed under that hit's `replaces`. `valid_at` asks what was true at a time and `known_at` what OmniMem believed then; without them a memory whose `valid_to` has passed still comes back, ranked lower and carrying its `valid_to` ([bi-temporal memory](bitemporal.md)). A trailing `licence_notice` lists results nobody has classified yet A hit that daydream suggested and no person has confirmed carries a `caveat` saying so (7.2): treat it as a lead |
| `recall_index(query, top_k?, namespaces?, project_filter?, snippet_length?, expand_queries?, domain_filter?, valid_at?, known_at?)` | The lightweight version: ranked snippets (150 characters by default) and keys, no full content. `top_k` defaults to 10. Takes `recall`'s `valid_at` and `known_at` |
| `recall_detail(keys)` | Full content for chosen keys, usually after `recall_index()`, with each memory's `trust` and its `valid_from`, `valid_to`, `recorded_at` and `retired_at` |
| `deprioritise(key_or_query, reason, reinstate_hints?)` | Turn a memory down to 0.2x without deleting it. Hints bring it back when a later query matches them. Facts extracted from it go with it (as they do for `archive` and `forget`), and `reinstate` brings them back |
| `archive(key_or_query, reason?)` | Keep it stored but out of recall |
| `end_validity(key, valid_to?, reason?)` | Record that a memory stopped being true when nothing replaces it ("we stopped using Traefik"). `valid_to` defaults to now. The memory stays believed: an ordinary recall ranks it lower and shows its `valid_to`, and `valid_at` still finds it for the time it held. New in 7.0.12, the one tool 6.x didn't have. When a newer memory replaces it, resolve the pair with `supersedes` instead ([bi-temporal memory](bitemporal.md)) |
| `reinstate(key_or_query)` | Bring a deprioritised or archived memory back to active |
| `retag(key, tags?, add?, remove?)` | Replace (`tags`, `[]` clears) or adjust (`add`, `remove`) a memory's tags without re-embedding |
| `forget(key_or_query, confirm?)` | Permanent delete. Without `confirm=True` it only previews, and the preview's `hint` says so |
| `suppress_topic(topic, reason?)` | Filter a topic out of every recall, the briefing and the dead-end warnings (the hook's refusals and `warn_if_abandoned` included) until you lift it |
| `unsuppress_topic(topic)` | Lift a suppression |
| `list_suppressions()` | What's currently suppressed, with a `reasons` map for the topics that were given one |
| `find_duplicates(namespace?, threshold?, project_filter?)` | Clusters of near-identical memories (threshold 0.92 by default) |
| `check_contradictions(query?, namespace?, project_filter?, use_api?, mode?, key_a?, key_b?, outcome?, winner?, reason?, retire_loser?)` | Tier 1 heuristic scan, or tier 2 verification with Claude when `use_api=True`. `mode="resolve"` records how a linked pair was settled: `outcome` is `supersedes` (with `winner`, the current memory), `both_valid`, `both_wrong`, `false_positive` or `reopened`; `retire_loser` (`true`, `"deprioritise"` or `"archive"`) also retires the out-of-date memory (both, for `both_wrong`). The resolution is written to both memories and the pair stops warning. Under `HUMAN_APPROVAL=human` a person is asked through MCP elicitation and the result is `resolved`, `declined` or `cancelled`; a client that can't be asked gets `awaiting_approval` and the proposal waits on the settings panel's Contradictions page. See [contradiction detection](features.md#contradiction-detection) |
| `briefing(project?, include_knowledge?)` | The session-start call: project context, experience summary, stale memories, new articles, contradictions, reinstate candidates and the skill sections. Runs auto-maintenance and the auto skill scan on their intervals |

## Projects

| Tool | What it does |
|---|---|
| `set_project_context(project_name, description, stack, goals, current_state, notes?, domains?)` | Create or update a project. `domains` declares its kinds of work (`["python", "docker"]`); leave it out to keep the existing ones, pass `[]` to clear them |
| `get_project_context(project_name)` | The whole context for one project |
| `list_projects(domain?)` | Every project, or only those declaring a domain |
| `update_project_state(project_name, current_state, notes?)` | Update the state and notes without re-embedding |
| `compile_project_context(project_name, auto_save?)` | Draft a context from the project's stored memories, experience and dead ends, with suggested domains |
| `compile_project_domains(project_name, auto_save?)` | Suggest domains from the stack and the project's own recurring tags, with the evidence for each. Never removes one |
| `delete_project(project_name, confirm?, include_context?)` | Delete every memory in a project by key, not by search, so nothing gets missed. Previews without `confirm=True` |
| `deprioritise_project(project_name, confirm?, reason?, include_context?)` | Turn a whole project down to 0.2x, reversibly |
| `reinstate_project(project_name, confirm?, include_context?)` | Undo that |

## Experience and the graveyard

| Tool | What it does |
|---|---|
| `record_experience(key, effort_score, outcome, iterations?, abandoned_approaches?, breakthrough?, gotchas?, lesson?)` | How hard it was (effort 1 to 5), how it ended (`succeeded`, `pivoted`, `abandoned`), what failed, what worked, and the `lesson` that transfers. Abandoned approaches are not suppressed; they come back as a warning when a later session proposes one |
| `log_abandoned(key, name, type, reason)` | Add one dead end mid-session. `type` is `library`, `approach`, `tool`, `pattern` or `service` |
| `warn_if_abandoned(query)` | Check the graveyard before suggesting something. Looks across every project and names the one each match came from |
| `experience_summary(project?)` | Effort stats, outcomes, the graveyard and breakthroughs |
| `get_experience(key)` | Experience data for one memory |

## Skills

| Tool | What it does |
|---|---|
| `compile_skill(domain, mode?, min_reinforcement?, include_graveyard?, export_path?, description?)` | Compile a domain's experience into a `SKILL.md`. `propose` (default) returns a reviewable diff and stashes it; `write` commits only that stashed, reviewed draft, and only once a person accepts it (the client asks them, or the result is `awaiting_approval`; see `HUMAN_APPROVAL`). `export_path` mirrors the file under `SKILL_EXPORT_DIR` |
| `find_skills(query_or_domain)` | Ranked skills for a domain or a description of the work, above `SKILL_MIN_SCORE` (0.25) |
| `get_skill(skill_id)` | The whole skill body, by key, name or bare domain |
| `bless(memory_key)` | Let one strong lesson past the reinforcement gate at the next compile |
| `promote_knowledge(key, domain?, demote?, rules?)` | Keep an article forever, and with `domain` feed it into that skill's Reference section, optionally as extracted `rules` |

See [the skill compiler](skill-compiler.md) for how the gate works.

## Knowledge and classification

| Tool | What it does |
|---|---|
| `recent_knowledge(days?, feed_name?, topics?, limit?, licence?)` | Recent RSS articles, newest first. `days` defaults to 7 (max 365), `limit` to 20 (max 50). `licence="unknown"` is the classify queue |
| `set_licence(licence, keys?, feed_name?, note?)` | Record redistribution rights on stored memories, by key (up to 200) or for every article from one feed. Accepts a class or a recognised identifier such as `cc-by-4.0` |
| `set_provenance(provenance, keys)` | Reclassify where memories came from: `asserted`, `concluded` or `retrieved` (up to 200 keys) |

Extracted facts follow their source in both cases, and neither touches `updated_at`, so the skill compiler doesn't think the source changed.

## Audit, backup and housekeeping

| Tool | What it does |
|---|---|
| `submit_session_log(client, turns, model?, project?, session_id?)` | Report this session to OmniMem, for a client that keeps no log OmniMem can read: claude.ai, Claude Desktop, Le Chat, Lumo, GitLab Duo, Open Design. `client` is its id (`claude-ai`, `le-chat`, `lumo`...). Each turn is `{role, text}` with `role` one of `user`, `assistant`, `system` or `tool`; a turn that used a tool adds `tool` (its name) and may add `input`, `output`, `outcome` (`ok` or `error`) and `exit_code`. At most 2,000 turns. Secrets are taken out on arrival, an index is kept and not the conversation, and the session is recorded as the agent's own account, which counts half towards a suggestion. It returns counts only: `status` (`recorded` or `already_recorded`), `turns`, `signals` and `held_for_review`, and the `session_id` OmniMem gave the session when none was sent. It deliberately doesn't say how much was redacted, which would tell a caller whether a guess at a secret was right. `project` has to be a name a project could have. A `session_id` that belongs to a session read from the client's own log, or to one that is held, is refused: a report can only replace an earlier report. It stores no memory: `remember()` is still how to remember something now. Refused while `DAYDREAM=off`. New in 7.2 ([daydream](daydream.md)) |
| `memory_audit(project?, namespace?, include_archived?, limit?, offset?)` | Counts by state for the whole store and by `trust`, plus a paginated list (100 by default, 500 at most) with each memory's trust |
| `explain_memory(key)` | Full metadata for one memory, licence and provenance included, and since 7.0.12 its `valid_from`, `valid_to`, `recorded_at` and `retired_at` ([bi-temporal memory](bitemporal.md)) |
| `why_did_you_mention(query)` | Search the recall logs to see why something surfaced |
| `dump_to_file(filename?)` | Export everything to a JSON backup in `BACKUP_DIR`, in the 6.x format |
| `restore_from_file(filename, dry_run?)` | Restore a backup from `BACKUP_DIR`, merging rather than overwriting and re-embedding as it goes. It never raises a memory's trust: a row can't make a memory `accepted`, or bring one back from `rejected` (the result's `trust_kept` counts those), and a new extracted fact saying `accepted` comes in as `candidate` (`trust_capped`). Previews unless `dry_run=False`. A backup made with feeds (the settings panel's **Include RSS feeds**, or `omnimem export --feeds`) also adds its feeds to the reading list where they're missing, and says so under `feeds`. One made with the audit log (**Include audit log**, or `omnimem export --audit`) adds the audit rows the log doesn't have, and says so under `audit` |
| `list_backups()` | Backup files, newest first |
| `health()` | Database status, record and vector counts, model status, uptime |
| `queue_status()` | How many fact-extraction jobs are waiting. Poll it after a batch ingest |
| `reindex(namespace?)` | Reload the in-memory vectors from the database and report the counts. Kept for 6.x clients: there's no separate index to drift any more |
| `version()` | The OmniMem version |
