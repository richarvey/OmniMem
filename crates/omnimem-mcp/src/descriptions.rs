//! Tool descriptions.
//!
//! They began as the 6.x docstrings. FastMCP sent the whole docstring,
//! `Args:` block included, and 7.0 stripped those blocks as a restatement of
//! the schema: 11,623 bytes of the 19,610 went. That was half right. The
//! prose was a poor place for parameters, but the schema it was said to
//! repeat held only names and types, so an agent was left to guess what a
//! `key`, a `mode` or a `reason` was for. From 7.1.8 each parameter carries
//! its own description in the schema (the doc comments in `args.rs`), and a
//! description here says what the schema can't: what the tool is for, when
//! to reach for it and not its neighbour, what comes back, and what it
//! changes. The longer guidance is still `docs/agent-guide.md`.
//!
//! Each one is read by a model choosing between fifty tools, in every
//! session, so a sentence has to earn its place.

pub const VERSION: &str =
    r"Return the running OmniMem version. Read-only; health() says whether it is working.";

pub const REMEMBER: &str = r"Store one memory: a decision, a fixed bug, a constraint, a preference. Returns its key, or the near-identical memory already stored (force=true stores anyway). Use remember_document() for long text and record_experience() for how the work went. Never store secrets. Pass valid_from when the claim became true at a time other than now ('moved to Lisbon on 1 April'), and valid_to when it has already stopped being true.";

pub const REMEMBER_DOCUMENT: &str = r"Index a long-form document by splitting it into chunks and storing each chunk as a memory.

Use this instead of remember() for conversation transcripts, articles, meeting notes,
or any content longer than a focused fact. Returns the list of inserted keys plus a
shared doc_id so callers can clean up or group them later.";

pub const RECALL: &str = r"Search memories by semantic similarity. Returns ranked results; abandoned-approach warnings appear first.

Every result carries its `licence` and `provenance`. When any result's
licence is still unknown, a trailing entry with result_type
'licence_notice' (no key) lists them so the human can classify.

top_k is a ceiling, not a quota. Results below the relevance floor
(RECALL_MIN_SCORE, default 0.15) are dropped instead of padding the list,
so fewer results than you asked for — including none — is a normal answer.

A result flagged `weak_match` scored inside the band where relevant and
irrelevant results genuinely overlap on this model. Read it, but do not
build on it and do not go looking for a connection to the query: if it
is not obviously about what you asked, it isn't.

