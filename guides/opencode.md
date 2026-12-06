# Connecting OmniMem to OpenCode

OpenCode is an open source terminal coding agent. It supports remote MCP servers over Streamable HTTP, so it connects straight to OmniMem's `/mcp` endpoint. OmniMem gives it a memory that outlasts the session, and a plugin that stops it repeating an approach your project already tried and dropped.

## The quick way

On the desktop app, the tray or menu bar menu does it:

1. **Add to OpenCode** connects OpenCode to OmniMem
2. **Add hooks to OpenCode** adds the plugin with the dead-end guard and the briefing. Restart OpenCode to load it

Without the menu, put this in `~/.config/opencode/opencode.json`:

```json
{
  "$schema": "https://opencode.ai/config.json",
  "mcp": {
    "omnimem": {
      "type": "remote",
      "url": "http://127.0.0.1:8765/mcp",
      "oauth": false,
      "timeout": 15000
    }
  }
}
```

Then add the plugin and restart OpenCode:

```bash
omnimem install-hooks --opencode
```

The rest of this page says what each step does and what your choices are.

## What you get

| | What it does | How |
|---|---|---|
| Memory | Gives OpenCode OmniMem's tools: recall, remember, the project briefing and the rest | An `omnimem` entry under `mcp` in `opencode.json` |
| Dead-end guard | Stops a tool call that repeats an approach this project abandoned, and tells the model what worked instead | OmniMem's plugin, before a tool call that changes something |
| Briefing | Adds what OmniMem knows about the project to the system prompt | The same plugin, once per session |
| Daydream | Reads your OpenCode sessions and suggests what's worth remembering, for you to accept | `omnimem logs import`, or the plugin when `DAYDREAM=hooks` |

The connection and the plugin are separate, and you can have either without the other.

## Step by step

### 1. Add OmniMem to OpenCode

**From the menu.** Choose **Add to OpenCode** in the tray or menu bar. It writes OmniMem's entry in the global OpenCode config and keeps the previous file beside it with the suffix `.omnimem-backup`. If OmniMem uses a bearer token, the entry sends that token. If it uses only OAuth, open `/mcps` in OpenCode, select OmniMem and sign in. **Update authentication in OpenCode** repairs an older entry that disabled OAuth.

**By hand.** Create or edit `~/.config/opencode/opencode.json` for global access:

```json
{
  "$schema": "https://opencode.ai/config.json",
  "mcp": {
    "omnimem": {
      "type": "remote",
      "url": "http://127.0.0.1:8765/mcp",
      "oauth": false,
      "timeout": 15000
    }
  }
}
```

On the desktop app, **Copy MCP URL** in the tray or menu bar menu gives you the address.

Three things in there are worth knowing about:

- OpenCode uses `"mcp"` as the top-level key (not `"mcpServers"`) and `"type": "remote"` for anything on a network
- `"oauth": false` stops OpenCode trying to negotiate OAuth when it sees a 401. That's what you want with a plain access token, or none
- `"timeout": 15000` gives the first call room. OpenCode's default is 5 seconds, and the first call after OmniMem starts can take longer while the embedding model loads

### 2. Add the plugin

From the tray or menu bar menu, choose **Add hooks to OpenCode**. Or from a terminal:

```bash
omnimem install-hooks --opencode            # every project: ~/.config/opencode/plugins/omnimem.js
omnimem install-hooks --opencode --project  # this project only: .opencode/plugins/omnimem.js
```

Add `--dry-run` first if you'd like to see what it would do without anything being written:

```
/home/alex/.config/opencode/plugins/omnimem.js
  would add the OmniMem plugin
Nothing written (--dry-run).
```

Restart OpenCode to load it.

### 3. Check it works

Start an OpenCode session and ask:

> Call the OmniMem health tool to check the connection

You should get back the record and vector counts per namespace, whether the embedding model is loaded, and the uptime.

Once it's configured the tools are available to the model automatically. Things to try:

- "Call the OmniMem briefing tool for this project"
- "Remember this decision in OmniMem"
- "Check whether we've tried this approach before"

## If OmniMem has an access token

If OmniMem has an access token set (`MCP_AUTH_TOKEN`, or **Access token** on the Configuration page), add it as a header:

```json
{
  "$schema": "https://opencode.ai/config.json",
  "mcp": {
    "omnimem": {
      "type": "remote",
      "url": "http://127.0.0.1:8765/mcp",
      "headers": {
        "Authorization": "Bearer {env:OMNIMEM_TOKEN}"
      },
      "oauth": false,
      "timeout": 15000
    }
  }
}
```

Set `OMNIMEM_TOKEN` in your shell. OpenCode uses `{env:VAR_NAME}`, single braces and no dollar.

Keep `"oauth": false` here. OpenCode watches for 401 responses and starts OAuth, which isn't what you want with a plain access token.

## OmniMem on another machine, with OAuth

If you've switched on OmniMem's OAuth for a remote server and want OpenCode to sign in through the login page, leave `"oauth": false` out and OpenCode will run the flow itself. The OAuth tokens it obtains are stored in `~/.local/share/opencode/mcp-auth.json`.

The plugin is a different matter: it reads OmniMem's database directly, so it only works with OmniMem on the same machine as OpenCode.

## Every project, or only one

OpenCode merges config from all of these, later ones winning on conflicts:

