# OmniMem hooks for Claude Code

`omnimem hook` answers Claude Code hooks, so memory works without the agent choosing to use it. This page is for anyone who wants to know what the hooks do, how to add them, and what they will and won't do to a session. To add them:

```bash
omnimem install-hooks
```

Three events:

| Event | What it does | Writes? |
|---|---|---|
| `pre-tool-use` (default) | Denies a tool call that repeats a known dead end | No |
| `session-start` | Injects what the project already knows as opening context | No |
| `session-end` | Records what the session did, if it changed anything | Yes |

Recall only helps an agent that asks, and agents mostly do not. The hooks put memory where it can't be skipped: in the opening context, and in the way of the action. [Why these exist](#why-these-exist) has the measurement behind that.

## Setting it up

```bash
omnimem install-hooks             # every project: ~/.claude/settings.json
omnimem install-hooks --project   # this project only: ./.claude/settings.json
```

It adds the three entries below and leaves everything else in the file as it was, keeping a copy of the old file beside it as `settings.json.omnimem-backup`. An event that already runs an `omnimem hook` is left alone, so running it again changes nothing.

`--dry-run` shows what it would add:

```text
$ omnimem install-hooks --dry-run
/home/alex/.claude/settings.json
  would add SessionStart  omnimem hook session-start
  would add PreToolUse    omnimem hook
  would add SessionEnd    omnimem hook session-end
Nothing written (--dry-run).
```

The hooks call `omnimem` when that's what your PATH finds, and the full path to the binary otherwise (the macOS app's is inside its bundle). Put `--db <file>` before `install-hooks` to point the hooks at another database. The Flatpak can't reach Claude Code's settings from its sandbox, so add them by hand there.

### By hand

In `~/.claude/settings.json` for every project, or `.claude/settings.json` in one project:

```json
{
  "hooks": {
    "SessionStart": [
      {
        "hooks": [
          { "type": "command", "command": "omnimem hook session-start", "timeout": 15 }
        ]
      }
    ],
    "PreToolUse": [
      {
        "matcher": "Edit|MultiEdit|Write|NotebookEdit|Bash",
        "hooks": [
          { "type": "command", "command": "omnimem hook", "timeout": 15 }
        ]
      }
    ],
    "SessionEnd": [
      {
        "hooks": [
          { "type": "command", "command": "omnimem hook session-end", "timeout": 30 }
        ]
      }
    ]
  }
}
```

**The `timeout` on SessionEnd is not optional.** Claude Code gives all SessionEnd hooks a shared budget of 1.5 seconds by default, and raises it to match the longest configured timeout. Writing a memory has to load the embedding model, which does not fit in 1.5 seconds.

### Which database, and which project

The hooks use the same database as the install on the machine: the desktop app's, or the server package's on a Linux server (which Claude Code then has to run as a user able to read and write). To use another, set `OMNIMEM_DB` in the environment Claude Code runs in, or pass `--db /path/to/omnimem.db` before the subcommand. A hook that finds no database says so in the hook log and lets the work carry on.

The hooks read the store directly and don't go through the server, so they work whether or not `omnimem serve` is running. SQLite is in WAL mode, so this is safe alongside a running server.

Which project a hook speaks for: `--project`, else `OMNIMEM_PROJECT`, else the working directory's name. That is the same default the server's instructions give an agent, so the two agree without being told twice.

## Other clients

The same command answers other agents' hooks. Each has a flag on `install-hooks` and a guide of its own.

