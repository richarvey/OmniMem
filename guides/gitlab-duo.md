# Connecting OmniMem to GitLab Duo

GitLab Duo has supported MCP servers since GitLab 18.1 (as an experiment) and generally since 18.8. It works in VS Code and JetBrains IDEs through the GitLab Workflow extension, and once OmniMem is in its config, Duo's agentic chat has your memory.

## The quick way

Create or edit `~/.gitlab/duo/mcp.json`:

```json
{
  "mcpServers": {
    "omnimem": {
      "type": "http",
      "url": "http://127.0.0.1:8765/mcp",
      "approvedTools": true
    }
  }
}
```

Then ask Duo's chat to call the OmniMem health tool. That is for an OmniMem on this machine with no access token. Duo's config has nowhere to put a token, so for anything else see [the authentication catch](#the-authentication-catch).

## Before you start

- **GitLab 18.8 or later** for the generally available version
- **Premium or Ultimate** with the Duo Core add-on
- **GitLab Workflow VS Code extension v6.28.2+** (v6.35.6+ for workspace-scoped config)
- **"Allow external MCP tools"** switched on in your GitLab Duo admin settings at `/settings/gitlab_duo/configuration`
- It does **not** work with GitLab Duo self-hosted models

## Step by step

### 1. Add OmniMem to `mcp.json`

Put the entry above in `~/.gitlab/duo/mcp.json`, which covers every project. The desktop app's **Copy MCP URL** menu item gives you the address.

### 2. Decide which tools to approve

`"approvedTools": true` pre-approves every OmniMem tool so you aren't asked each session, and it survives restarts. It's your own server, so trusting it is reasonable. If you'd rather be choosy:

```json
"approvedTools": ["briefing", "recall", "remember", "health"]
```

Without `approvedTools` you're asked once per session, not once per call.

### 3. Check it works

In the GitLab Duo chat panel, ask:

> Can you call the OmniMem health tool?

You should get back the record and vector counts per namespace, whether the embedding model is loaded, and the uptime.

From there, the tools are available in Duo's agentic chat:

- "Call the OmniMem briefing tool for this project"
- "Remember this architectural decision in OmniMem"
- "Check whether we've tried this approach before"

## The authentication catch

GitLab Duo's `mcp.json` doesn't support a `headers` field for HTTP servers, so there's nowhere to put `Authorization: Bearer`. Your options:

1. **Run without a token on localhost.** OmniMem listens on `127.0.0.1` by default and happily runs without auth there. Anything listening beyond localhost refuses to start without a token or OAuth, so you can't accidentally leave it open.
2. **Put a local reverse proxy in front** that adds the header for you. See [the reverse proxy docs](../docs/reverse-proxy.md).
3. **Use an SSH tunnel** to a remote OmniMem, so it looks local to Duo.

![The MCP server card on the Configuration page of OmniMem's settings panel, with the listen address, port, access token and public URL](../docs/images/guides/panel-configuration.webp)

*OmniMem's Configuration page, set up for option 1: the listen address is `127.0.0.1` and no access token is set.*

## Global or workspace config

| File | Scope | Extension version | Use when |
|------|-------|-------------------|----------|
| `~/.gitlab/duo/mcp.json` | All projects | v6.28.2+ | OmniMem should be available everywhere (recommended) |
| `.gitlab/duo/mcp.json` (project root) | Single project | v6.35.6+ | Only this project needs OmniMem |

Workspace config wins over user config.

## Session logs

From 7.2 OmniMem can also learn from what actually happened in a session, not only from what was remembered during it ([daydream](../docs/daydream.md)). GitLab Duo's conversations live on GitLab's servers, expire after 30 days of inactivity, and can't be exported. So the agent sends the session itself, with the `submit_session_log` tool. Add this to your Duo custom rules (`.gitlab/duo/chat-rules.md`, or your user-level rules):

```
At the end of a session, or when I ask, call OmniMem's submit_session_log with
client "gitlab-duo" and the turns of this session in order: what I asked, what
you did, each tool you used with its input and whether it worked. Keep
remembering decisions with remember() as you go; this is as well, not instead.
```

OmniMem takes the secrets out of what arrives before anything is stored, keeps an index of the session and not the conversation, and treats it as the agent's own account, which counts for half of what a log read from disk does. Nothing comes of it unless the same thing turns up in more than one session, and then only as a suggestion for you to accept. It does nothing while `DAYDREAM=off`.

## Coming from 6.x

Change `"type": "sse"` to `"type": "http"` and `/sse` to `/mcp`.

## Quirks worth knowing

- **VS Code and JetBrains only**: the GitLab Web IDE doesn't support MCP servers.
- **AI Catalog MCP servers** (18.10+, experimental) are a separate, admin-managed feature.
- Check the [GitLab MCP clients documentation](https://docs.gitlab.com/user/gitlab_duo/model_context_protocol/mcp_clients/) for the latest options.

## If something isn't working

- **OmniMem isn't answering.** `curl http://127.0.0.1:8765/healthz` should return `{"status": "ok"}`, and the desktop app's tray status line says whether it's running.
- **OmniMem has an access token and Duo can't connect.** Bearer tokens can't go in Duo's config file. Use one of the three options in [the authentication catch](#the-authentication-catch).
- **Stale sign-in state from a bridge.** This only applies if you tried the `mcp-remote` bridge on the way here, as GitLab's own troubleshooting pages do. It keeps its state in `~/.mcp-auth/`, and deleting `~/.mcp-auth/mcp-remote*` resets it. The direct connection in this guide keeps nothing there.
