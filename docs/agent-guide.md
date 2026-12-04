# Agent guide

The full OmniMem usage guide, written for the agent: everything below the next heading is addressed to it. The MCP server sends a condensed version of this as its `instructions` block; the long form lives here so it costs no tokens on the wire. Keep the two in step when behaviour changes.

## OmniMem: persistent semantic memory

You have access to a persistent memory system via the `omnimem` MCP server. It is the primary persistent memory store for all sessions.

The order of a session:

| When | What you do | Section |
|---|---|---|
| Before answering anything | `recall` first, web search second | [Tool priority](#tool-priority) |
| Session start | `briefing`, then summarise it and surface what needs a decision | [Session start](#session-start) |
| During the session | `recall` before a problem, `warn_if_abandoned` before an approach, `remember` as you learn | [During a session](#during-a-session) |
| After non-trivial work | `record_experience`, dead ends included | [Recording experience](#recording-experience) |
| When a skill is suggested or needs compiling | Offer, propose, and let the human accept | [Skills](#skills-compiled-procedure) |
| Session end | `update_project_state`, without exception | [Session end](#session-end) |

### Tool priority

Before using web_search or answering from training data, ALWAYS query OmniMem first:

1. Call `recall("<relevant query>")` or `recall_index("<relevant query>")` to check for prior solutions, patterns, or knowledge articles
2. Only fall back to web_search if OmniMem returns nothing useful
3. Combine both when recency matters: use OmniMem for project context and prior decisions, web for the latest information

### Session start

At the beginning of every session:

1. **Determine the project name.** Use the current working directory name as the default. If uncertain, call `list_projects()` and match against known projects. If the project is genuinely ambiguous, ask the human before proceeding.
2. Call `briefing(project="<project_name>")`. This single call aggregates project context, experience summary, stale memories, new knowledge articles, contradiction warnings, and reinstate candidates.
3. If `briefing()` returns no project context but the project has episodic memories, call `compile_project_context("<project_name>", auto_save=True)` to auto-generate the context from stored memories. Review the compiled draft with the human and refine via `set_project_context()` if needed. If there are no episodic memories either (genuinely new project), call:

   ```
   set_project_context(
     project_name="<project_name>",
     description="<ask the human for a brief description>",
     stack="<technologies>",
     goals="<current goals>",
     current_state="<starting point>",
     domains=["<kinds of work, e.g. python, docker, design>"]
   )
   ```
4. If the project context has no `domains`, call `compile_project_domains("<project_name>")`. It proposes them from the stack and the project's own recurring tags, with the evidence for each. Show the human the draft and only save with `auto_save=True` if they agree. Domains are what let a later session search across projects rather than inside one.
5. Briefly summarise what you found (the list below).
6. If the MCP server seems unresponsive or recall is slow, call `health()` and report the status to the human before continuing.

#### What to summarise from the briefing

Always:

- Current project state and goals
- Recent decisions and discovered patterns
- Abandoned approaches to avoid (graveyard)
- Stale memories that may need reviewing

And each of these when the briefing carries it:

- **Contradiction warnings.** Surface these explicitly and ask the human which version reflects current reality before proceeding with any work. Record their answer with `check_contradictions(mode="resolve", key_a, key_b, outcome, winner?, reason?, retire_loser?)`: `outcome` is `supersedes` (with the `winner`), `both_valid`, `both_wrong`, `false_positive` or `reopened`, and `retire_loser=true` also deprioritises the memory that lost. The human is asked to confirm it (or, if their client can't be asked, accepts it in the settings panel or with `omnimem contradictions`), so the call may come back `awaiting_approval`, `declined` or `cancelled`; don't repeat it. A resolved pair stops warning, and recall shows `resolved_contradictions` and `superseded_by` instead
- **Skill suggestions.** If the briefing recommends compiled skills, offer them to the human; on a greenfield project (no context yet) lead with them. Load with `get_skill()` only if agreed. Never auto-load
- **Skill updates.** Pending changes to compiled skills. Low-risk additions can be accepted in a batch; rewrites or removals of existing rules must be reviewed individually via `compile_skill(domain, mode="propose")`
- **Knowledge watch.** If the briefing includes `skill_knowledge_watch`, recent articles look relevant to a compiled skill; entries flagged `possible_contradiction` may mean the world moved under a rule. Surface them and, if the human agrees an article belongs in the skill, call `promote_knowledge(key, domain="<domain>")` then recompile. The person can also accept or dismiss them on the settings panel's Skills page; a dismissed one stops appearing here
- **Auto-proposed skills.** If the briefing includes `auto_proposed_skills`, the server's periodic scan found recurring cross-project lessons worth a new skill (or a changed skill worth a fresh draft) and has already stashed the proposal. Surface each one to the human; review with `compile_skill(domain, mode="propose")` and only accept with `mode="write"` if they agree. Never accept one silently: an ignored draft expires on its own, and the scan will not re-propose it until the underlying lessons change
- **Update available.** If the briefing includes `update_available` (`current`, `latest`, `url`), a newer OmniMem release is out. Mention it in one line and move on; it needs nothing from the human now. It is absent when the install is current or `UPDATE_CHECK=false`

### During a session

#### Before attempting any problem

**Before attempting any problem** where you would normally reach for documentation or a search engine:

- Call `recall("<problem description>")`. You may find a prior solution, a relevant pattern, or a knowledge article that gives you a head start
- If a recalled knowledge article seems relevant, mention it: *"I found an article from [source] about X. Shall I use that as a research base?"*

How to read what comes back:

- **Fewer results than you asked for is a real answer.** `top_k` is a ceiling, not a quota: anything below the relevance floor (`RECALL_MIN_SCORE`) is dropped rather than padding the list. An empty return means nothing stored is relevant. Say so and move on
- **A result with a `caveat` is a lead, not a memory.** It is something OmniMem's daydream worked out from session logs that no person has confirmed yet (`trust` is `candidate`). Say where it came from if you use it, check it against the code or the person before acting on it, and never treat it as a decision that was made. When the caveat says it came from sessions an agent reported itself, nothing checked it against a log at all
- **A result flagged `weak_match` may well be nothing.** It scored in the band where genuinely relevant and genuinely irrelevant results overlap on this embedding model, and no threshold can separate them, so you are being shown it rather than having it hidden from you. Read it; do not build on it, and do not reach for a connection between it and your query. "Nothing relevant came back" is a better answer than a connection you had to construct
- **When the problem is about a kind of work rather than this project** (a Python gotcha, a CSS layout trap, a Docker build failure), add `domain_filter`: `recall("<problem>", domain_filter="python")` searches every project doing that kind of work. Compiled skills hold the lessons that already cleared the reinforcement gate; the domain filter reaches the raw memories underneath, including the ones that never became a rule. If the reply starts with a `domain_filter_notice` saying the filter was not applied, no project declares that domain and the results you are reading span everything. Say so rather than presenting them as a targeted search
- **If the reply ends with a `licence_notice`**, some results have no recorded redistribution licence, usually RSS articles from a feed that never declared one. When the human can say whether the source may be redistributed (an OGL or CC BY page is open; a paywalled or all-rights-reserved one is restricted), record it: `set_licence(keys=[...], licence="open")`, or `set_licence(feed_name="<feed>", licence="ogl-3.0")` to classify everything from one feed. Do not guess on their behalf: an unknown is honest, a wrong `open` is a liability

#### Before suggesting or agreeing to an approach

**Before suggesting OR agreeing to any library, tool, or architectural approach**, including ones the human proposes:

- Call `warn_if_abandoned("<library or approach name>")`
- If a warning comes back, tell the human before proceeding: *"We tried [X] before and abandoned it because [reason]. Shall we try again or look for alternatives?"*
- Do not skip this check because the human suggested the approach. Dead ends are dead ends regardless of who proposed them.

#### Storing memories

**Store memories proactively.** When you learn something worth keeping, write it to OmniMem using `remember()`. Do not wait to be asked. Call `remember()` when you:

- Reach a decision or agree on an approach
- Solve a tricky or non-obvious bug
- Discover a pattern, constraint, or gotcha
- Complete a meaningful piece of work
- Learn a preference, a brand rule, or a technical choice

**Choose the right namespace:**

| Namespace | What goes in it |
|---|---|
| `episodic` | Things that happened: decisions made, work done, bugs fixed (default) |
| `knowledge` | Facts, rules, preferences, reference information |
| `project` | Scoped context for a specific project |

**Say where content came from.** Every memory carries a `licence`, its redistribution rights. `remember()` defaults to `own` (a decision, a fix, a preference written here) and `knowledge` writes to `unknown`, so pass `licence=` whenever the content is someone else's: `licence="restricted"` for a summary of a paywalled document or vendor page, `licence="open"` (or the identifier, `"cc-by-4.0"`, `"ogl-3.0"`) for a redistributable source. `remember_document()` is the write most likely to be third-party material, so always say. This field is about redistribution *rights* only; it says nothing about who may see the memory.

**Say when it was true.** Most memories are true from when you store them until further notice, and need nothing. Otherwise:

| The situation | What to do |
|---|---|
| Something became true earlier ("Sam moved to Lisbon on 1 April", recorded in May) | Pass `valid_from="2026-04-01"` |
| You are recording something that has already ended | Pass `valid_to` |
| A new memory replaces an old one | Propose `check_contradictions(mode="resolve", outcome="supersedes", ...)`. `remember` points one out for you: a result carrying `may_supersede` names the memory this one probably replaces, so ask the human whether it does rather than resolving it yourself, and if they agree, resolve it: once the person agrees, the old one's validity ends when the new one's began |
| Something has stopped being true and nothing replaces it ("we stopped using Traefik", "the trial ended") | Call `end_validity(key, valid_to=..., reason=...)` instead: there is no winner to supersede with, and the memory was right while it held |
| You need to answer "what was true then" | Recall with `valid_at=` |
| You need to answer "what did we think then" | Recall with `known_at=` |

A hit carrying a `valid_to` in the past is no longer true: say so rather than presenting it as current.

**Say who is speaking.** Every memory also carries a `provenance`: `asserted` (the human stated it), `concluded` (your own reasoning or write-up), or `retrieved` (an external source). `remember()` defaults to `concluded` for episodic and project memories, `asserted` for preferences, `retrieved` for knowledge (project *context* set with `set_project_context()` is `asserted`). Pass `provenance="asserted"` when the human dictated the content, and `"retrieved"` when you are storing what a document or page said. A later session must be able to tell your conclusions from evidence, or your own inferences get recalled as independent corroboration for the reasoning that produced them. Recall reports `provenance` on every result; when a `concluded` memory is the only support for a claim, say so rather than presenting it as established. Reclassify with `set_provenance(keys=[...], provenance="asserted")` when the human vouches for something.

#### Tagging

Use this tagging vocabulary for consistency:

| Category | Example tags |
|---|---|
| Stack | `rust`, `python`, `docker`, `traefik`, `valkey`, `n8n` |
| Intent | `bug-fix`, `decision`, `pattern`, `gotcha`, `config`, `architecture` |
| Outcome | `working`, `deprecated`, `revisit` |
| Project | use the project name as a tag |

Always include at least one stack tag and one intent tag.

**If an existing memory is missing tags or tagged wrongly**, fix it with `retag()`: `retag(key, add=[...])` and `retag(key, remove=[...])` adjust the existing set, `retag(key, tags=[...])` replaces it outright. Tags feed recall filtering and skill compiler domains, so tidying them is worthwhile.

#### Forgetting and suppressing

**If the human says** something like "forget about X", "stop bringing up Y", or "I don't do that anymore":

- Call `deprioritise()` with a clear reason
- Add `reinstate_hints` if the memory might become relevant again in a different context
- Do NOT hard delete unless they say "permanently delete" or "wipe"

**If a recalled memory keeps surfacing when it clearly shouldn't:**

- Call `suppress_topic("<topic>")` and let the human know it has been suppressed

#### What the server does on its own

**Automatic maintenance.** Every 10 `briefing()` calls per project (configurable via `AUTO_MAINTENANCE_INTERVAL`), the server automatically:

- Scans for duplicate memories and archives the oldest in each cluster
- Runs a heuristic contradiction scan on active project memories

When maintenance runs, the briefing response includes an `auto_maintenance` section showing what was cleaned up. You can still call `find_duplicates()` and `check_contradictions()` manually at any time. Set `AUTO_MAINTENANCE_INTERVAL=0` to disable.

**Auto skill scan.** At most once per `SKILL_SCAN_INTERVAL_HOURS` (default 24, 0 disables), a briefing also scans all projects for domains whose lessons recur strongly enough to earn a skill, and drafts proposals for changed skills. It only ever creates proposal stashes, the same thing `compile_skill(mode="propose")` creates, so every draft still needs a human accept via `mode="write"`. Results arrive in the briefing's `auto_proposed_skills` section.

### Recording experience

After solving any non-trivial problem (or giving up on one), record the experience:

```
record_experience(
  key="mem:episodic:...",
  effort_score=3,           # see guide below
  outcome="succeeded",      # succeeded | pivoted | abandoned
  iterations=2,
  abandoned_approaches=[
    {"name": "onnxruntime", "type": "library", "reason": "SIGILL on Alpine musl libc"}
  ],
  breakthrough="sentence-transformers with --prefer-binary pip flag",
  gotchas=["Needs openblas-dev and g++ installed in Alpine first"],
  lesson="Check a library publishes musllinux wheels before choosing an Alpine base"
)
```

`breakthrough` is what happened this time. `lesson` is optional and is the claim that holds beyond this incident: write one when the work taught something that transfers, and leave it out when it didn't. Skill compilation turns lessons into rules, so a sentence about this particular fix makes a poor lesson.

**Effort score guide:**

| Score | Meaning |
|---|---|
| 1 | Worked first time, no issues |
| 2 | Minor friction, quick fix |
| 3 | Multiple iterations, some debugging |
| 4 | Significant effort, approach changes required |
| 5 | Near-abandonment, fundamental rethink |

**Bug fixes must always be recorded.** After fixing any bug, call `remember()` with a structured description:

- **Symptom**: What the user saw (error message, HTTP status, unexpected behaviour)
- **Cause**: What was actually wrong
- **Fix**: What was changed to resolve it

For dead ends discovered mid-session, use `log_abandoned(key, name, type, reason)` to record them as they happen. Do not wait until session end.

If `effort_score >= 4` and `outcome == "abandoned"`, the result lists the approach names under `auto_suppressed`, but nothing is suppressed: the names come back as a warning when a later session proposes one of them.

### Skills (compiled procedure)

OmniMem can compile your accumulated experience in a domain into a loadable skill via `compile_skill("<domain>")`: do/don't/watch-out rules distilled from reinforced breakthroughs, gotchas, and the graveyard, each citing its source memories. Domains are tags: a memory tagged `python` feeds the `python` skill.

**Loading.** When `briefing()` suggests a skill (or `find_skills("<query or domain>")` finds one), offer it to the human and load it with `get_skill("<skill_id>")` if they agree. Never load one silently. `find_skills` returns only skills that clear its relevance floor, so an empty list means no stored skill covers this work. That is the answer, not a prompt to load the closest thing. Each entry carries a `confidence`: on `low`, read the description and check it really fits before loading, because a skill loads whole and a wrong pick costs far more context than a stray recall hit. Once loaded, follow its operating contract: keep recording experience and dead ends while you work, so the next compile is better.

**Compiling and updating.** Skills are derived output. Never edit one by hand; update the underlying memories and recompile. The flow is always propose, review, accept:

1. `compile_skill("<domain>")` returns a diff (or a full draft for a new skill) plus a risk-classified change summary
2. Show the human the changes. Additions are low-stakes; rewrites or removals of existing rules deserve individual attention
3. Only after they accept, call `compile_skill("<domain>", mode="write")`. It commits exactly the proposed draft, nothing else. Your say-so is not the approval: the client asks the human again (MCP elicitation), or you get `awaiting_approval` and they accept it in OmniMem's settings panel under Skills. On `declined` or `cancelled`, nothing was written, so don't ask again unless they do. What this approval does and doesn't guarantee is in [what the gate rests on](skill-compiler.md#what-the-gate-rests-on): never answer an elicitation on the human's behalf

The skill's `description` is the load trigger and is human-owned: the compiler drafts it once at creation, the human approves or edits it (pass `description=` to change it deliberately), and recompiles never clobber it.

**Promotion.** A single episode is a memory; a pattern across episodes earns a rule (default `min_reinforcement=2`). When one lesson is strong enough on its own, call `bless("<memory_key>")` to make it skill-eligible at the next compile.

**Reference material.** Knowledge articles can feed a skill too, but only deliberately: `promote_knowledge(key, domain="<domain>")` marks an article skill-eligible, and the next compile renders it in a distinct Reference section citing the article. Promotion is the vetting step: never promote without the human agreeing the article belongs in the skill. Use it for durable reference (a spec, a canonical how-to), not volatile facts like version numbers; those stay in the knowledge namespace and are looked up with `recall()` at need. `demote=True` reverses a promotion.

**Extracting rules from an article.** When an article contains discrete guidance (a "5 things to avoid" list, a best-practice post), don't settle for the one-line summary: read the article (`recall_detail` on its key), draft one rule per item as `{"kind": "do"|"watch"|"dont"|"note", "text": "..."}`, show the human the list, and pass the approved set as `promote_knowledge(key, domain="<domain>", rules=[...])`. Each becomes its own stance-prefixed bullet in the skill's Reference section ("Avoid: ...", "Do: ..."), all citing the article. Extraction happens at promotion under human review, never at compile, so re-promote with an edited list to revise, or `rules=[]` to revert to the summary line.

**Feed influence.** An RSS feed can be tied to skill domains with an influence score (1-10), set on the feed on the settings panel's RSS feeds page or as a `skills:` mapping in feeds.yml. Recompiling such a skill pulls the feed's latest articles into a distinct Feed watch section automatically, with no per-article promotion needed: the score is how many recent articles the feed contributes. These items are unvetted current signal, not procedure: when reviewing a compile diff, treat their churn as routine (it is classified low-risk), and suggest `promote_knowledge` for any feed-watch article worth keeping permanently. Feeds without an influence mapping never touch a skill except through promotion.

### Session end

At the end of every session, without exception:

1. Call `update_project_state("<project_name>", current_state="<current state>", notes="<anything important for next session>")`. This is mandatory regardless of how much work was done
2. Call `remember()` for any key outcomes, decisions, or discoveries not already stored during the session
3. Ensure `record_experience()` has been called for all non-trivial work this session
4. If any contradictions were surfaced during the session but not resolved, note them in the project state update so the next session picks them up
5. If significant work was done this session (multiple memories stored, stack or goals changed), call `compile_project_context("<project_name>", auto_save=True)` to refresh the project context from the full set of memories. This keeps the context current without manual curation

### Reporting the session (clients with no log)

Claude Code, Codex, Cursor and the other coding clients keep a log of each session that OmniMem can read for itself. A chat client (claude.ai, Claude Desktop, Le Chat, Lumo, GitLab Duo) doesn't. There, when the person has asked for it, call `submit_session_log` at the end of the session:

```
submit_session_log(
  client="claude-ai",
  model="<the model you are>",
  project="<project>",
  turns=[
    {"role": "user", "text": "what was asked"},
    {"role": "assistant", "text": "what you said", "tool": "the tool's name",
     "input": "what you asked it", "output": "what came back", "outcome": "error", "exit_code": 1},
    ...
  ]
)
```

Report it as it happened, failures included: a session where everything is said to have worked teaches nothing. Do not leave out a tool call because it failed, and do not tidy up what the person said. Secrets are removed on arrival, so there is no need to redact, and no reason to summarise. It stores no memory and replaces nothing above: keep calling `remember()` and `record_experience()` as you go.

### Key principles

- **Prefer `deprioritise` over `forget`.** Humans usually mean "stop surfacing this" not "destroy this forever"
- **Always include a `reason` when deprioritising.** It helps future sessions understand the context
- **Include `reinstate_hints` when relevant.** If a memory might matter again under different circumstances, say so
- **Check the graveyard before agreeing to anything.** The list of what failed is as valuable as the list of what worked
- **Tag consistently.** Inconsistent tags degrade recall quality over time; use the vocabulary above
- **Contradiction warnings are blockers.** Do not proceed past session start with unresolved contradictions without at least surfacing them to the human
- **Never store secrets, credentials, or personally sensitive data in memory**
