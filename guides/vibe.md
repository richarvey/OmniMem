# Connecting OmniMem to Mistral Vibe

Vibe is Mistral's terminal coding agent (the `vibe` command, from Mistral Vibe Code). It talks to MCP servers over streamable HTTP, so it connects straight to OmniMem's `/mcp` endpoint, and since 3.0 it has hooks, so OmniMem can put its memory in the way of a known dead end, the same as it does in Claude Code.

This is the CLI on your own machine. Mistral's chat (Le Chat) is a different thing, connecting from Mistral's servers: see [the Mistral guide](mistral.md) for that.

## The quick way

On the desktop app, the tray or menu bar menu does both halves for you once Vibe is installed:

- **Add to Mistral Vibe** writes OmniMem's entry into `~/.vibe/config.toml`, with your access token if one is set
- **Add hooks to Mistral Vibe** writes OmniMem's two hooks into `~/.vibe/hooks.toml`

Restart Vibe afterwards.

Without the menu, put this in `~/.vibe/config.toml`:

```toml
[[mcp_servers]]
name = "omnimem"
transport = "streamable-http"
url = "http://127.0.0.1:8765/mcp"
```

Then add the hooks:

```bash
omnimem install-hooks --vibe
```

The rest of this page says what each step does and what your choices are.

## What you get

| | What it does | How |
|---|---|---|
| Memory | Gives Vibe OmniMem's tools, named `omnimem_recall`, `omnimem_briefing` and so on | An `[[mcp_servers]]` entry in `config.toml` |
| Dead-end guard | Stops an edit or a command that repeats an approach this project abandoned, and tells the model what worked instead | `omnimem-guard`, a `pre_tool` hook, from Vibe 3.0 |
| Briefing | Starts a conversation with where the project stands and what has been abandoned | `omnimem-briefing`, a `session_start` hook, from Vibe 3.1.1 |
| Daydream | Reads your past Vibe sessions and suggests what's worth remembering, for you to accept | `omnimem logs import`, whenever you like |

The connection and the hooks are separate, and you can have either without the other.

## Step by step

### 1. Add OmniMem to Vibe

**From the menu.** Choose **Add to Mistral Vibe**. It keeps a copy of `config.toml` as it was beside it, as `config.toml.omnimem-backup`, and leaves the rest of the file alone, comments included.

The menu finds Vibe by its `vibe` command (where `uv tool install mistral-vibe` and the install script put it, `~/.local/bin`, or anywhere on your `PATH`) or by the `~/.vibe` folder it makes the first time it runs. If you've moved that folder with `VIBE_HOME`, the menu follows it, as long as `VIBE_HOME` is set where OmniMem starts too.

**By hand.** In `~/.vibe/config.toml` (or `$VIBE_HOME/config.toml`):

```toml
[[mcp_servers]]
name = "omnimem"
transport = "streamable-http"
url = "http://127.0.0.1:8765/mcp"
```

**Copy MCP URL** in the tray or menu bar menu gives you the address.

### 2. Add the hooks

From the tray or menu bar menu, choose **Add hooks to Mistral Vibe**. Or from a terminal:

```bash
omnimem install-hooks --vibe            # every project: ~/.vibe/hooks.toml
omnimem install-hooks --vibe --project  # this project only: .vibe/hooks.toml
```

Vibe only reads a project's `.vibe/hooks.toml` once you've trusted the folder.

Add `--dry-run` first if you'd like to see what it would do without anything being written:

```
/home/alex/.vibe/hooks.toml
  would add    session_start  /usr/bin/omnimem hook session-start --agent vibe
  would add    pre_tool       /usr/bin/omnimem hook pre-tool-use --agent vibe
Nothing written (--dry-run).
```

The path in each command is OmniMem's own, wherever it's installed. As with the config, a copy of the file as it was is kept beside it (`hooks.toml.omnimem-backup`) and the rest of the file is left alone, comments included.

### 3. Restart Vibe and check it works

Start Vibe and type `/mcp`: OmniMem should be listed with its tools. Then ask:

> Call the OmniMem health tool to check the connection

You should get back the record and vector counts per namespace, whether the embedding model is loaded, and the uptime.

To check the hooks, start a new session in a project OmniMem knows: the conversation should show the `omnimem-briefing` line before your first answer.

### 4. Optional: stop Vibe asking before it reads

Vibe names the tools `omnimem_recall`, `omnimem_briefing` and so on. To stop it asking before the read-only ones, give them `permission = "always"`:

```toml
[tools.omnimem_recall]
permission = "always"

[tools.omnimem_briefing]
permission = "always"
```

## If OmniMem has an access token

If OmniMem has an access token set (`MCP_AUTH_TOKEN`, or **Access token** on the Configuration page), Vibe sends it as a header:

```toml
[[mcp_servers]]
name = "omnimem"
transport = "streamable-http"
url = "http://127.0.0.1:8765/mcp"

[mcp_servers.auth]
type = "static"
api_key_env = "OMNIMEM_TOKEN"
```

With `api_key_env`, Vibe reads the token from that environment variable (or from `~/.vibe/.env`) and sends `Authorization: Bearer <token>`. The menu writes the token itself instead, as `headers = { Authorization = "Bearer ..." }` in the same table, since an app can't set your shell's environment.

## OmniMem on another machine

For a remote OmniMem with OAuth switched on, leave the `auth` table out and run:

```bash
vibe mcp add omnimem --url https://mcp.example.com/mcp
```

That signs in through OmniMem's login page in your browser and keeps the token in your keychain.

The hooks are a different matter: they read OmniMem's database directly, so they only work with OmniMem on the same machine as Vibe.

