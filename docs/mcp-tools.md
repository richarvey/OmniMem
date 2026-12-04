# MCP Tool Reference

All 50 tools, grouped by what they're for, with their parameters and defaults. A `?` after a parameter means it's optional.

You don't have to teach your agent any of this. The server sends its operating instructions in the MCP `instructions` field on connect, and each tool carries its own description, so agents pick most of it up by themselves. This page is for you. The longer guidance for agents is in [the agent guide](agent-guide.md).

## What every tool carries

The names, parameters and defaults of the 48 tools that came from 6.x are what 6.x sent, plus a few optional parameters, so an agent that knew OmniMem 6 knows OmniMem 7. Two are new: `end_validity` (7.0.12) and `submit_session_log` (7.2).

Each tool's description says what it is for, when to use it and not its neighbour, what comes back and what it changes. Each parameter carries its own description in the schema. And each tool is marked read-only, repeatable or destructive (MCP's tool annotations), so a client knows which calls it can make without asking. The **Changes** column in the tables below is that mark:

| Changes | What it means |
|---|---|
| Read-only | Changes no memory. A recall counts as one: what it records about itself (its log, a recall count) is bookkeeping |
| Adds | Writes something new each time it is called |
| Repeatable | Writes, and calling it again with the same arguments leaves things as the first call did. Reversible changes (deprioritise, archive, suppress) and ones that replace a value (retag, a project's context) are here: no memory is lost |
| Deletes | Deletes for good. Only `forget` and `delete_project` |

## Connecting

The server lives at `http://127.0.0.1:8765/mcp` (streamable HTTP; SSE has gone). A client that starts its servers itself can use [stdio](stdio.md) instead.

Writing your own client? A response sent as an event stream opens with an empty `data:` event, the priming event the MCP spec allows so a client can resume, so skip events with no data rather than taking the first `data:` line.

## Core memory

| Tool | Changes | What it does |
|---|---|---|
| `remember(content, project?, tags?, namespace?, force?, mode?, licence?, provenance?, valid_from?, valid_to?)` | Adds | Store a memory with automatic dedup. Returns the near-duplicate instead of storing when one exists, unless `force=True`. More [below](#remember) |
| `remember_document(content, chunk_strategy?, project?, tags?, namespace?, chunk_size?, mode?, licence?, provenance?)` | Adds | Index a long document as linked chunks sharing a `doc_id`. Strategies: `turn_pairs`, `sentences`, `paragraphs` (default) or `fixed_tokens` (`chunk_size` words, default 200). `licence` and `provenance` apply to every chunk |
| `recall(query, top_k?, namespaces?, project_filter?, expand_queries?, domain_filter?, valid_at?, known_at?)` | Read-only | Semantic search across the namespaces, abandoned-approach warnings first. `top_k` (default 5) is a ceiling: results under `RECALL_MIN_SCORE` are dropped and ones in the weak band are flagged `weak_match`. More [below](#recall) |
| `recall_index(query, top_k?, namespaces?, project_filter?, snippet_length?, expand_queries?, domain_filter?, valid_at?, known_at?)` | Read-only | The lightweight version: ranked snippets (150 characters by default) and keys, no full content. `top_k` defaults to 10. Takes `recall`'s `valid_at` and `known_at` |
| `recall_detail(keys)` | Read-only | Full content for chosen keys, usually after `recall_index()`, with each memory's `trust` and its `valid_from`, `valid_to`, `recorded_at` and `retired_at` |
| `deprioritise(key_or_query, reason, reinstate_hints?)` | Repeatable | Turn a memory down to 0.2x without deleting it. Hints bring it back when a later query matches them. Facts extracted from it go with it (as they do for `archive` and `forget`), and `reinstate` brings them back |
| `archive(key_or_query, reason?)` | Repeatable | Keep it stored but out of recall |
| `end_validity(key, valid_to?, reason?)` | Repeatable | Record that a memory stopped being true when nothing replaces it ("we stopped using Traefik"). `valid_to` defaults to now. The memory stays believed: an ordinary recall ranks it lower and shows its `valid_to`, and `valid_at` still finds it for the time it held. New in 7.0.12, the first tool 6.x didn't have. When a newer memory replaces it, resolve the pair with `supersedes` instead ([bi-temporal memory](bitemporal.md)) |
| `reinstate(key_or_query)` | Repeatable | Bring a deprioritised or archived memory back to active |
| `retag(key, tags?, add?, remove?)` | Repeatable | Replace (`tags`, `[]` clears) or adjust (`add`, `remove`) a memory's tags without re-embedding |
| `forget(key_or_query, confirm?)` | Deletes | Permanent delete. Without `confirm=True` it only previews, and the preview's `hint` says so |
| `suppress_topic(topic, reason?)` | Repeatable | Filter a topic out of every recall, the briefing and the dead-end warnings (the hook's refusals and `warn_if_abandoned` included) until you lift it |
| `unsuppress_topic(topic)` | Repeatable | Lift a suppression |
| `list_suppressions()` | Read-only | What's currently suppressed, with a `reasons` map for the topics that were given one |
| `find_duplicates(namespace?, threshold?, project_filter?)` | Read-only | Clusters of near-identical memories (threshold 0.92 by default) |
| `check_contradictions(query?, namespace?, project_filter?, use_api?, mode?, key_a?, key_b?, outcome?, winner?, reason?, retire_loser?)` | Repeatable | Tier 1 heuristic scan, or tier 2 verification with Claude when `use_api=True`. `mode="resolve"` records how a linked pair was settled. More [below](#check_contradictions) |
| `briefing(project?, include_knowledge?)` | Adds | The session-start call: project context, experience summary, stale memories, new articles, contradictions, reinstate candidates and the skill sections. Runs auto-maintenance and the auto skill scan on their intervals |

### `remember`

| Parameter | What it takes |
|---|---|
| `namespace` | `episodic` (default), `project`, `knowledge` or `preference` |
| `mode` | `full` (the default, from `INGEST_MODE`) extracts facts in the background and routes preferences to the preference namespace. `raw` stores it verbatim |
| `licence` | Defaults to `own`, or `unknown` for knowledge |
| `provenance` | Defaults to `concluded`, `asserted` for preferences and `retrieved` for knowledge |
| `valid_from`, `valid_to` | `valid_from` says when the claim became true if not now, and `valid_to` when it stopped, as an ISO date, a timestamp or a phrase ([bi-temporal memory](bitemporal.md)) |

When the new memory says something changed ("moved to", "switched to", "now") and a close neighbour is still believed, the result carries `may_supersede` (its key, content and similarity), so you can propose a `supersedes` resolution. It changes nothing by itself.

### `recall`

What goes in:

- `domain_filter` searches every project declaring a work-type domain.
- `expand_queries` rephrases the query with Claude Haiku when `ANTHROPIC_API_KEY` is set. Without it the original query is searched alone.
- `valid_at` asks what was true at a time and `known_at` what OmniMem believed then. Without them a memory whose `valid_to` has passed still comes back, ranked lower and carrying its `valid_to` ([bi-temporal memory](bitemporal.md)).

What comes back:

| Field | What it says |
|---|---|
| `score` | What the result was ranked by, after recency, experience, lifecycle and the rest |
| `similarity` | The raw similarity that `RECALL_MIN_SCORE` and `RECALL_WEAK_SCORE` are compared with |
| `as_of` | On an extracted fact or preference: the day its source was written |
| `trust` | On every hit ([trust](features.md#trust)). An unconfirmed `candidate` or a `disputed` memory ranks a little lower, a `rejected` one never comes back, and a superseded one is folded into the memory that replaced it, listed under that hit's `replaces` |
| `caveat` | On a hit that daydream suggested and no person has confirmed (7.2). It says so: treat it as a lead |
| `licence_notice` | A trailing list of the results nobody has classified yet |

### `check_contradictions`

With no `mode` it scans. With `mode="resolve"` it records how a linked pair was settled:

- `outcome` is `supersedes` (with `winner`, the current memory), `both_valid`, `both_wrong`, `false_positive` or `reopened`.
- `retire_loser` (`true`, `"deprioritise"` or `"archive"`) also retires the out-of-date memory (both, for `both_wrong`).

The resolution is written to both memories and the pair stops warning.

Under `HUMAN_APPROVAL=human` a person is asked through MCP elicitation and the result is `resolved`, `declined` or `cancelled`. A client that can't be asked gets `awaiting_approval` and the proposal waits on the settings panel's Contradictions page. See [contradiction detection](features.md#contradiction-detection).

## Projects

| Tool | Changes | What it does |
|---|---|---|
| `set_project_context(project_name, description, stack, goals, current_state, notes?, domains?)` | Repeatable | Create or update a project. `domains` declares its kinds of work (`["python", "docker"]`); leave it out to keep the existing ones, pass `[]` to clear them |
| `get_project_context(project_name)` | Read-only | The whole context for one project |
| `list_projects(domain?)` | Read-only | Every project, or only those declaring a domain |
| `update_project_state(project_name, current_state, notes?)` | Repeatable | Update the state and notes without re-embedding |
| `compile_project_context(project_name, auto_save?)` | Repeatable | Draft a context from the project's stored memories, experience and dead ends, with suggested domains |
| `compile_project_domains(project_name, auto_save?)` | Repeatable | Suggest domains from the stack and the project's own recurring tags, with the evidence for each. Never removes one |
| `delete_project(project_name, confirm?, include_context?)` | Deletes | Delete every memory in a project by key, not by search, so nothing gets missed. Previews without `confirm=True` |
| `deprioritise_project(project_name, confirm?, reason?, include_context?)` | Repeatable | Turn a whole project down to 0.2x, reversibly |
| `reinstate_project(project_name, confirm?, include_context?)` | Repeatable | Undo that |

## Experience and the graveyard

| Tool | Changes | What it does |
|---|---|---|
| `record_experience(key, effort_score, outcome, iterations?, abandoned_approaches?, breakthrough?, gotchas?, lesson?)` | Repeatable | How hard it was (effort 1 to 5), how it ended (`succeeded`, `pivoted`, `abandoned`), what failed, what worked, and the `lesson` that transfers. Abandoned approaches are not suppressed; they come back as a warning when a later session proposes one |
| `log_abandoned(key, name, type, reason)` | Adds | Add one dead end mid-session. `type` is `library`, `approach`, `tool`, `pattern` or `service` |
| `warn_if_abandoned(query)` | Read-only | Check the graveyard before suggesting something. Looks across every project and names the one each match came from |
| `experience_summary(project?)` | Read-only | Effort stats, outcomes, the graveyard and breakthroughs |
| `get_experience(key)` | Read-only | Experience data for one memory |

## Skills

| Tool | Changes | What it does |
|---|---|---|
| `compile_skill(domain, mode?, min_reinforcement?, include_graveyard?, export_path?, description?)` | Adds | Compile a domain's experience into a `SKILL.md`. `propose` (default) returns a reviewable diff and stashes it; `write` commits only that stashed, reviewed draft, and only once a person accepts it (the client asks them, or the result is `awaiting_approval`; see `HUMAN_APPROVAL`). `export_path` mirrors the file under `SKILL_EXPORT_DIR` |
| `find_skills(query_or_domain)` | Read-only | Ranked skills for a domain or a description of the work, above `SKILL_MIN_SCORE` (0.25) |
| `get_skill(skill_id)` | Read-only | The whole skill body, by key, name or bare domain |
| `bless(memory_key)` | Repeatable | Let one strong lesson past the reinforcement gate at the next compile |
| `promote_knowledge(key, domain?, demote?, rules?)` | Repeatable | Keep an article forever, and with `domain` feed it into that skill's Reference section, optionally as extracted `rules` |

See [the skill compiler](skill-compiler.md) for how the gate works.

## Knowledge and classification

| Tool | Changes | What it does |
|---|---|---|
| `recent_knowledge(days?, feed_name?, topics?, limit?, licence?)` | Read-only | Recent RSS articles, newest first. `days` defaults to 7 (max 365), `limit` to 20 (max 50). `licence="unknown"` is the classify queue |
| `set_licence(licence, keys?, feed_name?, note?)` | Repeatable | Record redistribution rights on stored memories, by key (up to 200) or for every article from one feed. Accepts a class or a recognised identifier such as `cc-by-4.0` |
| `set_provenance(provenance, keys)` | Repeatable | Reclassify where memories came from: `asserted`, `concluded` or `retrieved` (up to 200 keys) |

Extracted facts follow their source in both cases, and neither touches `updated_at`, so the skill compiler doesn't think the source changed.

## Audit, backup and housekeeping

| Tool | Changes | What it does |
|---|---|---|
| `submit_session_log(client, turns, model?, project?, session_id?)` | Repeatable | Report this session to OmniMem, for a client that keeps no log OmniMem can read: claude.ai, Claude Desktop, Le Chat, Lumo, GitLab Duo, Open Design. It stores no memory: `remember()` is still how to remember something now. New in 7.2 ([daydream](daydream.md)). More [below](#submit_session_log) |
| `memory_audit(project?, namespace?, include_archived?, limit?, offset?)` | Read-only | Counts by state for the whole store and by `trust`, plus a paginated list (100 by default, 500 at most) with each memory's trust |
| `explain_memory(key)` | Read-only | Full metadata for one memory, licence and provenance included, and since 7.0.12 its `valid_from`, `valid_to`, `recorded_at` and `retired_at` ([bi-temporal memory](bitemporal.md)) |
| `why_did_you_mention(query)` | Read-only | Search the recall logs to see why something surfaced |
| `dump_to_file(filename?)` | Adds | Export everything to a JSON backup in `BACKUP_DIR`, in the 6.x format |
| `restore_from_file(filename, dry_run?)` | Repeatable | Restore a backup from `BACKUP_DIR`, merging rather than overwriting and re-embedding as it goes. Previews unless `dry_run=False`. More [below](#restore_from_file) |
| `list_backups()` | Read-only | Backup files, newest first |
| `health()` | Read-only | Database status, record and vector counts, model status, uptime |
| `queue_status()` | Read-only | How many fact-extraction jobs are waiting. Poll it after a batch ingest |
| `reindex(namespace?)` | Repeatable | Reload the in-memory vectors from the database and report the counts. Kept for 6.x clients: there's no separate index to drift any more |
| `version()` | Read-only | The OmniMem version |

### `submit_session_log`

What goes in:

| Parameter | What it takes |
|---|---|
| `client` | The client's id: `claude-ai`, `claude-desktop`, `le-chat`, `lumo`, `gitlab-duo`, `open-design` or `hermes` |
| `turns` | At most 2,000. Each turn is `{role, text}` with `role` one of `user`, `assistant`, `system` or `tool`. A turn that used a tool adds `tool` (its name) and may add `input`, `output`, `outcome` (`ok` or `error`) and `exit_code` |
| `model` | The model that ran the session |
| `project` | Has to be a name a project could have |
| `session_id` | One that belongs to a session read from the client's own log, or to one that is held, is refused: a report can only replace an earlier report |

What happens to it: secrets are taken out on arrival, an index is kept and not the conversation, and the session is recorded as the agent's own account, which counts half towards a suggestion.

What comes back is counts only: `status` (`recorded` or `already_recorded`), `turns`, `signals` and `held_for_review`, and the `session_id` OmniMem gave the session when none was sent. It deliberately doesn't say how much was redacted, which would tell a caller whether a guess at a secret was right.

The call is refused while `DAYDREAM=off`.

### `restore_from_file`

It never raises a memory's trust:

- A row can't make a memory `accepted`, or bring one back from `rejected`. The result's `trust_kept` counts those.
- A new extracted fact saying `accepted` comes in as `candidate`, counted under `trust_capped`.

A backup can carry more than memories:

| Made with | What a restore adds | Reported under |
|---|---|---|
| Feeds (the settings panel's **Include RSS feeds**, or `omnimem export --feeds`) | Its feeds, to the reading list, where they're missing | `feeds` |
| The audit log (**Include audit log**, or `omnimem export --audit`) | The audit rows the log doesn't have | `audit` |
