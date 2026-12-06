# Connecting OmniMem to GitHub Copilot

GitHub Copilot in VS Code has supported MCP servers natively since VS Code 1.99. It speaks Streamable HTTP with custom headers, which is all OmniMem needs to give Copilot's agent your memory.

## The quick way

Create or edit `.vscode/mcp.json` in your project root:

```json
{
  "servers": {
    "omnimem": {
      "type": "http",
      "url": "http://127.0.0.1:8765/mcp"
    }
  }
}
```

Approve the server when VS Code asks, pick **Agent** in Copilot Chat's mode dropdown, and ask it to call the OmniMem health tool. The rest of this page is the detail.

## Before you start

- **VS Code 1.99 or later**
- **Copilot Free, Pro or Pro+**: MCP works out of the box
- **Copilot Business or Enterprise**: your organisation admin has to enable the "MCP servers in Copilot" policy

## Step by step

### 1. Add OmniMem to `mcp.json`

Put the entry above in `.vscode/mcp.json`. Copilot uses `"servers"` as the top-level key, not `"mcpServers"`. It's the one thing people miss.

If you're running the desktop app, **Copy MCP URL** in the tray or menu bar menu gives you the address.

### 2. Trust the server

VS Code asks you to trust a new MCP server the first time it starts it. Approve it.

### 3. Switch to Agent mode

MCP tools are only available in Copilot's **Agent mode**, not Ask or Chat:

1. Open Copilot Chat (Ctrl/Cmd + Shift + I)
2. Pick **Agent** from the mode dropdown
3. The OmniMem tools are there

In Agent mode Copilot can call OmniMem on its own as part of a multi-step task.

### 4. Check it works

Ask in Agent mode:

> Can you call the OmniMem health tool?

You should get back the record and vector counts per namespace, whether the embedding model is loaded, and the uptime.

From there, ask for what you want:

- "Call the OmniMem briefing tool for this project"
- "Remember this architectural decision in OmniMem"
- "Check OmniMem for anything we've already solved here"

## An access token

If OmniMem has an access token set (`MCP_AUTH_TOKEN`, or **Access token** on the Configuration page), use an input variable so VS Code prompts for it and stores it securely:

```json
{
  "servers": {
    "omnimem": {
      "type": "http",
      "url": "http://127.0.0.1:8765/mcp",
      "headers": {
        "Authorization": "Bearer ${input:omnimem_token}"
      }
    }
  },
  "inputs": [
    {
      "type": "promptString",
      "id": "omnimem_token",
      "description": "OmniMem access token",
      "password": true
    }
  ]
}
```

VS Code asks once and remembers. You can also reference an environment variable directly with `${env:OMNIMEM_TOKEN}`.

## Workspace or every project

| Scope | How to get there | Use when |
|-------|---------------|----------|
| Workspace | `.vscode/mcp.json` in the project root | Share the config with your team through version control |
| User (global) | Command palette: `MCP: Open User Configuration` | OmniMem should be available in every project |

Don't configure the same server in both, it causes conflicts.

## OmniMem on another machine

See [remote access](../docs/remote-access.md).

## Session logs

From 7.2 OmniMem can learn from your Copilot Chat sessions as well as from what the agent chooses to remember ([daydream](../docs/daydream.md)). It reads the chat sessions VS Code keeps under its `User/workspaceStorage` folder, for the stable and Insiders builds, and names each session's project from the workspace it belongs to. Every log goes through the scrub gate before anything is stored, OmniMem keeps an index and not the conversation, and what it finds is only a suggestion until you accept it.

```bash
omnimem logs scan --client copilot ~/.config/Code/User/workspaceStorage   # a dry run: what the gate would take out
omnimem logs import --client copilot        # read them
```

`omnimem logs sources` says where it looks on your machine. This is a Linux machine where VS Code has kept nothing yet:

```
$ omnimem logs sources
…
copilot          GitHub Copilot     0 sessions recorded
    /home/alex/.config/Code/User/workspaceStorage  (not there)
    /home/alex/.config/Code/User/globalStorage/emptyWindowChatSessions  (not there)
    /home/alex/.config/Code - Insiders/User/workspaceStorage  (not there)
    /home/alex/.config/Code - Insiders/User/globalStorage/emptyWindowChatSessions  (not there)
…
```

You can also upload the file from **Chat: Export Chat...** on the **Upload** tab of the settings panel's **Daydream** page.

The adapter is built from VS Code's own source and hasn't been checked against a real install yet, so if it reads your sessions wrongly, or not at all, please open an issue.

## Coming from 6.x

Change `"type": "sse"` to `"type": "http"` and `/sse` to `/mcp`.

## Quirks worth knowing

- **The 128-tool cap**: VS Code allows 128 tools across all active MCP servers per request. OmniMem's 50 fit comfortably, but it adds up if you've got a lot of servers. Use the "Configure Tools" icon in the chat panel to switch individual tools off.
- **No MCP resources**: Copilot only supports tools. That doesn't matter here, OmniMem only exposes tools.
- **Server naming**: keep server names in `mcp.json` free of whitespace and special characters.
- **Claude Desktop discovery**: VS Code can pick up MCP servers from Claude Desktop. Turn it on with `"chat.mcp.discovery.enabled": true` in VS Code settings.

## If something isn't working

- **No OmniMem tools in chat.** MCP tools don't work in Chat or Ask mode. Switch to Agent mode.
- **OmniMem isn't answering.** `curl http://127.0.0.1:8765/healthz` should return `{"status": "ok"}`, and the desktop app's tray status line says whether it's running.
