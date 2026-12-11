# Connecting OmniMem to Lumo

Lumo is Proton's privacy-first AI assistant, and its desktop app can use remote MCP servers. That makes it a good match for OmniMem: a private assistant with a memory that lives on your own hardware, the same store your other agents use.

I've connected it over HTTPS with OAuth 2.1, so that's what this guide covers. There's one catch, and it's one you could miss: the server URL needs a trailing slash, `/mcp/` rather than `/mcp`.

> **The easy way to that address is OmniMem Cloud.** [Enrol your OmniMem](omnimem-cloud.md) and switch a tunnel on in the dashboard, and within a minute it answers at an address such as `https://brave-otter-t.omnimem.cloud`, wherever it runs, a laptop included. Switch OAuth on with `OAUTH_BASE_URL` left empty and it takes that address by itself, so the steps below work the same with it in place of the example address. It's €7, £6 or $8 a month.
>
> If you'd rather use systems of your own, [Tailscale Funnel](omnimem-setup-linux-tailscale.md) or [a Cloudflare Tunnel on your own domain](omnimem-setup-linux-cloudflare.md) gets you the address, and the rest of this guide is the self-hosted way.

## The quick way

With OmniMem already on an HTTPS address:

1. Switch on OmniMem's OAuth (`OAUTH_ENABLED`, `OAUTH_BASE_URL`, `OAUTH_ADMIN_USER`, `OAUTH_ADMIN_PASSWORD`) and restart it
2. In the Lumo desktop app's settings, add an MCP server with the URL `https://mcp.example.com/mcp/`, trailing slash included
3. Sign in on OmniMem's login page when Lumo opens it

The rest of this page takes those one at a time.

## Before you start

- **The Lumo desktop app.** The MCP settings are in the desktop app
- **OmniMem on an HTTPS address**, with OAuth switched on. If it's on a server at home, [Tailscale Funnel](omnimem-setup-linux-tailscale.md) or a [Cloudflare Tunnel](omnimem-setup-linux-cloudflare.md) gets you one without opening ports. On AWS or Google Cloud, the setup guides add HTTPS with Caddy

## Step by step

### 1. Switch on OAuth in OmniMem

On a server, in `/etc/omnimem/omnimem.env` (or as environment variables for the Docker image):

```bash
OAUTH_ENABLED=true
OAUTH_BASE_URL=https://mcp.example.com
OAUTH_ADMIN_USER=admin
OAUTH_ADMIN_PASSWORD=a-strong-password-here
```

On the desktop app, the same settings are on the Configuration page, in the **OAuth** section.

| Setting | What it's for |
|---------|---------------|
| `OAUTH_ENABLED` | Turns OmniMem's OAuth server on |
| `OAUTH_BASE_URL` | The https address Lumo reaches OmniMem at, with no path. It has to be exactly right, since Lumo follows the addresses OmniMem gives back |
| `OAUTH_ADMIN_USER`, `OAUTH_ADMIN_PASSWORD` | The account the login page asks for |

Restart OmniMem to pick it up:

```bash
sudo systemctl restart omnimem
```

### 2. Check it from outside

From another machine:

```bash
curl https://mcp.example.com/.well-known/oauth-authorization-server
curl -i -X POST https://mcp.example.com/mcp/
```

The first should give JSON naming `authorization_endpoint`, `token_endpoint` and `registration_endpoint` on your address. The second should be a `401` with a `WWW-Authenticate` header, which is OmniMem asking for a sign-in.

### 3. Add OmniMem to Lumo

1. Open the Lumo desktop app and go to its settings, where MCP servers are added
2. Add a new server and give it a name, such as `omnimem`
3. For the URL, enter your address with `/mcp/` on the end, trailing slash included:

   ```
   https://mcp.example.com/mcp/
   ```

4. Save it, and Lumo goes off to sign in

Lumo works out from the server that it uses OAuth 2.1 with dynamic client registration, so there's no client ID or secret to copy anywhere. It registers itself and opens OmniMem's login page.

### 4. Sign in

1. Enter the username and password from step 1
2. Click **Sign in**
3. You're sent back to Lumo with OmniMem connected

Access tokens last an hour and Lumo refreshes them itself. After 30 days (`OAUTH_REFRESH_MAX_DAYS`, at most 90) you sign in again.

### 5. Check it works

Ask Lumo something that needs your memory:

> What do you remember about this project?

It'll call `recall` or `briefing`.

## Using it day to day

Claude Code is set up to call `briefing` at the start of every session. Lumo won't unless you ask, so a line like "check OmniMem first" helps.

If Lumo asks before it calls a tool, the read-only ones are safe to allow: `recall`, `recall_index`, `recall_detail`, `briefing`, `get_project_context`, `list_projects`, `warn_if_abandoned`, `find_skills`, `get_skill`, `explain_memory`, `health` and `version`. Keep anything that writes or deletes, such as `remember`, `forget`, `archive` and `delete_project`, on approval.

## Session logs

From 7.2 OmniMem can also learn from what actually happened in a session, not only from what was remembered during it ([daydream](../docs/daydream.md)). Lumo's conversations are encrypted on Proton's servers and there is no export, which is the point of Lumo. Sending a session this way keeps to that: only what the agent chooses to send ever leaves, and it goes to your own OmniMem. So the agent sends the session itself, with the `submit_session_log` tool. Add this to your Lumo personalisation instructions:

```
At the end of a session, or when I ask, call OmniMem's submit_session_log with
client "lumo" and the turns of this session in order: what I asked, what
you did, each tool you used with its input and whether it worked. Keep
remembering decisions with remember() as you go; this is as well, not instead.
```

![The Sources tab of the Daydream page in OmniMem's settings panel, where clients with no files to read each open to the lines to give their agent](../docs/images/guides/panel-daydream-sources.webp)

*On the **Daydream** page's **Sources** tab, a client with no files to read opens to the lines to give its agent, under **What to tell the agent**.*

OmniMem takes the secrets out of what arrives before anything is stored, keeps an index of the session and not the conversation, and treats it as the agent's own account, which counts for half of what a log read from disk does. Nothing comes of it unless the same thing turns up in more than one session, and then only as a suggestion for you to accept. It does nothing while `DAYDREAM=off`.

## If something isn't working

Watch OmniMem's log while you add the server. It logs every OAuth request, so you can see how far Lumo got:

```bash
journalctl -u omnimem -f
```

- **Lumo won't connect, though the URL looks right.** Check it ends in `/mcp/`, with the trailing slash. Without it Lumo doesn't connect.
- **No requests reach OmniMem at all.** Lumo can't reach the address: check the tunnel or proxy, and the `curl` from step 2.
- **The sign-in fails, or Lumo is sent to an address that doesn't exist.** `OAUTH_BASE_URL` doesn't match the address you gave Lumo. It's the same host, without `/mcp/`.
- **`403 Forbidden Origin` in the log.** Add the origin the log line names to `MCP_ALLOWED_ORIGINS` and restart.
- **"Invalid or expired session" on the login page.** The sign-in took longer than five minutes. Add the server again.
- **"Too many failed attempts" on the login page.** The rate limit tripped. Wait out the window (15 minutes by default).
