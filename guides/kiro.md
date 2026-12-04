# Connecting OmniMem to Kiro

Kiro is AWS's AI IDE, built on VS Code, and it plans before it codes. It supports Streamable HTTP MCP servers, and its spec-driven workflow pairs rather nicely with OmniMem's project context: the agent can load project state at the start of each session and store the decisions as your specs evolve, so the reasoning behind a design doesn't evaporate when you close the window.

## The quick way

On the desktop app, the tray or menu bar menu does it:

1. **Add to Kiro** connects Kiro to OmniMem. Kiro picks up the change as the file is saved, so there's nothing to restart
2. **Add hooks to Kiro** adds the dead-end guard and the briefing

Without the menu, put this in `~/.kiro/settings/mcp.json`:

```json
{
  "mcpServers": {
    "omnimem": {
      "type": "http",
      "url": "http://127.0.0.1:8765/mcp"
    }
  }
}
```

Then add the hooks:

```bash
omnimem install-hooks --kiro            # Kiro's CLI, every project
omnimem install-hooks --kiro --project  # this project, IDE and CLI
```

The IDE only reads hooks from the project, so for the IDE it's the second one. The rest of this page says what each step does and what your choices are.

## What you get

| | What it does | How |
|---|---|---|
| Memory | Gives Kiro's agent OmniMem's tools: recall, remember, the project briefing and the rest | An `omnimem` entry in `mcp.json` |
| Dead-end guard | Stops a shell command or file write that repeats an approach this project abandoned, and tells the model what worked instead | A `PreToolUse` hook |
| Briefing | Starts a session with where the project stands and what has been abandoned | A `SessionStart` hook |
| Daydream | Reads the Kiro CLI's conversations and suggests what's worth remembering, for you to accept | `omnimem logs import`, whenever you like |

The connection and the hooks are separate, and you can have either without the other.

## Step by step

### 1. Add OmniMem to Kiro

There are three ways, and they all end with the same entry.

**From the menu.** **Add to Kiro** appears in the tray or menu bar menu once Kiro is installed (its `~/.kiro` folder, its CLI, or on a Mac the Kiro app). It writes the entry into `~/.kiro/settings/mcp.json`, with your access token in the `Authorization` header if one is set (and the file then readable by you alone), and keeps a copy of the file as it was beside it, as `mcp.json.omnimem-backup`. It switches an `omnimem` entry that points somewhere else (a 6.x server, say) to this one and leaves every other server alone. Once Kiro reaches this OmniMem the item drops out of the menu.

**By hand.** Create or edit `~/.kiro/settings/mcp.json`:

```json
{
  "mcpServers": {
    "omnimem": {
      "type": "http",
      "url": "http://127.0.0.1:8765/mcp"
    }
  }
}
```

On the desktop app, **Copy MCP URL** in the tray or menu bar menu gives you the address.

**In Kiro's MCP panel.**

1. Open the **MCP Servers** panel from the sidebar or command palette
2. Click **Add Server**
3. Choose **HTTP** as the transport
4. Enter the URL: `http://127.0.0.1:8765/mcp`
5. Add the authorisation header if you've set a token

### 2. Add the hooks

From the tray or menu bar menu, choose **Add hooks to Kiro**. Or from a terminal:

```bash
omnimem install-hooks --kiro            # Kiro's CLI, every project: ~/.kiro/hooks/omnimem.json
omnimem install-hooks --kiro --project  # this project, IDE and CLI: .kiro/hooks/omnimem.json
```

Kiro's CLI reads hooks from `~/.kiro/hooks`, but the IDE reads them from the workspace's `.kiro/hooks`, so for the IDE run the `--project` form in each project you want guarded.

Add `--dry-run` first if you'd like to see what it would do without anything being written:

```
/home/alex/.kiro/hooks/omnimem.json
  would add    SessionStart  /usr/bin/omnimem hook session-start --agent kiro
  would add    PreToolUse    /usr/bin/omnimem hook pre-tool-use --agent kiro
Nothing written (--dry-run).
```

The path in each command is OmniMem's own, wherever it's installed.

### 3. Check it works

In Kiro's chat panel, ask:

> Can you call the OmniMem health tool?

You should get back the record and vector counts per namespace, whether the embedding model is loaded, and the uptime.

From there the tools are available to Kiro's agent. Things to try:

- "Call the OmniMem briefing tool for this project"
- "Remember this architectural decision in OmniMem"
- "Check whether we've tried this approach before"

## If OmniMem has an access token

If OmniMem has an access token set (`MCP_AUTH_TOKEN`, or **Access token** on the Configuration page), add it as a header:

```json
{
  "mcpServers": {
    "omnimem": {
      "type": "http",
      "url": "http://127.0.0.1:8765/mcp",
      "headers": {
        "Authorization": "Bearer ${OMNIMEM_TOKEN}"
      }
    }
  }
}
```

Set `OMNIMEM_TOKEN` in your shell environment (`.zshrc`, `.bashrc`) so Kiro can expand it.

The IDE and the CLI disagree on the syntax. The IDE uses `${VAR_NAME}` but the Kiro CLI expects `${env:VAR_NAME}`, so one `mcp.json` can't serve both without editing.

Stick with an access token rather than OAuth. Kiro hasn't been able to complete localhost OAuth redirects in the versions I've tried, and a token in `headers` works fine. OAuth is for clients like claude.ai that connect from elsewhere.