valid_at asks what was true at a time ('where did Sam live last March');
known_at asks what OmniMem believed at a time ('what did we think in
March'). Both together ask what was believed then about then. Without
them, a memory that has stopped being true still comes back, ranked
lower and carrying its valid_to.";

pub const RECALL_INDEX: &str = r"Lightweight recall: returns ranked summaries without full content. Use recall_detail() to fetch full content for selected keys.

Shares recall()'s relevance floor (RECALL_MIN_SCORE, default 0.15) and
its `weak_match` flag, so top_k is a ceiling and a short or empty result
set is a real answer. Takes recall()'s valid_at and known_at.";

pub const RECALL_DETAIL: &str = r"Fetch full content and metadata for specific memory keys. Read-only. Use after recall_index() to expand only the entries worth reading; explain_memory() gives one memory's complete record.";

pub const DEPRIORITISE: &str = r"Reduce a memory's visibility without deleting it: it stays stored, ranked at a fifth of its weight, and reinstate() undoes it. This is what a person usually means by 'forget that'; archive() removes it from recall and forget() deletes. A query acts only on near-exact text (similarity above 0.85); otherwise the reply names the nearest memory so you can confirm it and retry with its key.";

pub const ARCHIVE: &str = r"Archive a memory — excluded from recall but still stored. Accepts a key or a query; a query acts only on near-exact text, and when nothing is that close the reply names the nearest memory to retry by key.";

pub const REINSTATE: &str = r"Return a deprioritised or archived memory to active, undoing deprioritise() or archive(), with the facts extracted from it. A key reinstates that memory; a query reinstates the inactive memories it matches. Cannot bring back what forget() deleted.";

pub const RETAG: &str = r"Change one memory's tags without re-embedding it. Pass tags to replace the list, or add and remove to adjust it, never both. Works on episodic, knowledge, preference and project memories; an unknown key answers status not_found.";

pub const FORGET: &str = r"Permanently delete a memory. Only for when a person asks for permanent deletion ('permanently delete', 'wipe'); 'forget that' usually means deprioritise. Requires confirm=True; returns preview otherwise. A query acts only on near-exact text; when nothing is that close the reply names the nearest memory to retry by key.";

pub const SUPPRESS_TOPIC: &str = r"Hide a topic: memories containing it stop appearing in recall, the briefing and dead-end warnings, in every project, until unsuppress_topic() lifts it. Nothing is deleted. For one memory use deprioritise() instead.";

pub const UNSUPPRESS_TOPIC: &str = r"Lift a suppression made with suppress_topic(), so memories containing the topic surface again. A topic that isn't suppressed is not an error.";

pub const LIST_SUPPRESSIONS: &str = r"List the topics hidden with suppress_topic() and the reason for each. Read-only. Check it when recall returns less than expected.";

pub const FIND_DUPLICATES: &str = r"Scan a namespace for clusters of near-identical memories; returns {namespace, clusters}. Read-only: follow it with forget() or archive() on the copies a person agrees to drop. It compares every memory, so narrow a large store with project_filter.";

pub const HEALTH: &str = r"Report whether OmniMem is working: database status, record and vector counts per namespace, model status, uptime. Read-only. For background fact extraction use queue_status().";

pub const QUEUE_STATUS: &str = r"Check the enrichment queue. Returns the number of pending jobs waiting for background fact extraction.

Use this to know when enrichment has finished after a batch ingest —
poll until pending reaches 0 before running recall/scoring.";

pub const DUMP_TO_FILE: &str = r"Write every memory to a JSON backup in the server's backup folder; returns {filename, path, total_keys}. Memories are unchanged. An existing file of that name is never replaced: the call fails, so choose another. See list_backups() and restore_from_file().";

pub const RESTORE_FROM_FILE: &str = r"Load a backup made by dump_to_file(). dry_run=true (default) reports what would be restored and writes nothing. A restore merges: nothing already stored is deleted, and no memory's trust is raised.";

pub const LIST_BACKUPS: &str = r"List backup files in the server's backup folder, newest first, with size and creation time. Read-only. Use it to pick a file for restore_from_file().";

// Phase 3: experience, projects, audit, classification, contradictions,
// briefing and knowledge.

pub const RECORD_EXPERIENCE: &str = r"Record how a piece of work went on the memory that describes it: effort, outcome, what was tried and dropped, what worked. Call it after any non-trivial problem. High-effort successes rank higher in recall, and each abandoned approach returns as a warning when a later session proposes it. Calling again updates the record; log_abandoned() adds one dead end mid-session.";

pub const LOG_ABANDONED: &str = r"Add one dead end to a memory's abandoned approaches as soon as you give up on it; recall() and warn_if_abandoned() then warn any session that proposes it. Appends to the list. The memory must exist (remember() it first). Use record_experience() for the whole account at the end.";

pub const GET_EXPERIENCE: &str = r"Return the experience recorded on one memory: effort, outcome, iterations, abandoned approaches, breakthrough, lesson, gotchas. Read-only. Status is no_experience or not_found when there is none. For totals use experience_summary().";

pub const EXPERIENCE_SUMMARY: &str = r"Summarise recorded experience across all memories or one project: effort, outcomes, the graveyard of abandoned approaches, breakthroughs. Read-only. For one memory use get_experience(); to check one proposal use warn_if_abandoned().";

pub const WARN_IF_ABANDONED: &str = r"Check whether a library, tool or approach was tried before and abandoned. Call before suggesting or agreeing to one. Read-only; searches every project. Returns status clear, or each match with why it was abandoned and in which project.";

pub const SET_PROJECT_CONTEXT: &str = r"Create or rewrite a project's context: what it is, its stack, goals and current state. One per project, keyed by project_name; calling again replaces those fields and re-embeds. briefing() returns it at session start. For the state alone use update_project_state(); to draft from stored memories use compile_project_context().";

pub const GET_PROJECT_CONTEXT: &str = r"Return one project's context: description, stack, domains, goals, current state, notes. Read-only; status not_found if it has none. briefing() already includes it; list_projects() finds names.";

pub const LIST_PROJECTS: &str = r"List every project with a context: name, description, state, memory count and domains. Read-only. Use it to find a project's exact name, or the projects doing one kind of work.";

pub const COMPILE_PROJECT_DOMAINS: &str = r"Suggest work-type domains for a project from its stack and its own memories, with the evidence for each. Returns a draft; auto_save=true stores it, merged with the domains already declared (it never removes one). Domains make cross-project recall work: recall(domain_filter='python') searches every Python project, and the same names reach find_skills().";

pub const UPDATE_PROJECT_STATE: &str = r"Replace a project's current state (and notes, if given) without re-embedding; the rest of its context is untouched. Call at the end of a session. Status not_found if the project has no context: create one with set_project_context().";

pub const DELETE_PROJECT: &str = r"Bulk delete every memory belonging to a project. Requires confirm=True; returns a preview otherwise.

    Finds memories by scanning keys directly (no semantic search), so it
    catches everything — including memories that recall can't surface.
    Deletes in pipelined batches rather than one call per key.";

pub const DEPRIORITISE_PROJECT: &str = r"Bulk deprioritise every active memory in a project (0.2x recall visibility, reversible). Requires confirm=True; returns a preview otherwise.

    Like delete_project but non-destructive: memories stay stored and searchable,
    just heavily down-weighted in recall. Undo the whole project with
    reinstate_project(). Only memories currently in the active state are changed;
    already-deprioritised or archived ones are reported under `already_inactive`.";

pub const REINSTATE_PROJECT: &str = r"Bulk reinstate every deprioritised or archived memory in a project back to active. Requires confirm=True; returns a preview otherwise. The inverse of deprioritise_project().";

pub const COMPILE_PROJECT_CONTEXT: &str = r"Draft a project's context from its stored memories, experience and abandoned approaches, with suggested domains. Returns the draft and changes nothing unless auto_save=true. Review it with the person before saving; set_project_context() writes one by hand.";

pub const MEMORY_AUDIT: &str = r"Count memories by state and trust, and list them a page at a time (key, state, trust, project, first 80 characters). Read-only. Use before a clean-up; explain_memory() details one memory and recall() searches.";

pub const END_VALIDITY: &str = r"Record that a memory stopped being true, when nothing replaces it ('we stopped using Traefik'). valid_to defaults to now. The memory stays believed and recallable, ranked lower and carrying its valid_to; recall with valid_at still finds it for the time it held. When a newer memory replaces it, propose check_contradictions(mode='resolve', outcome='supersedes') instead.";

pub const SUBMIT_SESSION_LOG: &str = r"Report this session to OmniMem, for a client that keeps no log OmniMem can read (claude.ai, Claude Desktop, Le Chat, Lumo, GitLab Duo). Call it at the end of a session, or when the person asks, with the turns as they happened: what was asked, what you did, each tool you used and whether it worked. Secrets are removed on arrival and nothing is stored but an index and what the session shows went wrong or was put right. It stores no memory by itself: use remember() for what should be remembered now.";

pub const WHY_DID_YOU_MENTION: &str = r"Explain why something surfaced: finds the logged recall whose query matches yours (last 50, kept 30 days) and returns that query, when it ran and the keys it returned. Read-only; status not_found if none is close.";

pub const EXPLAIN_MEMORY: &str = r"Return everything stored about one memory: content, state, trust, project, tags, licence, provenance, validity, experience and history. Read-only; status not_found for an unknown key. For several memories' content use recall_detail().";

pub const REINDEX: &str = r"Rebuild the in-memory vector index from the database.

    Kept for compatibility with 6.x clients. There is no separate search index
    any more, so nothing can drift from the records and no phantom entries
    are ever removed; this reloads the vectors and reports the counts.";

pub const SET_LICENCE: &str = r"Record the redistribution rights of one or more memories.

    Give either specific keys, or a feed_name to classify every article
    ingested from that RSS feed at once. Use it when recall reports results
    with an unknown licence and the human can say where the content stands,
    or to correct a wrong classification. Facts extracted from a classified
    memory take the same licence automatically.";

pub const SET_PROVENANCE: &str = r"Record where one or more memories came from.

    Use it when the human vouches for a memory ('asserted'), when a memory
    turns out to be a copy of an external source ('retrieved'), or when
    something recorded as stated was actually your own inference
    ('concluded'). Facts extracted from a reclassified memory follow it.
    Provenance is reported on recall and never changes ranking.";

pub const CHECK_CONTRADICTIONS: &str = r"Scan for contradictions. Tier 1 (default): fast heuristic. Tier 2 (use_api=True): Claude API verification. mode='resolve' (key_a, key_b, outcome, winner, reason, retire_loser) records how a pair was settled: a person confirms it, and the pair stops warning. supersedes and both_wrong also work on a pair no scan linked, such as a changed value the heuristic can't see (lives in Berlin, then moved to Lisbon).";

pub const BRIEFING: &str = r"The session-start call: project context, experience summary, stale memories, recent knowledge, contradiction warnings, reinstate candidates and suggested skills. Call once before other work and tell the person about any contradiction. Not read-only: every few calls its housekeeping archives near-duplicates and expired articles (reinstate() undoes it) and links contradicting pairs. Nothing is deleted.";

pub const RECENT_KNOWLEDGE: &str = r"List articles the RSS reader ingested recently, newest first, with title, feed, source URL, topics and licence. Read-only. licence='unknown' lists what still needs set_licence(). To search knowledge by subject use recall(namespaces=['knowledge']).";

// Phase 4: skills.

pub const COMPILE_SKILL: &str = r"Compile domain procedure from experience and graveyard memories into a loadable SKILL.md. 'propose' (default) returns a reviewable diff; 'write' commits only a previously proposed diff that a person accepts: the client asks them (MCP elicitation), or, if it can't, the result is `awaiting_approval` and they accept it in OmniMem's settings window. `declined` means nothing was written; don't ask again. There is no silent-commit path.

    The compiled skill is build output: derived from raw memories, never
    hand-edited. To change domain guidance, update the underlying memories
    (record_experience, log_abandoned, bless) and recompile.";

pub const FIND_SKILLS: &str = r"Discover compiled skills: ranked skill IDs and descriptions for a query or domain. Load the winner intact with get_skill().

    Returns only skills that clear the relevance floor (SKILL_MIN_SCORE,
    default 0.25), so an empty list is a real answer — it means nothing
    stored covers this work, not that discovery failed. Each entry carries a
    `confidence` of 'high' or 'low'; don't load a 'low' one without reading
    its description first.";

pub const GET_SKILL: &str = r"Load a skill whole: the complete SKILL.md body with frontmatter and structure intact, by ID, name, or domain.";

pub const BLESS: &str = r"Promote a single strong lesson to skill-eligible now, bypassing the reinforcement threshold at the next compile_skill().

    The human-accept gate at compile time is still the safety net — bless
    only pre-qualifies the lesson, it does not write to any skill.";

pub const PROMOTE_KNOWLEDGE: &str = r"Keep a knowledge item for good, and optionally make it skill-eligible for a domain. Without a domain it clears the item's expiry, so maintenance never archives it. With a domain the next compile_skill() for that domain cites it in the skill's Reference section, still through the propose-and-accept gate. Pass rules when the article holds discrete guidance (a 'things to avoid' list): each becomes its own bullet. Review them with the person first; rules=[] reverts to one summary line.";
