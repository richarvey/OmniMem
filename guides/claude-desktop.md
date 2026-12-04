# Connecting OmniMem to Claude Desktop

Claude Desktop is Anthropic's desktop app for macOS and Windows. It talks to local MCP servers over stdio, so a server on a URL like OmniMem needs a small bridge, `mcp-remote`, to translate between the two. It's one line of config, honestly.

(Not to be confused with the OmniMem desktop app, which is the thing running your memory server. You can happily run both.)

## The quick way

Running the OmniMem desktop app? Click its tray or menu bar icon and choose **Add to Claude Desktop**, then restart Claude Desktop. The bridge needs Node.js and npm, so have those installed.

The item adds the `mcp-remote` entry shown in step 4 to your config, keeping a copy of the file as it was (`claude_desktop_config.json.omnimem-backup`). It checks first, so OmniMem is never added twice, and if your config already has an `omnimem` server pointing somewhere else (a 6.x install) the item offers to switch that entry here instead.

No tray, or you'd rather do it by hand? The steps are below.

## Step by step

### 1. Check what you need

- **OmniMem running**: the desktop app, or `omnimem serve` on a server
- **Claude Desktop** installed ([download](https://claude.ai/download))
- **Node.js and npm** installed, for `mcp-remote`

Install `mcp-remote` globally, or let `npx` fetch it on first run:

```bash
npm install -g mcp-remote
```

### 2. Find Claude Desktop's config file

Claude Desktop keeps its MCP servers in `claude_desktop_config.json`:

| OS | Path |
|----|------|
| macOS | `~/Library/Application Support/Claude/claude_desktop_config.json` |
| Windows | `%APPDATA%\Claude\claude_desktop_config.json` |

On macOS you can open it from a terminal:

```bash
open ~/Library/Application\ Support/Claude/claude_desktop_config.json
```

On Windows, press Win+R and paste:

```
%APPDATA%\Claude\claude_desktop_config.json
```

If the file doesn't exist yet, create it containing `{}` and restart Claude Desktop.

### 3. Grab the MCP URL

In the OmniMem desktop app, click the tray or menu bar icon and choose **Copy MCP URL**. On a local install it's `http://127.0.0.1:8765/mcp`.

### 4. Add OmniMem to the config

```json
{
  "mcpServers": {
    "omnimem": {
      "command": "npx",
      "args": [
        "-y",
        "mcp-remote",
        "http://127.0.0.1:8765/mcp"
      ]
    }
  }
}
```

### 5. Restart Claude Desktop

OmniMem should show up as a connected server.

### 6. Check it works

Start a new conversation and ask:

> Can you call the OmniMem health tool?

You should get back the record and vector counts per namespace, whether the embedding model is loaded, and how long the server has been up.

## An access token

If you've set an access token (`MCP_AUTH_TOKEN`, or **Access token** on the OmniMem Configuration page), give it to the bridge as a header:

```json
{
  "mcpServers": {
    "omnimem": {
      "command": "npx",
      "args": [
        "-y",
        "mcp-remote",
        "http://127.0.0.1:8765/mcp",
        "--header",
        "Authorization: Bearer your-token-here"
      ]
    }
  }
}
```

![The MCP server card on the Configuration page of OmniMem's settings panel, with the listen address, port, access token and public URL](../docs/images/guides/panel-configuration.webp)

*The Configuration page's MCP server card. **Access token** is the one the `Bearer` header has to match.*

## Without the bridge, from 7.2

OmniMem 7.2 can talk to Claude Desktop directly: `omnimem stdio` is an MCP server on standard input and output, which is what Claude Desktop starts. No Node.js and no `mcp-remote`:

```json
{
  "mcpServers": {
    "omnimem": {
      "command": "/Applications/OmniMem.app/Contents/MacOS/omnimem",
      "args": ["stdio"]
    }
  }
}
```

That path is the macOS app's. On Windows and Linux give the full path to `omnimem` there. It uses the same store as the desktop app and can run beside it. [OmniMem over stdio](../docs/stdio.md) has what it runs and what it leaves to the app.

The tray's **Add to Claude Desktop** still writes the `mcp-remote` entry, which also works for an OmniMem on another machine. Stdio only reaches a store on this one.

## OmniMem on another machine

Point the bridge at that URL:

```json
{
  "mcpServers": {
    "omnimem": {
      "command": "npx",
      "args": [
        "-y",
        "mcp-remote",
        "https://omnimem.yourdomain.com/mcp",
        "--header",
        "Authorization: Bearer your-token-here"
      ]
    }
  }
}
```

See [remote access](../docs/remote-access.md) for reverse proxies, tunnels and OAuth.

## Session logs

From 7.2 OmniMem can also learn from what actually happened in a session, not only from what was remembered during it ([daydream](../docs/daydream.md)). Claude Desktop keeps no transcript on your machine that OmniMem can rely on. (Claude Code sessions started from the desktop app are different: they land with Claude Code's other transcripts and are read from there.) So the agent sends the session itself, with the `submit_session_log` tool. Add this to your profile preferences, or a project's instructions:

```
At the end of a session, or when I ask, call OmniMem's submit_session_log with
client "claude-desktop" and the turns of this session in order: what I asked, what
you did, each tool you used with its input and whether it worked. Keep
remembering decisions with remember() as you go; this is as well, not instead.
```

OmniMem takes the secrets out of what arrives before anything is stored, keeps an index of the session and not the conversation, and treats it as the agent's own account, which counts for half of what a log read from disk does. Nothing comes of it unless the same thing turns up in more than one session, and then only as a suggestion for you to accept. It does nothing while `DAYDREAM=off`.

## Why Claude Desktop needs mcp-remote

Claude Desktop launches MCP servers as local processes and talks to them over standard input and output. It doesn't connect to an HTTP endpoint itself. `mcp-remote` sits in the middle: Claude Desktop starts it as a stdio process and it forwards everything to OmniMem over HTTP.

Claude Code doesn't have this problem, it connects to `/mcp` directly.

## Coming from 6.x

6.x served SSE at `/sse` and needed `--allow-http`. Neither applies any more: change the URL to `/mcp` and drop the flag.

## If something isn't working

- **"Server disconnected", or no tools appearing.** Check OmniMem is actually running. The tray icon's status line says so on the desktop app. On a server, `systemctl status omnimem` or `curl http://127.0.0.1:8765/healthz` (which should answer `{"status": "ok"}`).
- **The config says `"type": "http"` and nothing loads.** Claude Desktop's config file doesn't take `"type": "http"`. Use `mcp-remote` as above. That format is for Claude Code.
- **Auth errors.** The token after `Bearer` has to match OmniMem's access token exactly. On the desktop app the token lives in your OS keychain and isn't shown again once saved, so if you've lost it, set a new one on the Configuration page and restart OmniMem.
- **`mcp-remote` not found.** Run `npm install -g mcp-remote`, or keep using `npx`, which downloads it on first run.
