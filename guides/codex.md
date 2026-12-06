# Connecting OmniMem to OpenAI Codex CLI

Codex CLI is OpenAI's open source coding agent for the terminal. It's configured in TOML and speaks Streamable HTTP natively, which is exactly what OmniMem 7 serves, so connecting it is a two-line job. OmniMem gives it a memory that outlasts the session, and hooks that stop it repeating an approach your project already tried and dropped.

## The quick way

On the desktop app, the tray or menu bar menu does it:

1. **Add to Codex** connects Codex to OmniMem. Restart Codex afterwards
2. **Add hooks to Codex** adds the dead-end guard and the briefing. Codex asks you to trust them the next time it starts

Without the menu, put this in `~/.codex/config.toml`:

```toml
[mcp_servers.omnimem]
url = "http://127.0.0.1:8765/mcp"
```

Then add the hooks:

```bash
omnimem install-hooks --codex
```

Start Codex and say yes when it asks about the new hooks. The rest of this page says what each step does and what your choices are.

## What you get

| | What it does | How |
|---|---|---|
| Memory | Gives Codex OmniMem's tools: recall, remember, the project briefing and the rest | An `[mcp_servers.omnimem]` entry in `config.toml` |
| Dead-end guard | Stops a shell command or file edit that repeats an approach this project abandoned, and tells the model what worked instead | A `PreToolUse` hook |
| Briefing | Starts a conversation with where the project stands and what has been abandoned | A `SessionStart` hook |
| Daydream | Reads your past Codex sessions and suggests what's worth remembering, for you to accept | `omnimem logs import`, whenever you like |

The connection and the hooks are separate, and you can have either without the other.

## Step by step

### 1. Add OmniMem to Codex

**From the menu.** **Add to Codex** appears in the tray or menu bar menu once Codex is installed (its `codex` command, its `~/.codex` folder, or on a Mac the Codex app). It writes the entry into `~/.codex/config.toml`, with your access token as an `http_headers` line if one is set, and keeps a copy of the file as it was beside it, as `config.toml.omnimem-backup`. It switches an `omnimem` entry that points somewhere else (a 6.x supergateway bridge, say) to this server, and leaves the rest of the file alone, comments included. Restart Codex afterwards.

**By hand.** Create or edit `~/.codex/config.toml`:

```toml
[mcp_servers.omnimem]
url = "http://127.0.0.1:8765/mcp"
```

On the desktop app, **Copy MCP URL** in the tray or menu bar menu puts that address on your clipboard.

The section name matters: it must be `[mcp_servers]` with an underscore. Write `[mcp-servers]` or `[mcpservers]` and Codex quietly ignores the whole block.

### 2. Add the hooks

From the tray or menu bar menu, choose **Add hooks to Codex**. Or from a terminal:

```bash
omnimem install-hooks --codex
```

Add `--dry-run` first if you'd like to see what it would do without anything being written:

```
/home/alex/.codex/hooks.json
  would add    SessionStart  /usr/bin/omnimem hook session-start
  would add    PreToolUse    /usr/bin/omnimem hook
Nothing written (--dry-run).
```

The path in each command is OmniMem's own, wherever it's installed.

### 3. Trust the hooks

Codex doesn't run a hook nobody has reviewed. The next time it starts it lists the new hooks and asks, and `/hooks` shows them any time. OmniMem deliberately doesn't do that step for you. The hooks are skipped until you've said yes.

### 4. Check it works

Start a Codex session and ask:

> Call the OmniMem health tool to check the connection

You should get back the record and vector counts per namespace, whether the embedding model is loaded, and the uptime.

## If OmniMem has an access token

If OmniMem has an access token set (`MCP_AUTH_TOKEN`, or **Access token** on the Configuration page), Codex has to send it:

```toml
[mcp_servers.omnimem]
url = "http://127.0.0.1:8765/mcp"
bearer_token_env_var = "OMNIMEM_TOKEN"
```

Then set the token in your shell:

```bash
export OMNIMEM_TOKEN=your-token-here
```

`bearer_token_env_var` takes the **name** of the variable, not the token itself. I've tripped over that one. If you'd rather keep the token in the file, `http_headers = { Authorization = "Bearer your-token-here" }` does the same, and it's what **Add to Codex** writes.