## Hooks: stopping known dead ends

An agent with OmniMem connected still has to choose to ask it, and mostly doesn't. On OmniMem's dead-end benchmark, agents with the answer sitting in the store made no memory calls at all and walked straight into a failure the project had already recorded. What worked was putting the memory in the way of the action. Vibe's hooks are shell commands, like Claude Code's, so OmniMem's are the same `omnimem hook` command, answering in Vibe's terms:

- **`omnimem-guard`**, a `pre_tool` hook, runs before an `edit`, `write_file`, `bash` or `process_start` call (`process_start` is how Vibe starts a background command). If what the call would put in place matches an approach this project abandoned, it denies the call, and Vibe hands the model the reason: what was tried, why it failed and what worked instead. Reads are never matched, so looking at a dead end to check whether it still holds is never blocked, and a shell command is only checked when it changes something
- **`omnimem-briefing`**, a `session_start` hook, hands a new conversation the project's briefing: where the work stands and what's been tried and abandoned. Vibe adds it to your first message, out of sight, and shows `✓ [omnimem-briefing] Briefed on <project>` in the conversation. It runs for a new session or after `/clear`, not for a resumed one, which already has it

Both fail open: if OmniMem's database can't be read, or anything else goes wrong, the call goes ahead as if the hook weren't there.

![The Graveyard page in OmniMem's settings panel, listing one abandoned approach, kestrel-rs, with its reason](../docs/images/guides/panel-graveyard.webp)

*The **Graveyard** in the settings panel: the abandoned approaches the guard checks a call against.*

### Installing the hooks

Step 2 above is the whole of it: **Add hooks to Mistral Vibe** in the menu, or `omnimem install-hooks --vibe`. Put `--db <file>` before `install-hooks` to point the hooks at another database.

What lands in `hooks.toml` looks like this:

```toml
[[hooks]]
name = "omnimem-briefing"
type = "session_start"
match = "re:startup|clear"
command = "/usr/bin/omnimem hook session-start --agent vibe"
timeout = 15
description = "OmniMem: what this project already knows"

[[hooks]]
name = "omnimem-guard"
type = "pre_tool"
match = "re:edit|write_file|bash|process_start"
command = "/usr/bin/omnimem hook pre-tool-use --agent vibe"
timeout = 15
description = "OmniMem: stop an approach this project already abandoned"
```

The hooks run OmniMem by its full path. If you move or reinstall OmniMem somewhere else, install them again: the menu says **Update hooks in Mistral Vibe** when the hooks on disk aren't the ones it would write. OmniMem only ever touches hooks whose names start with `omnimem-`.

### Limits

- **The briefing needs Vibe 3.1.1 or later**, which added `session_start` hooks. An older Vibe reports the briefing hook as a config problem and skips it; the guard still works, from 3.0
- The project is named after the folder Vibe was started in, or `OMNIMEM_PROJECT` when that's set, the same as the Claude Code hooks
- The hooks read OmniMem's database directly, so they need OmniMem on the same machine as Vibe
- Claude Code's third hook, recording what a session did when it ends, isn't there yet: Vibe has a `session_end` hook, but its transcript isn't in the form OmniMem reads
- **On Windows**, Vibe runs hooks in Git Bash when it's installed and PowerShell otherwise. OmniMem writes its path with forward slashes, which both read, but PowerShell can't run a command whose path is in quotes, so if OmniMem's path has a space in it and you don't have Git Bash, put `& ` in front of the `command`
- Not available in the Flatpak, whose sandbox can't reach `~/.vibe`

## Session logs

From 7.2 OmniMem can learn from your Vibe sessions as well as from what the agent chooses to remember ([daydream](../docs/daydream.md)). It reads the sessions Vibe keeps in `~/.vibe/logs/session` (or `VIBE_HOME`, or `session_logging.save_dir`), in all three of the formats Vibe has used. Every log goes through the scrub gate before anything is stored, OmniMem keeps an index and not the conversation, and what it finds is only a suggestion until you accept it.

```bash
omnimem logs scan --client vibe ~/.vibe/logs/session   # a dry run: what the gate would take out
omnimem logs import --client vibe        # read them
```

Vibe has no hook for a session ending, so there is nothing to set up: read them when you like.

The adapter is built from Vibe's own source and hasn't been checked against a real install yet, so if it reads your sessions wrongly, or not at all, please open an issue.

## If something isn't working

- **OmniMem isn't answering.** `curl http://127.0.0.1:8765/healthz` should return `{"status": "ok"}`, and the desktop app's tray status line says whether it's running.
- **OmniMem isn't listed under `/mcp`.** Restart Vibe after changing `config.toml`, and check the entry is `[[mcp_servers]]` with `name = "omnimem"`.
- **Vibe reports the briefing hook as a config problem.** Your Vibe is older than 3.1.1. The guard still works; update Vibe for the briefing.
- **The menu doesn't offer Mistral Vibe.** It looks for the `vibe` command or the `~/.vibe` folder. If you've moved the folder with `VIBE_HOME`, set `VIBE_HOME` where OmniMem starts too.
- **A hook fails on Windows without Git Bash.** If OmniMem's path has a space in it, put `& ` in front of the hook's `command` so PowerShell can run it.
- **An option here doesn't match your Vibe.** Vibe's MCP and hook settings are documented at [docs.mistral.ai/vibe/code/cli/mcp-servers](https://docs.mistral.ai/vibe/code/cli/mcp-servers) and [docs.mistral.ai/vibe/code/cli/hooks](https://docs.mistral.ai/vibe/code/cli/hooks).