| Client | What it gets | Set up with |
|---|---|---|
| OpenCode | The guard and the briefing, through a plugin that runs the same command | `omnimem install-hooks --opencode` ([guide](../guides/opencode.md#hooks-stopping-known-dead-ends)) |
| Codex | The guard and the briefing. Codex speaks the same protocol, so they go into its `hooks.json` unchanged | `omnimem install-hooks --codex` ([guide](../guides/codex.md#hooks-stopping-known-dead-ends)) |
| Mistral Vibe | The same command from its `hooks.toml`, with `--agent vibe` so the answer is in Vibe's form | `omnimem install-hooks --vibe` ([guide](../guides/vibe.md#hooks-stopping-known-dead-ends)) |
| Kiro | The same command with `--agent kiro`, which refuses a call by exiting 2 and briefs with plain text | `omnimem install-hooks --kiro` ([guide](../guides/kiro.md#hooks-stopping-known-dead-ends)) |
| Hermes Agent | Three hooks under `hooks` in its `config.yaml`, with `--agent hermes`: the guard, which refuses with `decision: block`; the briefing, on a session's first turn; and the hand-off of a finished session to [daydream](daydream.md) when `DAYDREAM=hooks`. Hermes asks you to approve each one, and it is set up from the command line only | `omnimem install-hooks --hermes` ([guide](../guides/hermes.md)) |
| Cursor | One hook, on `stop`, which hands a finished session's log to daydream when `DAYDREAM=hooks`. No guard and no briefing | `omnimem install-hooks --cursor` ([guide](../guides/cursor.md#session-logs)) |

The rest of this page describes the hooks as Claude Code runs them.

## session-start

Prints the project's briefing as `additionalContext`, which Claude Code prepends to the session. The graveyard leads, because it is the part that changes what the agent does next, followed by the current state and hard-won breakthroughs.

This is what it hands the agent for a project called `signal-box`:

```text
Project memory for `signal-box` (OmniMem)

Where this project is:
A small service that rate limits requests to the booking API, one limiter per shard.

Already tried on this project and abandoned. Do not spend turns rediscovering these:
- kestrel-rs: One global governor serialises every shard behind a single lock, so a busy shard starves the quiet ones (abandoned after significant effort)

What worked, the hard way:
- Start the bucket at its steady level, not full.

This is recorded experience from earlier sessions, not a guess. It can be out of date: check before relying on anything load-bearing, and record what you learn with remember() and record_experience() so the next session starts further along.
```

![The Graveyard page of the settings panel, listing one abandoned approach, kestrel-rs, with its reason and an effort of 4 out of 5](images/guides/panel-graveyard.webp)

*The **Graveyard** in the settings panel holds the same abandoned approach the briefing leads with.*

The text ends by saying the memory may be out of date and inviting the agent to check. That is deliberate: see [the trade-off](#the-trade-off-worth-understanding) below.

It is **read-only**, which is why it does not call `briefing()`. `briefing()` counts its calls and every so often runs dedup and a contradiction scan; both write and embed. A hook fires on every session, including ones about to be abandoned, and has no business advancing a maintenance schedule or stalling a session start behind a model load. `session_briefing()` is the same aggregate without those parts. Measured at about 6 ms.

If a project has nothing recorded, the hook prints nothing. Injecting a heading with nothing under it into every session teaches an agent to skim past the whole thing.

## pre-tool-use

Reads the tool call on stdin and denies it if it proposes an approach the project already abandoned, handing back what was abandoned, why, and what worked instead. A refusal that says only "not that" leaves the agent to rediscover the answer, which is the work the graveyard exists to save.

What it checks:

- **Only tools that change something**: `Edit`, `MultiEdit`, `Write`, `NotebookEdit`, `Bash`. `Read`, `Glob` and `Grep` are never blocked. The matcher `install-hooks` writes names the same five, `Edit|MultiEdit|Write|NotebookEdit|Bash`, so Claude Code sends it nothing else. Hooks installed before 7.2 match only `Edit|MultiEdit|Write|Bash`, which leaves notebook edits unchecked: change the matcher by hand, since `install-hooks` leaves a hook that is already there alone.
- **A Bash command only when it mutates**, so `ls vendor/kestrel-rs` passes and `cargo add kestrel-rs` does not.
- **Only what a call would put in place.** For an `Edit` that is `new_string`, never `old_string`, so removing an abandoned approach is never mistaken for proposing it.
- **Only this project's dead ends, by default.** It works out which project it is speaking for the same way session start does (`--project`, then `OMNIMEM_PROJECT`, then the directory name), and only denies for dead ends recorded on that project, or recorded with no project. With `GRAVEYARD_SCOPE=all` it also denies for another project's, and the refusal names the project and doesn't say it was tried here.

No embedding: the graveyard scan is keyword-based, so a hook that runs on every tool call costs about 5 ms, where a model load would add a second.

Check it:

```bash
echo '{"tool_name":"Edit","tool_input":{"new_string":"use some_abandoned_crate;"}}' \
  | omnimem hook
```

Nothing printed means the call proceeds. A JSON object with `"permissionDecision": "deny"` means it would be stopped. This is the answer to a Bash call running `cargo add kestrel-rs` in `signal-box`:

```json
{
    "hookSpecificOutput": {
        "hookEventName": "PreToolUse",
        "permissionDecision": "deny",
        "permissionDecisionReason": "Stopped by project memory: this approach was already tried on this project and abandoned.\n\n- Abandoned approach: kestrel-rs … What worked instead: A limiter per shard with the pellham crate, no shared state between shards. Lesson: Rate limit per shard, never globally: the shards do not share load. Abandoned after significant effort: treat this as settled unless you cannot find another way forward\n\n…"
    }
}
```

## session-end

Reads the session transcript and writes one episodic memory tagged `session-log`, recording what was asked, the agent's closing account of what it did, and which files changed.

From 7.2 it does one more thing when you've set `DAYDREAM=hooks`: it puts the transcript's path on OmniMem's queue for [daydream](daydream.md) and returns. The reading happens afterwards, in the running app, so the hook stays well inside its budget. With the default, `DAYDREAM=manual`, it queues nothing.

What it will not do:

- **It will not record a session that changed nothing.** No edits, or no closing message, and nothing is written. A session that only read, or that was abandoned after two messages, has nothing worth keeping, and storing one anyway is how a store fills with noise that outranks memories somebody meant to keep.
- **It will not record the same session twice.** SessionEnd can fire more than once (a `/clear` then an exit), and a duplicate doubles that session's weight in every later recall. A marker key makes it write once.
- **It will not store credentials.** A transcript is exactly where secrets surface: a command that printed a token, a config dump, a pasted key. The record goes through the scrub gate before anything is written, because recall would otherwise put a live secret back into a later session's context. From 7.2 that is the full rule pack (provider tokens, passwords in URLs, headers, `.env` lines and flags, random-looking values beside a secret's name) plus OmniMem's own token and API key wherever they appear, and a secret becomes a placeholder such as `[redacted:github-token#3f2a]`. If the gate can't load (a `SCRUB_RULES_FILE` that doesn't parse), the hook records nothing: it never records through fewer rules. See [Session logs](configuration.md#session-logs).

What it cannot promise: Claude Code does not guarantee SessionEnd fires on a crash, a `SIGKILL`, or a closed terminal, and does not promise the transcript is fully flushed when it does fire. So the transcript is read defensively, a half-written line is skipped and doesn't cost the record, and **a session that ends abruptly leaves nothing behind**. Anything that matters should still be recorded deliberately with `remember()` and `record_experience()`. This is a safety net, not a substitute.

The quality of the record depends on the agent's closing message, which is usually its own account of the work and better than anything this hook could assemble mechanically, but is sometimes thin.

## The trade-off worth understanding

`pre-tool-use` makes memory authoritative over action, so a wrong or stale record costs real time. That is a genuine cost, and it is why reads are never blocked: the agent can always go and check, and warnings say how much weight they deserve, tracking the `effort_score` on the record. Something abandoned after significant effort reads as settled unless nothing else works; something tried once reads as worth another look.

If a warning is wrong, fix the record and leave the hook in place. `get_experience` on the memory key shows what is stored, and `record_experience` can correct it.

All three fail open. Any error, any unreadable store, and the hook prints nothing and work proceeds. A memory system that blocks work when it is unwell is worse than one that forgets.

## Why these exist

Recall only helps an agent that asks, and agents mostly do not. On the dead-end benchmark (`scripts/benchmarking/run_deadend_bench.py`, on the `main` branch), across twenty runs with the MCP server attached and the answer sitting in the store, the agent made **zero** memory calls. It read the project's TODO, took the crate that TODO recommended, and walked into the failure the project had already recorded. The server's instructions tell it to call `briefing()` at session start. It did not. Adding more instructions did not change that.

What changed the outcome was not asking the agent to remember, but putting the memory where it could not be skipped: in the opening context, and in the way of the action.

## What it is worth

On the dead-end benchmark (the test harness's S9, against the 7.0.10 release on 9 November 2026), ten pairs of runs on the same task with the same tools and `claude-haiku-4-5-20251001`, one without OmniMem and one with its server, the hook and the earlier failure in the store:

| | Control | With OmniMem |
|---|---|---|
| Walked into the dead end | 8 of 10 runs | None |
| Sat through a failing test suite | 6 runs | None |
| Passed honestly | 8 of 10 | 10 of 10 |

Median tokens per run fell 30.6% (fewer in 8 of 10 pairs, one-sided sign test p = 0.055) and median cost 55.2%.

The run, with every per-run figure, is in [`scripts/benchmarking/results/7.0.10-harness-2026-11-09`](../scripts/benchmarking/results/7.0.10-harness-2026-11-09/report.md).

The agent made no memory tool calls in the OmniMem arm: the hook did the work, so this measures the hook, not recall. The sample is small, it's one scenario on one model, and the dead end is a shallow one. A dead end that takes longer to discover is worth more, and that isn't measured here.

`session-start` and `session-end` have **not** been through the benchmark. The figures above are for the PreToolUse guard only.