![The MCP server card on OmniMem's Configuration page, with the listen address, port, access token and public URL](../docs/images/guides/panel-configuration.webp)

*The **Access token** field on the Configuration page is `MCP_AUTH_TOKEN`.*

## Every project, or only one

| File | Scope | Use when |
|------|-------|----------|
| `~/.codex/config.toml` | All projects | OmniMem should be available everywhere (recommended) |
| `.codex/config.toml` (project root) | Single project | Only this project needs OmniMem (requires project trust) |

The hooks have the same choice:

```bash
omnimem install-hooks --codex            # every project: ~/.codex/hooks.json
omnimem install-hooks --codex --project  # this project only: .codex/hooks.json
```

## Hooks: stopping known dead ends

An agent with OmniMem connected still has to choose to ask it, and mostly doesn't. On OmniMem's dead-end benchmark, agents with the answer sitting in the store made no memory calls at all and walked straight into a failure the project had already recorded. What worked was putting the memory in the way of the action. Codex's hooks speak the same protocol as Claude Code's, so OmniMem's are exactly the [Claude Code hooks](../docs/claude-code-hook.md), `omnimem hook`:

- **The guard**, on `PreToolUse`, runs before Codex's shell (`Bash`) and its file edits (`apply_patch`). If what the call would put in place matches an approach this project abandoned, it denies the call, and Codex hands the model the reason: what was tried, why it failed and what worked instead. Reads are never matched, a shell command is only checked when it changes something, and the lines a patch takes out aren't read, so removing a dead end is never blocked
- **The briefing**, on `SessionStart`, hands a new conversation the project's briefing: where the work stands and what's been tried and abandoned. It runs at startup, after `/clear` and after a compaction, not for a resumed session, which already has it

Both fail open: if OmniMem's database can't be read, or anything else goes wrong, the call goes ahead.

Here is the guard refusing `cargo add kestrel-rs` in a project that had already given up on that crate:

```json
{
    "hookSpecificOutput": {
        "hookEventName": "PreToolUse",
        "permissionDecision": "deny",
        "permissionDecisionReason": "Stopped by project memory: this approach was already tried on this project and abandoned.\n\n… What worked instead: A limiter per shard with the pellham crate, no shared state between shards. …"
    }
}
```

And the briefing a new conversation in the same project starts with:

```
Project memory for `signal-box` (OmniMem)

Where this project is:
A small service that rate limits requests to the booking API, one limiter per shard.

Already tried on this project and abandoned. Do not spend turns rediscovering these:
- kestrel-rs: One global governor serialises every shard behind a single lock, so a busy shard starves the quiet ones (abandoned after significant effort)

What worked, the hard way:
- Start the bucket at its steady level, not full.
…
```

### Installing the hooks

Steps 2 and 3 above are the whole of it: **Add hooks to Codex** in the menu or `omnimem install-hooks --codex`, then trust them in Codex. Put `--db <file>` before `install-hooks` to point the hooks at another database.

What lands in `hooks.json` looks like this:

```json
{
  "hooks": {
    "SessionStart": [
      {
        "matcher": "^(startup|clear|compact)$",
        "hooks": [{ "type": "command", "command": "/usr/bin/omnimem hook session-start", "timeout": 15 }]
      }
    ],
    "PreToolUse": [
      {
        "matcher": "^(Bash|apply_patch)$",
        "hooks": [{ "type": "command", "command": "/usr/bin/omnimem hook", "timeout": 15 }]
      }
    ]
  }
}
```

The hooks run OmniMem by its full path. If you move or reinstall it, install them again: the menu says **Update hooks in Codex** when the hooks on disk aren't the ones it would write. Codex skips a hook again whenever its command changes, so after an **Update hooks in Codex** you'll be asked to trust them once more.

Any other hooks in the file are kept. An `omnimem hook` command you added by hand counts as OmniMem's and is replaced.

If you keep your hooks inline in `config.toml` (`[[hooks.PreToolUse]]`) instead, Codex reads both and warns that one folder has two formats. Either move yours into `hooks.json` or copy the two entries above into your `config.toml` and skip the installer.

### Limits

- The project is named after the folder Codex was started in, or `OMNIMEM_PROJECT` when that's set, the same as the Claude Code hooks
- The hooks read OmniMem's database directly, so they need OmniMem on the same machine as Codex
- Claude Code's third hook, recording what a session did when it ends, isn't installed: Codex gives `SessionEnd` at most three seconds, which isn't long enough to load the embedding model, and its transcript isn't in the form OmniMem reads
- Codex's hosted tools (web search) and MCP tools aren't checked, only what it runs and edits locally
- Not available in the Flatpak, whose sandbox can't reach `~/.codex`

## Session logs

From 7.2 OmniMem can learn from your Codex sessions as well as from what the agent chooses to remember ([daydream](../docs/daydream.md)). It reads the rollout files Codex keeps in `~/.codex/sessions` (or `$CODEX_HOME`), compressed ones included. Every log goes through the scrub gate before anything is stored, OmniMem keeps an index and not the conversation, and what it finds is only a suggestion until you accept it.

```bash
omnimem logs scan --client codex ~/.codex/sessions   # a dry run: what the gate would take out
omnimem logs import --client codex        # read them
```

Codex has no hook for a session ending, so there is nothing to set up: read them when you like.

![The Sources tab of the Daydream page in OmniMem's settings panel, with a card for each client, where its sessions are and a Read now button](../docs/images/guides/panel-daydream-sources.webp)

*The same thing without a terminal: **Read now** on Codex's card, on the **Sources** tab of the **Daydream** page.*

The adapter is built from Codex's own source and hasn't been checked against a real install yet, so if it reads your sessions wrongly, or not at all, please open an issue.

## Coming from 6.x

The old supergateway bridge to `/sse` isn't needed any more. Point Codex straight at `/mcp`.

## If something isn't working

- **The tools have vanished, or never appeared.** Check your TOML first. A syntax error isn't reported: Codex carries on without the server. The same goes for a section called anything but `[mcp_servers]`.
- **OmniMem isn't answering.** `curl http://127.0.0.1:8765/healthz` should come back with `{"status": "ok"}`. On the desktop app the tray icon's status line tells you too.
- **The hooks don't run.** Codex skips them until you've trusted them. Type `/hooks` to see where they stand.
- **An option here doesn't match your Codex.** Codex moves quickly, so check the [Codex CLI repository](https://github.com/openai/codex) for the latest MCP options.
