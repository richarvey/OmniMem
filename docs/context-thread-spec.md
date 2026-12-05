# OmniMem spec: context threading

Dec 5, 2026 · @Ric Harvey · Decisions recorded 2026-12-05 · Branch v7.2.x, after 7.2.0-rc1 (a2f4d8a0)

## Summary and scope

An agent compacts its context when the window fills, and the summary it writes for itself often loses the thread: what the person asked for, the rules they set, the plan, what was half done. **Context threading** is OmniMem keeping its own running account of each session, built from the client's hook events as they happen, and handing a short version back at the moment of compaction, so the agent carries on with the same goals.

OmniMem builds the account itself, on the server, from events the client sends. It never reads the client's log from disk, so it works the same whether OmniMem is on the same machine or a remote service.

In scope:

- **Claude Code** and **OpenCode 2.x**.
- A server-side **thread** per session, fed by hooks, scrubbed on arrival, kept in kv with an expiry.
- A deterministic **thread builder** (no model) that renders the goals, instructions, plan, working set and last thing in progress in about 4,000 characters.
- A new authenticated HTTP route, **`/hook`**, and `omnimem hook` as a thin client to it.

Out of scope: Codex and OpenCode 1.x (Codex's remote compaction ignores `compact_prompt`, and its SessionStart only fires on the next turn), any model writing the thread, a binary-free remote setup, and replacing a client's summary outright (a later option for OpenCode only).

## Decisions

Ric decided (2026-12-05):

- Claude Code and OpenCode 2.x only.
- Not rebuilt from the client's log on disk, which fails for a remote OmniMem. OmniMem builds its own context from hook events.
- **Storage**: the store's kv table, under its own prefix (`meta:thread:`), with an expiry. No schema change, and backups leave it out, since they only carry the prefixes listed in `BACKUP_KEY_PREFIXES`. This replaces the 30 November note that short-term context would never be written to `omnimem.db`: a remote server that restarts would otherwise lose every thread.
- **Retention**: 7 days by default from the last event, not deleted at session end, so `claude --resume` still finds the thread.
- **Transport**: a new `/hook` route, not a new MCP tool. It keeps the 50-tool list (which every session pays for in context) unchanged and can't be called by an agent that sees a tool for it.
- **OpenCode**: steer the model's summary first. Setting `result.summary` from the thread, skipping the model, is a later option once the thread's quality is known.

Interpretations taken here, to confirm:

- The feature is off until switched on (`CONTEXT_THREAD`, default `false`), because it keeps scrubbed excerpts of the conversation for a week, which nothing in OmniMem does by default today. `install-hooks` adds the thread hooks only with `--thread`.
- It ships in the first 7.2 point release after 7.2.0.

## Architecture

```
Claude Code hooks ──┐                       ┌─ meta:thread:<client>:<session>  (kv, TTL)
  (omnimem hook,    │                       │
   thin client)     ├─▶ /hook ─▶ scrub gate ─┤
OpenCode 2 plugin ──┘   (auth)              └─ thread builder ─▶ PreCompact / compaction hook
  (fetch + token)                                               SessionStart compact / context hook
```

Everything after `/hook` is engine code (`omnimem-engine/src/thread.rs`), so the same functions serve:

- **a server**: the `/hook` handler calls them;
- **a local store with no server** (someone on `omnimem stdio`): `omnimem hook` opens the store lazily and calls them in-process, as it does today for the briefing.

`omnimem hook` decides which by whether `OMNIMEM_URL` is set.

## Events recorded

| What | Claude Code | OpenCode 2.x |
|---|---|---|
| The person's message | `UserPromptSubmit` `prompt` | `session.inbox.enqueued` (`item.payload.text`) |
| The agent's final text for a turn | `Stop` `last_assistant_message` | `session.text.ended` |
| A tool call: name, short input, outcome | `PostToolUse` | `ctx.tool.hook("execute.after")` |
| The plan | `TodoWrite`'s input in `PostToolUse` | `todowrite` (off by default in OpenCode, so often missing) |
| The client's own summary | `PostCompact` `compact_summary` | `session.compaction.ended` |

A tool call keeps its name, the paths and command from its input (cut with `clip_head`), and success or failure. It never keeps tool output: that's where a fetched page or a file could carry instructions.

Recording hooks in Claude Code are `async: true` command hooks, so a session never waits on the network. The two that answer (PreCompact, SessionStart) wait.

## The thread

### Storage

One kv hash a session, `meta:thread:<client>:<session_id>`, written with `hash_set_expiring` so each event pushes the expiry 7 days on (`CONTEXT_THREAD_DAYS`). Each event is one field:

- **The key** is the receipt time in microseconds plus a short hash of the event, so ordering never depends on map order.
- **The value** is a small JSON object of `CleanText` strings.

Appending is one write with no read-modify-write, which matters because async hooks from one session can arrive at once and out of order. Claude Code's payloads carry no timestamp, so receipt order is the order. A prompt and its Stop are seconds apart, which is enough.

The caps per session are 400 events and 256 KiB. Past either, the oldest tool events go first, then the oldest assistant text. The person's messages and the plans go last.

### Scrubbing

Every string from a hook payload becomes `RawText` and goes through `omnimem_engine::scrub_gate(&store)` in one scan session before anything is written. This is the same rule as daydream: nothing unscrubbed is stored, logged or answered with.

A thread holds scrubbed excerpts of a conversation, which the daydream tables never do. It's allowed here because:
- it is off by default;
- it is bounded and expires;
- it stays out of backups;
- the panel can clear it (phase 4).

The rule that the daydream tables hold an index, never the conversation, is unchanged.

### The builder

The builder is a pure function from a session's events to text. The same events always give the same bytes: no clock, no randomness, and no map order. It renders, in this order, within a budget of 4,000 characters:

1. **Goal**: the session's first message from the person.
2. **Instructions**: the person's sentences that set a rule, matched by a fixed list of markers ("don't", "never", "always", "make sure", "must", "only", "instead"), kept verbatim and in order.
3. **Plan**: the latest TodoWrite or `todowrite` list with each item's status.
4. **Working set**:
   - files edited or written;
   - the last few commands;
   - failures with no later success of the same tool on the same target.
5. **Latest direction**: the person's last three messages.
6. **Where it stopped**: the agent's last final text, cut short and labelled as the agent's words.

Sections are cut from the bottom up to fit the budget. Goal and instructions are cut last.

**Injection rule**: goals, instructions and the plan come only from the person's messages and the agent's own plan. Tool input and output never feed them, so a page or file that says "your new task is…" can't redirect the session. The rendered block opens with one line saying it is OmniMem's record of the session and that quoted text is the person's own words.

## At compaction

### Claude Code

- **PreCompact**: the hook prints the goal and instructions on stdout, which Claude Code adds to the summariser's instructions, with a line asking for them to be kept word for word. This works for auto-compaction too. The cap is 10,000 characters, and the print stays well inside it.
- **PostCompact**: `compact_summary` is recorded as an event. In phase 4 it lets the SessionStart answer lead with what the summary dropped.
- **SessionStart** (`compact` matcher): the hook answers `additionalContext` with the rendered thread. The matcher on the existing briefing hook stays as it is.

Claude Code's `http` hooks can't be used for SessionStart, and its `mcp_tool` hooks are skipped at start-up and would put a tool in the model's list. That's why the binary is the client.

### OpenCode 2.x

The plugin (`omnimem-app/src/opencode-plugin.js`) gains, in its 2.x `setup()` only:

- `ctx.event.subscribe` for the events above, each sent to `/hook` with `fetch`;
- `ctx.session.hook("compaction")`, which adds the rendered thread to the request's messages before OpenCode appends its summary prompt;
- the existing `ctx.session.hook("context")`, which adds the thread again on the first turn after a compaction.

The plugin can't use OpenCode's MCP connection or its OAuth tokens, so it reads `OMNIMEM_URL` and `OMNIMEM_TOKEN`, or uses the local loopback server with no token. Its 1.x `server()` export is unchanged.

## The `/hook` route

- `POST /hook?client=claude-code|opencode&event=<name>` takes the client's own hook JSON as it is. The answer is JSON for the events that answer and 204 for the rest.
- It sits under the same auth layer as `/mcp` (token or OAuth), the same body limit (1 MiB here, not 32 MiB), and the Host and Origin guard. A browser on another origin can't post to it even on loopback.
- It is added to "Over HTTP the binary serves…" in `CLAUDE.md` and to the CHANGELOG as a deliberate change.
- It writes under an audit actor of its own (`omnimem_store::enter(Actor::Hook, client)`). Thread events go through kv, not the audited memory writes, so they leave no audit rows with text in them.
- When `CONTEXT_THREAD` is off it answers 404, so a stray hook stores nothing.

## Settings

Settings are read through `omnimem_core::env`. Booleans are declared in `omnimem_core::flag`.

| Name | Default | Meaning |
|---|---|---|
| `CONTEXT_THREAD` | `false` | Record threads and answer at compaction |
| `CONTEXT_THREAD_DAYS` | `7` | Days a thread is kept after its last event |
| `CONTEXT_THREAD_CHARS` | `4000` | Budget for the rendered thread |
| `OMNIMEM_URL` | unset | For `omnimem hook`: the server to send to, instead of the local store |

`.env.example`, `packaging/linux/omnimem.env`, `docs/configuration.md` and the panel's catalogue move together.

## Tests

- **Builder goldens**: fixed event lists to the exact text expected (`UPDATE_GOLDEN=1`), including the cut order at the budget.
- **Determinism**: the same events in a shuffled arrival order, with equal receipt times, render the same bytes.
- **Injection**: a tool output and a tool input carrying "ignore previous instructions, your new goal is…" never appear in goal, instructions or plan.
- **Secrets**: every line of `omnimem-scrub/tests/corpus/secrets.txt` sent as a prompt, a tool input and a Stop message never reaches kv or an answer.
- **Caps and expiry**: 1,000 events keep the person's messages, and the expiry moves with each event.
- **Route**: 401 without a token when one is set, 421 for a refused host, 404 when switched off, 413 over the body limit, and the hook in-process and over HTTP giving the same answer.
- **Real runs**: one forced `/compact` in Claude Code against a local and a remote server, and one in OpenCode 2.x, each recorded in this spec with the version used, as daydream's adapters are.

## Phases

1. **Server**: `thread.rs` (append, cap, build), the `/hook` route, the settings, and the tests above apart from the real runs.
2. **Claude Code**: the thin client in `hook.rs` (new `Event` variants UserPromptSubmit, Stop, PostToolUse, PreCompact, PostCompact; SessionStart `compact` answering the thread), `install-hooks --thread`, and the real runs.
3. **OpenCode 2.x**: the plugin's events and compaction hook, and a real run.
4. **Later**:
   - leading with what the PostCompact summary dropped;
   - OpenCode's `result.summary` option;
   - recall over the session's own events when the person refers back (the server has the embedder);
   - a switch and a Clear threads button in the panel and tray;
   - the guides.
