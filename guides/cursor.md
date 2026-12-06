# Connecting OmniMem to Cursor

Cursor is the AI code editor built on VS Code. It supports Streamable HTTP MCP servers, so it connects straight to OmniMem's `/mcp` endpoint and its agent gets your memory in every project.

## The quick way

Create or edit `~/.cursor/mcp.json`:

```json
{
  "mcpServers": {
    "omnimem": {
      "url": "http://127.0.0.1:8765/mcp"
    }
  }
}
```

Restart Cursor, switch the chat panel to **Agent mode**, and ask it to call the OmniMem health tool. The rest of this page is the detail.

## What you get

| | What it does | How |
|---|---|---|
| Memory | OmniMem's tools in Cursor's agent | The MCP connection in `mcp.json` |
| Daydream | Learns from your Cursor sessions, and suggests what it found for you to accept | A `stop` hook, or `omnimem logs import --client cursor` |

## Step by step

### 1. Add OmniMem to `mcp.json`

Put the entry above in `~/.cursor/mcp.json`, which covers every project. Using the desktop app? **Copy MCP URL** in the tray or menu bar menu gives you the address.

### 2. Restart Cursor and check it's listed

1. Restart Cursor or reload the window
2. Open **Settings** (Cmd/Ctrl + ,) and search for **MCP**
3. Check `omnimem` is listed and enabled

### 3. Switch to Agent mode

MCP tools only show up in Cursor's **Agent mode**, not plain chat. Switch the chat panel to Agent mode.

Cursor asks before each MCP tool call by default. There's a separate setting to auto-run MCP tools if the prompts drive you round the bend.

### 4. Check it works

In Agent chat, ask:

> Can you call the OmniMem health tool?

You should get back the record and vector counts per namespace, whether the embedding model is loaded, and the uptime.

From there, ask for what you want:

- "Call the OmniMem briefing tool for this project"
- "Remember that we decided to use SQLite for the store"
- "Check whether we've tried this approach before"

## An access token

If OmniMem has an access token set (`MCP_AUTH_TOKEN`, or **Access token** on the Configuration page), send it as a header:

```json
{
  "mcpServers": {
    "omnimem": {
      "url": "http://127.0.0.1:8765/mcp",
      "headers": {
        "Authorization": "Bearer your-token-here"
      }
    }
  }
}
```

Or keep the token out of the file with environment variable interpolation:

```json
{
  "mcpServers": {
    "omnimem": {
      "url": "http://127.0.0.1:8765/mcp",
      "headers": {
        "Authorization": "Bearer ${env:OMNIMEM_TOKEN}"
      }
    }
  }
}
```

Cursor uses `${env:VAR_NAME}`, not `${VAR_NAME}`.

## Global or project config

| File | Scope | Use when |
|------|-------|----------|
| `~/.cursor/mcp.json` | All projects | OmniMem should be available everywhere (recommended) |
| `.cursor/mcp.json` (project root) | Single project | Only this project needs OmniMem |

Project config wins when the same server name is in both. Some Cursor versions have had a bug where the global file is silently ignored, so if the tools don't appear, try the project file.

## OmniMem on another machine

See [remote access](../docs/remote-access.md).

## Session logs

From 7.2 OmniMem can learn from your Cursor sessions as well as from what the agent chooses to remember ([daydream](../docs/daydream.md)). Cursor tells it when the agent stops, through a hook:

```bash
omnimem install-hooks --cursor             # ~/.cursor/hooks.json, for every project
omnimem install-hooks --cursor --project   # .cursor/hooks.json here, for this one
```

That adds one `stop` hook and leaves any others in the file alone. With `--dry-run` it shows you first, and writes nothing:

```
$ omnimem install-hooks --cursor --dry-run
/home/alex/.cursor/hooks.json
  would add    stop          /usr/bin/omnimem hook session-end --agent cursor
Nothing written (--dry-run).
```

The hook hands the session's transcript to OmniMem only when you've set `DAYDREAM=hooks`, and only when Cursor's own transcripts are switched on. Every log goes through the scrub gate before anything is stored.