| Priority | Location | Use when |
|----------|----------|----------|
| Lowest | `~/.config/opencode/opencode.json` | OmniMem should be available everywhere (recommended) |
| Higher | `opencode.json` in the project root | Only this project needs OmniMem |
| Highest | `OPENCODE_CONFIG_CONTENT` environment variable | Inline JSON for CI or testing |

## Hooks: stopping known dead ends

An agent with OmniMem connected still has to choose to ask it, and mostly doesn't. On OmniMem's dead-end benchmark, agents with the answer sitting in the store made no memory calls at all and walked into a failure the project had already recorded. What worked was putting the memory in the way of the action. In Claude Code that's [hooks](../docs/claude-code-hook.md); in OpenCode it's a plugin, which runs the same `omnimem hook` command:

- **Before a tool call that changes something** (`shell`, `edit`, `write` and `patch`, or in OpenCode 1.x `bash` and `apply_patch`), it checks what the call would put in place against what this project tried and abandoned. A match stops the call, and the model is told what was tried, why it was dropped and what worked instead. Reads are never stopped, and neither is a shell command that only looks
- **At the start of each session**, it adds what OmniMem knows about the project to the system prompt: where the work stands, what was abandoned, and any contradictions waiting to be settled. It's fetched once per session

If OmniMem can't be run, or has nothing to say, the plugin stays out of the way and the work carries on.

The same file works with OpenCode 2.x and with 1.x from 1.18.29, which load plugins through different APIs.

![The Graveyard page in OmniMem's settings panel, listing one abandoned approach, kestrel-rs, with its reason](../docs/images/guides/panel-graveyard.webp)

*The **Graveyard** in the settings panel: the abandoned approaches the plugin checks a call against.*

### Installing the plugin

Step 2 above is the whole of it: **Add hooks to OpenCode** in the menu, or `omnimem install-hooks --opencode`, then restart OpenCode. Put `--db <file>` before `install-hooks` to point the plugin at another database.

The plugin runs OmniMem by its full path, since OpenCode's desktop app doesn't get your shell's `PATH`. If you move or reinstall OmniMem somewhere else, install the plugin again: the menu says **Update hooks in OpenCode** when the plugin on disk isn't the one it would write. A file called `omnimem.js` that OmniMem didn't write is never overwritten.

### Limits

- The project is named after the folder OpenCode was started in, or `OMNIMEM_PROJECT` when that's set, the same as the Claude Code hooks
- The hooks read OmniMem's database directly, so they need OmniMem on the same machine as OpenCode
- OpenCode doesn't run plugin hooks for tool calls made by a subagent started with the `task` tool ([anomalyco/opencode#5894](https://github.com/anomalyco/opencode/issues/5894)), so those calls aren't checked
- Claude Code's third hook, recording what a session did when it ends, isn't in the plugin: OpenCode has no event for a session ending
- From 7.2 the plugin tells OmniMem when a session goes idle, so it can read that session's log for [daydream](../docs/daydream.md). It does that only when you've set `DAYDREAM=hooks`; with the default it tells OmniMem nothing. Run `omnimem install-hooks --opencode` again to get the newer plugin
- Not available in the Flatpak, whose sandbox can't reach OpenCode's config folder

## Session logs

From 7.2 OmniMem can learn from your OpenCode sessions as well as from what the agent chooses to remember ([daydream](../docs/daydream.md)). It reads OpenCode's own store in `~/.local/share/opencode` (or `XDG_DATA_HOME`, or the file `OPENCODE_DB` names): the SQLite database newer versions keep, opened read-only, or the JSON files older ones did. Every log goes through the scrub gate before anything is stored, OmniMem keeps an index and not the conversation, and what it finds is only a suggestion until you accept it.

```bash
omnimem logs scan --client opencode ~/.local/share/opencode   # a dry run: what the gate would take out
omnimem logs import --client opencode        # read them
```

With `DAYDREAM=hooks` and the plugin installed, OpenCode tells OmniMem when a session goes idle and it is read then.

![The Sources tab of the Daydream page in OmniMem's settings panel, with a card for each client, where its sessions are and a Read now button](../docs/images/guides/panel-daydream-sources.webp)

*The same thing without a terminal: the **Sources** tab of the **Daydream** page has a card for each client whose sessions are here, with **Read now** on it.*

The adapter is built from OpenCode's own source and hasn't been checked against a real install yet, so if it reads your sessions wrongly, or not at all, please open an issue.

## Coming from 6.x

Change `/sse` to `/mcp`.

## If something isn't working

- **OmniMem isn't answering.** `curl http://127.0.0.1:8765/healthz` should return `{"status": "ok"}`, and the desktop app's tray status line says whether it's running.
- **Connected but no tools.** There's been a bug where OpenCode shows a green "connected" status but registers nothing. Restart OpenCode and check the terminal output.
- **OpenCode starts an OAuth sign-in you didn't want.** It watches for 401 responses and starts OAuth. With a plain access token, keep `"oauth": false`.
- **The first call times out.** OpenCode's default timeout is 5 seconds, and the first call after OmniMem starts can take longer while the embedding model loads. `"timeout": 15000` gives it room.
- **You're short of context.** Every tool description goes into the model's context on each request, and OmniMem has 50 tools. Set `"enabled": false` to switch OmniMem off for a session if you need the tokens back.
- **An option here doesn't match your OpenCode.** Check the [OpenCode documentation](https://opencode.ai/docs/mcp-servers/) for the latest MCP options.