## Every project, or only one

| File | Scope | Use when |
|------|-------|----------|
| `~/.kiro/settings/mcp.json` | All projects | OmniMem should be available everywhere (recommended) |
| `.kiro/settings/mcp.json` (project root) | Single project | Only this project needs OmniMem |

## Hooks: stopping known dead ends

An agent with OmniMem connected still has to choose to ask it, and mostly doesn't. On OmniMem's dead-end benchmark, agents with the answer sitting in the store made no memory calls at all and walked straight into a failure the project had already recorded. What worked was putting the memory in the way of the action, which is what Kiro's hooks are for. OmniMem's are two command hooks running `omnimem hook --agent kiro`:

- **The guard**, on `PreToolUse`, sees each tool call before it runs. If a shell command or a file write would put in place an approach this project abandoned, it exits with code 2, which blocks the call, and Kiro hands the model the reason: what was tried, why it failed and what worked instead. Reads are never matched, a shell command is only checked when it changes something, and the text a replacement takes out isn't read, so removing a dead end is never blocked
- **The briefing**, on `SessionStart`, prints the project's briefing, which Kiro adds to the new session's context: where the work stands and what's been tried and abandoned

Both fail open: if OmniMem's database can't be read, or anything else goes wrong, the call goes ahead.

![The Graveyard page in OmniMem's settings panel, listing one abandoned approach, kestrel-rs, with its reason](../docs/images/guides/panel-graveyard.webp)

*The **Graveyard** in the settings panel: the abandoned approaches the guard checks a call against.*

### Installing the hooks

Step 2 above is the whole of it: **Add hooks to Kiro** in the menu, or `omnimem install-hooks --kiro`, with `--project` for the IDE. Put `--db <file>` before `install-hooks` to point the hooks at another database.

The hooks are a file of their own, `omnimem.json`, so your other hooks are never touched:

```json
{
  "version": "v1",
  "hooks": [
    {
      "name": "omnimem-briefing",
      "trigger": "SessionStart",
      "action": { "type": "command", "command": "/usr/bin/omnimem hook session-start --agent kiro" },
      "timeout": 15,
      "enabled": true
    },
    {
      "name": "omnimem-guard",
      "trigger": "PreToolUse",
      "action": { "type": "command", "command": "/usr/bin/omnimem hook pre-tool-use --agent kiro" },
      "timeout": 15,
      "enabled": true
    }
  ]
}
```

The installed file also carries a `description` for each.

The guard has no matcher, so Kiro asks it about every tool call. That's on purpose: Kiro's IDE and CLI name their tools differently (`execute_bash` and `fs_write` in the CLI, `executeBash`, `fsWrite` and `strReplace` in the IDE), and OmniMem lets anything it doesn't guard straight through without opening its database, so a read costs no more than starting the program.

The hooks run OmniMem by its full path. If you move or reinstall it, install them again: the menu says **Update hooks in Kiro** when the file on disk isn't the one it would write.

### Limits

- The project is named after the folder Kiro is working in, or `OMNIMEM_PROJECT` when that's set, the same as the Claude Code hooks
- The hooks read OmniMem's database directly, so they need OmniMem on the same machine as Kiro
- Claude Code's third hook, recording what a session did when it ends, isn't installed: Kiro's transcript isn't in the form OmniMem reads
- MCP tools and Kiro's web tools aren't checked, only what it runs and writes locally
- Not available in the Flatpak, whose sandbox can't reach `~/.kiro`

## Session logs

From 7.2 OmniMem can learn from your Kiro sessions as well as from what the agent chooses to remember ([daydream](../docs/daydream.md)). It reads the conversations the Kiro CLI keeps in its `data.sqlite3`, opened read-only so nothing is written to it or beside it. Every log goes through the scrub gate before anything is stored, OmniMem keeps an index and not the conversation, and what it finds is only a suggestion until you accept it.

```bash
omnimem logs scan --client kiro ~/.local/share/amazon-q/data.sqlite3   # a dry run: what the gate would take out
omnimem logs import --client kiro        # read them
```

Two limits. That database holds only the latest conversation for each folder, since the CLI replaces it every turn. And the Kiro IDE's own chat history isn't read: it has no published format, and OmniMem doesn't guess one.

The adapter is built from the Amazon Q CLI's source, which the Kiro CLI descends from, and hasn't been checked against a real install yet. If it reads your sessions wrongly, or not at all, please open an issue.

## Coming from 6.x

Change `"type": "sse"` to `"type": "http"` and `/sse` to `/mcp`.

## If something isn't working

- **Your tools have suddenly disappeared.** Check OmniMem is running first. If it can't be reached, Kiro can fail to load every MCP server without saying anything.
- **OmniMem isn't answering.** `curl http://127.0.0.1:8765/healthz` should return `{"status": "ok"}`, and the desktop app's tray status line says whether it's running.
- **The token works in the IDE but not the CLI, or the other way round.** The IDE wants `${VAR_NAME}` and the CLI `${env:VAR_NAME}`. Edit the header for the one you're using.
- **The OAuth sign-in never completes.** Use an access token in `headers` instead (see above).
- **An option here doesn't match your Kiro.** Check the [Kiro documentation](https://kiro.dev/docs/mcp/configuration/) for the latest MCP options.