Without the hook, read them when you like: `omnimem logs import --client cursor` reads the transcripts under `~/.cursor/projects`.

![The Sources tab of the Daydream page in OmniMem's settings panel, with a card for each client and a Read now button on those with files to read](../docs/images/guides/panel-daydream-sources.webp)

*The **Daydream** page's **Sources** tab. Cursor's card says where its transcripts are, with **Read now** on it.*

Two things to know about the transcripts. Cursor's transcript holds what the agent was asked to run but not what came back, so without the store described below OmniMem sees a command repeated but not that it failed. And Cursor doesn't publish the transcript's format: the adapter is built from what its users and staff have reported, so it is the least certain of them all and hasn't been checked against a real install. If it reads your sessions wrongly, or not at all, please open an issue.

### Cursor's own chat store, if you want what the transcripts leave out

What came back from a command (its output, its exit code, whether it failed) is in Cursor's own store, `state.vscdb` in its `User/globalStorage` folder. OmniMem leaves that file alone unless you ask:

```bash
DAYDREAM_CURSOR_STORE=on
```

With it on, `omnimem logs import --client cursor` (and **Read now**, and **Daydream now**) read the store as well. A conversation that is in both is recorded once, from the store.

Why it is off by default, and what OmniMem does about each reason:

- **Cursor has the file open and is writing to it all day.** OmniMem only ever reads it, and never in a way that can make Cursor wait. In WAL mode, which current Cursor uses, a reader can't block a writer and OmniMem reads through the log Cursor already has. In the older journal mode a reader's lock can fail one of Cursor's writes, so there OmniMem takes no lock at all, and doesn't open the file while a write is under way: it says the store is busy and reads it next time. It never creates a file beside Cursor's.
- **The file is large.** Tens of gigabytes is not unusual. OmniMem reads by key and takes the 400 most recently changed conversations in a pass, so the cost is those conversations and not the file.
- **It holds more than conversations**: Cursor's sign-in, whole files, everything sent to the model. OmniMem reads the conversation rows only, and of a message only who said it, the words, the tool, what it was asked and, for a terminal command, what it printed. A file that was read or edited is known by its path, never its contents. Everything goes through the scrub gate as usual.
- **Cursor doesn't publish the layout, and changes it.** The reader is built from the source of some thirty open-source tools that read this file on real installs, most updated in the last two months, and uses only what several agree on. It hasn't been checked against a real install. A conversation in a layout none of them describes is skipped, and if every conversation is, OmniMem reads none and says so. Expect that after a Cursor update, until OmniMem catches up.

The Flatpak can't see this file, on purpose: it holds Cursor's sign-in. To use it there, grant it yourself with `flatpak override --user --filesystem=xdg-config/Cursor/User/globalStorage:ro com.squarecows.OmniMem`.

## Coming from 6.x

Change `/sse` to `/mcp` in the URL.

## If something isn't working

- **Some of OmniMem's tools never reach the model.** Cursor has capped how many MCP tools it sends to the model (40 across all servers in the versions I've used). OmniMem has 50, so some won't reach the model even on its own. Switch off the ones you don't use in Cursor's MCP settings and keep `briefing`, `recall`, `remember`, `record_experience`, `log_abandoned` and `warn_if_abandoned`.
- **No tools in chat.** MCP tools are in Agent mode only, not standard chat.
- **"No tools available" while the server shows as connected.** Restart Cursor.
- **The tools don't appear at all.** Try the project file, `.cursor/mcp.json`, in case your Cursor is one that ignores the global one.
- **OmniMem isn't answering.** `curl http://127.0.0.1:8765/healthz` should return `{"status": "ok"}`. The desktop app's tray status line tells you the same thing.
- **You're on Remote-SSH.** MCP doesn't behave well over Remote-SSH, because the server config lives on one side and your files on the other.
- **You're using the CLI.** `cursor-agent` has had MCP transport bugs. The GUI agent is more reliable.
