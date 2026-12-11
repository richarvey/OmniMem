# Connecting OmniMem to Mistral

Mistral's chat (Le Chat, which Mistral's newer docs call Work) can use remote MCP servers as custom connectors, and it signs in to them with OAuth 2.1. So your OmniMem memories can be used in Mistral too, the same store that Claude Code and claude.ai use.

Like claude.ai, Mistral connects from its own servers and from its own web page, not from your laptop. OmniMem needs a public HTTPS address, OAuth switched on, and Mistral's origin allowed.

> **The easy way to that address is OmniMem Cloud.** [Enrol your OmniMem](omnimem-cloud.md) and switch a tunnel on in the dashboard, and within a minute it answers at an address such as `https://brave-otter-t.omnimem.cloud`, wherever it runs, a laptop included. Switch OAuth on with `OAUTH_BASE_URL` left empty and it takes that address by itself, so the steps below work the same with it in place of the example address. It's €7, £6 or $8 a month.
>
> If you'd rather use systems of your own, [a Cloudflare Tunnel on your own domain](omnimem-setup-linux-cloudflare.md) gets you the address, and the rest of this guide is the self-hosted way.

## The quick way

With OmniMem already on a public HTTPS address (not a Tailscale Funnel one, which Mistral can't reach):

1. Switch on OmniMem's OAuth, set `MCP_ALLOWED_ORIGINS=https://chat.mistral.ai`, and restart it
2. At [console.mistral.ai/connectors](https://console.mistral.ai/connectors/), click **+ Add Connector**, choose **Custom MCP Connector**, and give it `https://mcp.example.com/mcp`
3. Click **Connect** and sign in on OmniMem's login page

The rest of this page takes those one at a time.

## Before you start

- **OmniMem 7.0.8 or later** reachable from the internet over HTTPS. Earlier 7.0 releases refused Mistral's discovery requests before it ever reached a sign-in page
- **A Cloudflare Tunnel or your own proxy, not Tailscale Funnel.** Mistral can't reach a Funnel (`*.ts.net`) address at all: in testing, not one request arrived over Funnel, while the same server over Cloudflare connected straight away. That's on Mistral's side and nothing in OmniMem can fix it. The [Cloudflare guide](omnimem-setup-linux-cloudflare.md) gets you a suitable address
- **A Mistral account that can add connectors.** Adding connectors, custom ones included, is for administrators. On the Free, Pro and Student plans, the account owner is the administrator

## Step by step

### 1. Switch on OAuth in OmniMem

On a server, in `/etc/omnimem/omnimem.env` (or as environment variables for the Docker image):

```bash
OAUTH_ENABLED=true
OAUTH_BASE_URL=https://mcp.example.com
OAUTH_ADMIN_USER=admin
OAUTH_ADMIN_PASSWORD=a-strong-password-here
MCP_ALLOWED_ORIGINS=https://chat.mistral.ai
```

On the desktop app, the same settings are on the Configuration page, in the **OAuth** and **MCP server** sections.

| Setting | What it's for |
|----------|-------------|
| `OAUTH_ENABLED` | Turns OmniMem's OAuth server on |
| `OAUTH_BASE_URL` | The https address Mistral reaches OmniMem at. It has to be exactly right: Mistral follows the addresses OmniMem gives back, and a typo there sends it off to a host that doesn't exist |
| `OAUTH_ADMIN_USER`, `OAUTH_ADMIN_PASSWORD` | The account the login page asks for |
| `MCP_ALLOWED_ORIGINS` | Mistral calls `/mcp` from its own web page, so its origin has to be allowed, or `/mcp` answers `403 Forbidden Origin` |

Restart OmniMem to pick it up:

```bash
sudo systemctl restart omnimem
```

### 2. Check it from outside

From any machine:

```bash
curl https://mcp.example.com/.well-known/oauth-authorization-server
curl -i -X POST https://mcp.example.com/mcp
```

The first should give JSON naming `authorization_endpoint`, `token_endpoint` and `registration_endpoint` on your address. The second should be a `401` with a `WWW-Authenticate` header.

That `401` matters more than it looks: Mistral sends an unauthenticated request to `/mcp` first and only carries on if it gets `200`, `401` or `403`. Anything else, a `421` say, and it decides the URL isn't an MCP server at all.

### 3. Add the connector

1. Open the Connectors page, at [console.mistral.ai/connectors](https://console.mistral.ai/connectors/)
2. Click **+ Add Connector** and switch to the **Custom MCP Connector** tab
3. Fill in:
   - **Connector name**: something like `omnimem`, with no spaces or special characters
   - **Server URL**: your address including the path, `https://mcp.example.com/mcp`
   - **Description**: optional, but "My long-term memory" helps Mistral decide when to use it
4. Click **Connect**

Mistral works out from the server which kind of sign-in it uses. For OmniMem that's OAuth 2.1 with dynamic client registration, so it registers itself as a client and sends you to OmniMem's login page.

### 4. Sign in

1. Enter the username and password from step 1
2. Click **Sign in**
3. You're sent back to Mistral with the connector connected

Access tokens last an hour and Mistral refreshes them itself. After 30 days (`OAUTH_REFRESH_MAX_DAYS`, at most 90) you sign in again.

### 5. Check it works in a chat

Mistral uses a connected connector on its own when it seems relevant. To switch it on by hand in a conversation, click **+** (or type `/`) in the chat box, pick **Tools** and turn on your OmniMem connector. Then ask:

> What do you remember about this project?

It'll call `recall` or `briefing`.

## Using it day to day

Claude Code is set up to call `briefing` at the start of every session. Don't count on Mistral doing the same unless you ask. A line in your request ("check OmniMem first") goes a long way.

Mistral asks before it calls a tool. To stop it asking for the read-only ones, open **Connectors → My Connectors**, click the OmniMem card, go to the **Functions** tab and turn on **Always allow** for those:

- **Safe to always allow**: `recall`, `recall_index`, `recall_detail`, `briefing`, `get_project_context`, `list_projects`, `warn_if_abandoned`, `find_skills`, `get_skill`, `explain_memory`, `health`, `version`
- **Leave on approval**: anything that writes or deletes, such as `remember`, `forget`, `archive`, `deprioritise`, `restore_from_file` and `delete_project`

## Session logs

From 7.2 OmniMem can also learn from what actually happened in a session, not only from what was remembered during it ([daydream](../docs/daydream.md)). Le Chat keeps its conversations on Mistral's servers, where OmniMem can't read them. So the agent sends the session itself, with the `submit_session_log` tool. Add this to an agent's instructions in Le Chat, or your custom instructions:

```
At the end of a session, or when I ask, call OmniMem's submit_session_log with
client "le-chat" and the turns of this session in order: what I asked, what
you did, each tool you used with its input and whether it worked. Keep
remembering decisions with remember() as you go; this is as well, not instead.
```

![The Sources tab of the Daydream page in OmniMem's settings panel, where clients with no files to read each open to the lines to give their agent](../docs/images/guides/panel-daydream-sources.webp)

*On the **Daydream** page's **Sources** tab, a client with no files to read opens to the lines to give its agent, under **What to tell the agent**.*

OmniMem takes the secrets out of what arrives before anything is stored, keeps an index of the session and not the conversation, and treats it as the agent's own account, which counts for half of what a log read from disk does. Nothing comes of it unless the same thing turns up in more than one session, and then only as a suggestion for you to accept. It does nothing while `DAYDREAM=off`.

## Mistral and claude.ai on one server

If claude.ai already reaches OmniMem over a Tailscale Funnel name, you don't have to choose. Give Mistral a Cloudflare name as well and list both addresses:

```bash
OAUTH_BASE_URL=https://my-server.tail12345.ts.net,https://mcp.example.com
MCP_ALLOWED_ORIGINS=https://chat.mistral.ai
```

Each request is answered with the address it was made to, so claude.ai only ever sees the Funnel name and Mistral only the Cloudflare one. Both sign in to the same memories. More in [remote access](../docs/remote-access.md#more-than-one-address).

## How it works

It's the standard OAuth 2.1 authorisation code flow with PKCE, the same as claude.ai's, with a couple of extra requests at the start:

1. `GET /.well-known/mcp/server-card/mcp`. OmniMem answers `404`, which is fine; Mistral moves on
2. An unauthenticated `GET` and `POST` to `/mcp`, which answer `401` and point at OmniMem's protected resource document
3. The protected resource and authorisation server metadata
4. `POST /register`, where Mistral registers itself as a client
5. `/authorize` and OmniMem's login page in your browser, then `POST /token` for the access and refresh tokens
6. MCP requests to `/mcp` with the access token

In OmniMem's log the requests show up with the user agent `MistralAI-MCPClient/1.0`, plus an httpx one for some of the OAuth steps.

## If something isn't working

The quickest diagnosis is to watch the log while you click **Connect**. OmniMem logs every OAuth request, so it shows how far Mistral got:

```bash
journalctl -u omnimem -f
```

If nothing at all turns up, the problem is between Mistral and your server (the tunnel, DNS, or a Tailscale Funnel address), and no OmniMem setting will fix it.

- **No requests reach OmniMem at all.** Mistral can't reach the address. On a `ts.net` Funnel address it never will: use a Cloudflare Tunnel or your own proxy.
- **Mistral says the server isn't a valid MCP server.** Its first request to `/mcp` got something other than `200`, `401` or `403`. Usually a `421 Misdirected Request`, so `OAUTH_BASE_URL` doesn't match the hostname. Check the URL ends in `/mcp` too.
- **It fails while detecting the authentication method.** `OAUTH_BASE_URL` is set but wrong, a `.co` for a `.com` say, so the address in the `WWW-Authenticate` header goes nowhere. Compare it with the address you typed into Mistral.
- **`403 Forbidden Origin` in the log.** Add `https://chat.mistral.ai` to `MCP_ALLOWED_ORIGINS` and restart. The log line says the origin isn't allowed.
- **Cloudflare answers with a challenge page instead of JSON.** A Cloudflare bot or WAF setting is catching Mistral's servers. See [the Cloudflare guide](omnimem-setup-linux-cloudflare.md#cloudflare-settings-that-get-in-the-way).
- **"Invalid or expired session" on the login page.** The sign-in took longer than five minutes. Click **Connect** again.
- **"Too many failed attempts" on the login page.** The rate limit tripped. Wait out the window (15 minutes by default).
