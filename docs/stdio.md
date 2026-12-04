# OmniMem over stdio

OmniMem normally listens on a port and your agents connect to it. Some clients don't connect to anything: they start an MCP server themselves, as a process of their own, and talk to it over standard input and output. From 7.2 OmniMem does that too:

```bash
omnimem stdio
```

It serves the same 50 tools, from the same store, with the same instructions as `omnimem serve`. Nothing listens on the network, so there is no port, no token and no OAuth to set up. This page is for anyone whose client wants a command to run instead of a URL.

## When to use it

- **A client that only starts local servers.** Claude Desktop is the usual one. Until now it needed `mcp-remote` and Node.js as a bridge to OmniMem's URL.
- **A catalogue or host that runs servers in a container** and expects stdio, such as Glama or Docker's MCP Toolkit.
- **A quick try**, with nothing left running afterwards.

If your client can connect to a URL (Claude Code, Cursor, Codex, OpenCode and most others), use the URL. One long-running OmniMem with a settings panel is the better arrangement, and it is what the desktop app gives you.

## Setting a client up

Most clients take the same three lines. For Claude Desktop, in `claude_desktop_config.json`:

```json
{
  "mcpServers": {
    "omnimem": {
      "command": "omnimem",
      "args": ["stdio"]
    }
  }
}
```

Give the full path to `omnimem` if the client doesn't have your shell's `PATH`, which an app started from the Dock or the Start menu usually doesn't. On macOS with the desktop app installed that is `/Applications/OmniMem.app/Contents/MacOS/omnimem`.

### A different store

Without being told otherwise it uses the store every other command uses: the server package's on a server, otherwise the desktop app's. To use another, add `"--db", "/path/to/omnimem.db"` to `args`, or set `OMNIMEM_DB` in the entry's `env`.

### With the Docker image

```json
{
  "mcpServers": {
    "omnimem": {
      "command": "docker",
      "args": ["run", "-i", "--rm", "-v", "omnimem-data:/data", "richarvey/omnimem:7.2.0", "stdio"]
    }
  }
}
```

The `-i` matters: without it the container has no standard input and the session ends at once. The volume is what keeps your memories between runs.

### Before the first start

The first start downloads the embedding model (about 90 MB), and a client may give up waiting. Run this once beforehand and it's there:

```bash
omnimem embed hello
```

## What it does and doesn't run

A stdio process lives exactly as long as the client that started it, and there can be several at once, one for each client, beside each other and beside the desktop app or a server on the same store. So it runs only what belongs to a session:

| | `omnimem stdio` | `omnimem serve` and the desktop app |
|---|---|---|
| The 50 MCP tools | Yes | Yes |
| Enrichment (fact extraction, queued session logs) | Yes, while no other OmniMem is doing it | Yes |
| The settings panel at `/admin` | No | Yes |
| RSS feeds on a schedule | No | Yes |
| The update check | No | Yes |
| HTTPS, the tunnel, OmniMem Cloud | No | Yes |

Enrichment needs a word. Only one OmniMem works through a store's queue at a time, whichever got there first, and when that one stops the next takes over within a few seconds. So a memory you store over stdio is still enriched when stdio is all you run, and never enriched twice when it isn't.

If you want feeds without a server, `omnimem rss` runs one cycle whenever you call it.

## Settings

It reads the same settings file as every other command (`OMNIMEM_ENV_FILE`, then `/etc/omnimem/omnimem.env`, then `omnimem.env` in the desktop app's data folder), and the environment wins over the file. The `MCP_*` settings for the listener do nothing here. The [configuration reference](configuration.md) lists the rest.

One difference from the desktop app: secrets the app keeps in your keychain, `ANTHROPIC_API_KEY` among them, aren't read by a stdio process. Put the key in the client's `env` for the entry if you want fact extraction from sessions started that way.

## The human gate still holds

A skill write, and settling a contradiction, wait for a person here exactly as they do over HTTP. If your client can show a question (MCP elicitation), it asks you. If it can't, the agent is told `awaiting_approval` and the proposal waits.

There is no settings panel in a stdio process, so to accept a waiting proposal do one of these:

- Run the desktop app or `omnimem serve` on the same store and use its panel.
- Use `omnimem contradictions accept` for a contradiction.

Confirming and rejecting memories stays where it was: the panel and `omnimem trust`, never a tool.

## Things to know

- **Standard output belongs to the protocol.** OmniMem logs to standard error, and only warnings and errors in this mode, since clients tend to show whatever arrives there as a fault. `OMNIMEM_LOG=info` gives you the full log when you need it.
- **No authentication is not a hole.** Anyone who can start the process can already read the database file. If that isn't true of your machine, the file's permissions are the thing to fix.
- **Hooks are separate.** `omnimem install-hooks` works the same whichever way the client reaches the tools.
