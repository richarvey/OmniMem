# Connecting OmniMem to Lumo Code

[Lumo Code](https://github.com/ProtonLumo/lumo-code) is Proton's new coding agent for the terminal, released on 10 December 2026. It's built on Lumo, so every request is encrypted on your machine for Lumo's servers, which keep no logs, and your sessions are saved to your Proton account with zero-access encryption.

That makes it a natural partner for OmniMem. Your agent is private, and its memory never leaves hardware you own: sovereign, secure AI with sovereign, secure memory. Lumo Code speaks MCP over Streamable HTTP, which is exactly what OmniMem serves, so on the same machine there's no OAuth, no tunnel and no bridge, just an address.

![Lumo Code's start screen](images/lumo-code/start-screen.png)

This guide is for Lumo Code in a terminal. For the Lumo desktop app, see [Lumo](lumo.md).

## Prerequisites

- **OmniMem running**, from 7.1.8 on. On a desktop the app's tray or menu bar menu has **Copy MCP URL**; on a server it's `http://127.0.0.1:8765/mcp` unless you've changed `MCP_PORT`
- **Lumo Code**, installed with Proton's one-liner (macOS and Linux shown; there's a PowerShell one for Windows in its README):

  ```bash
  curl -fsSL https://lumo.protondownload.com/code/latest/install.sh | sh
  ```

  The first `lumo` signs you in with your Proton account in the browser

## Step 1: Add OmniMem as an MCP server

The quickest way is from a terminal:

```bash
lumo mcp add omnimem http://127.0.0.1:8765/mcp
```

If OmniMem has an access token set (`MCP_AUTH_TOKEN`, or **Access token** on the Configuration page), send it as a header. Options go before the name:

```bash
lumo mcp add -H 'Authorization: Bearer ${OMNIMEM_TOKEN}' omnimem http://127.0.0.1:8765/mcp
```

Set `OMNIMEM_TOKEN` in your shell (`.zshrc`, `.bashrc`) so Lumo Code can fill it in. Or run `/mcp` inside a session, choose **Another server**, and type the token when it asks: Lumo Code keeps what you type in your keychain, not in its settings file.

Either way the server ends up in `~/.lumo/mcp.json`, which you can also write yourself:

```json
{
  "mcpServers": {
    "omnimem": {
      "url": "http://127.0.0.1:8765/mcp",
      "headers": { "Authorization": "Bearer ${OMNIMEM_TOKEN}" }
    }
  }
}
```

Leave `headers` out if OmniMem has no token. For OmniMem on another machine, use its HTTPS address in place of `127.0.0.1:8765`: the [Tailscale](omnimem-setup-linux-tailscale.md) and [Cloudflare](omnimem-setup-linux-cloudflare.md) guides get you one without opening ports, and a token is the simplest way to sign in from a terminal.

## Step 2: Check it connects

```bash
lumo mcp                 # each server and whether it connects
lumo mcp tools omnimem   # what OmniMem offers
```

OmniMem's tools show up as `mcp-omnimem__recall`, `mcp-omnimem__remember` and so on, which is also how you name them in Lumo Code's permission rules and hooks. Then start a session and ask:

> Call the OmniMem health tool to check the connection

You should get back the record and vector counts per namespace, whether the embedding model is loaded, and the uptime.

## What asks first

In its default ask mode, Lumo Code asks before calling a tool, unless the server is one you added yourself and the tool says it only reads. OmniMem marks its tools, so `recall`, `get_project_context`, `warn_if_abandoned`, `find_skills`, `health` and the other read-only ones run without stopping you, and anything that writes, such as `remember`, `record_experience` or `forget`, asks. So does `briefing`, since its housekeeping can archive duplicates; the hook below hands you the briefing without it.

![Lumo Code asking before it acts](images/lumo-code/approval.png)

If you'd rather `remember` didn't ask every time, an allow rule such as `mcp-omnimem__remember` in Lumo Code's [permissions](https://github.com/ProtonLumo/lumo-code/blob/main/docs/kb/permissions.md) does it. I'd keep `forget` and `delete_project` asking.

## Tools when they're needed

Every tool is described in every request. OmniMem has 50 of them, close to 10,000 tokens of descriptions, and when all your servers' tools together would take more than a tenth of the model's context, Lumo Code holds them back: the model sees their names and loads OmniMem's when a task needs it. That works, but it means the agent has to think of OmniMem before it can use it. Two settings in `~/.lumo/mcp.json` change that:

```json
{
  "mcpServers": {
    "omnimem": {
      "url": "http://127.0.0.1:8765/mcp",
      "defer": false,
      "tools": ["briefing", "recall*", "remember", "record_experience", "log_abandoned", "warn_if_abandoned", "get_project_context", "update_project_state", "find_skills", "get_skill", "health"]
    }
  }
}
```

`"defer": false` offers OmniMem's tools from the first message, and `"tools"` keeps the list to the ones an agent uses day to day, which saves most of the context.

## Hooks: a briefing at the start of every session

An agent with OmniMem connected still has to choose to ask it, and mostly doesn't. On OmniMem's dead-end benchmark, agents with the answer sitting in the store made no memory calls at all and walked straight into a failure the project had already recorded. So the most useful thing to add is a hook that hands every new session the project's briefing before you've typed a word: where the work stands, and what's been tried and abandoned.

Lumo Code's `session_start` hooks add whatever a command prints to the session's context, and `omnimem hook session-start --agent kiro` prints the briefing as plain text, which is just what it wants. Put this in `~/.lumo/hooks.json` for every project:

```json
{
  "hooks": [
    {
      "event": "session_start",
      "command": "/usr/bin/omnimem hook session-start --agent kiro",
      "timeout_ms": 15000
    }
  ]
}
```

Use the full path to `omnimem` (`which omnimem` tells you): on macOS that's usually `/Applications/OmniMem.app/Contents/MacOS/omnimem`. If your database isn't the default one, put `--db <file>` before `hook`. `/reload` picks the hook up in a session that's already running.

The project is named after the folder you started `lumo` in, or `OMNIMEM_PROJECT` when that's set, the same as the Claude Code hooks. The hook reads OmniMem's database directly, so it needs OmniMem on the same machine, and it fails open: if anything goes wrong it prints nothing and the session starts as normal.

### Not there yet

Claude Code, Codex, Kiro and Mistral Vibe also get OmniMem's dead-end guard, a hook that stops a tool call which would put back an approach the project already abandoned. Lumo Code's `pre_tool` hooks could carry it, but they describe a call in Lumo Code's own terms (`bash__run`, `filesystem__fs_write`), which OmniMem doesn't read yet. Until it does, `recall` and `warn_if_abandoned` still warn about dead ends whenever the agent asks.

## Session logs

From 7.2 OmniMem can learn from what happened in a session, not only from what was remembered during it ([daydream](../docs/daydream.md)). It doesn't read Lumo Code's sessions yet: they're saved to your Proton account with zero-access encryption, so there's nothing on disk for it to read, and `submit_session_log` doesn't take Lumo Code as a client yet. Until it does, `remember` and `record_experience` are how a session's lessons get into OmniMem.

## Why the two fit

- **Lumo Code** encrypts every request on your machine for Lumo's servers, keeps no logs there, and with `/privacy on` swaps emails, keys and other personal data for placeholders before a request leaves your computer
- **OmniMem** keeps your agents' memory in one SQLite file on your own machine, embeds it locally with no API calls, and records where every memory came from

What OmniMem hands back does go into the conversation, so it travels to Lumo encrypted like the rest of your prompt. Nothing else leaves your machine.

## Troubleshooting

| Problem | Fix |
|---------|-----|
| `lumo mcp` says OmniMem doesn't connect | `curl http://127.0.0.1:8765/healthz` should return `{"status": "ok"}`. If it doesn't, OmniMem isn't running, or is on another port |
| A `401` in OmniMem's log | OmniMem has a token and Lumo Code isn't sending it: check `OMNIMEM_TOKEN` is set in the shell you started `lumo` from |
| The server is skipped with a warning about a variable | `${OMNIMEM_TOKEN}` isn't set and has no fallback, so Lumo Code leaves the server out |
| No briefing at the start of a session | Run the hook's command yourself in the project folder, with `echo '{}' \|` in front: it prints the briefing, or nothing when the project has nothing worth saying yet |
| The local server's log | Lumo Code writes what servers print to `~/.lumo/mcp/logs/omnimem.log` |

Lumo Code's own documentation is in its repository: [MCP](https://github.com/ProtonLumo/lumo-code/blob/main/docs/kb/mcp.md), [hooks](https://github.com/ProtonLumo/lumo-code/blob/main/docs/kb/hooks-and-extensions.md) and [permissions](https://github.com/ProtonLumo/lumo-code/blob/main/docs/kb/permissions.md).

The screenshots are from [Lumo Code's repository](https://github.com/ProtonLumo/lumo-code), by Proton AG, under the GPL-3.0.
