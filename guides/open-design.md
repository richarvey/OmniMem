# Connecting OmniMem to Open Design

[Open Design](https://open-design.ai) is a desktop app that can use remote MCP servers over OAuth 2.1. Connect it to OmniMem and its agent shares the same memories, project context and graveyard as the rest of your tools.

Unlike claude.ai, Open Design is a native desktop client, so it signs in as a public OAuth client: PKCE with no client secret, a fresh registration every time it connects. OmniMem 7 handles all of that without any extra settings. [How it works](#how-it-works) has the detail.

> **The easy way to that address is OmniMem Cloud.** [Enrol your OmniMem](omnimem-cloud.md) and switch a tunnel on in the dashboard, and within a minute it answers at an address such as `https://brave-otter-t.omnimem.cloud`, wherever it runs, a laptop included. Switch OAuth on with `OAUTH_BASE_URL` left empty and it takes that address by itself, so the steps below work the same with it in place of the example address. It's €7, £6 or $8 a month.
>
> If you'd rather use systems of your own, [Tailscale Funnel](omnimem-setup-linux-tailscale.md) or [a Cloudflare Tunnel on your own domain](omnimem-setup-linux-cloudflare.md) gets you the address, and the rest of this guide is the self-hosted way.

## The quick way

With OmniMem already on an HTTPS address:

1. Switch on OmniMem's OAuth (`OAUTH_ENABLED`, `OAUTH_BASE_URL`, `OAUTH_ADMIN_USER`, `OAUTH_ADMIN_PASSWORD`) and restart it
2. In Open Design's **Settings**, add a remote MCP server with the URL `https://mcp.yourdomain.com/mcp`
3. Sign in on OmniMem's login page when your browser opens it

The rest of this page takes those one at a time.

## Before you start

- **OmniMem 7** reachable over HTTPS from wherever Open Design runs, through a reverse proxy or a tunnel
- **OAuth switched on** (step 1 below)
- **Open Design** installed

## Step by step

### 1. Switch on OAuth

On a headless install, put this in `/etc/omnimem/omnimem.env` (or pass it to the Docker image as environment variables):

```bash
OAUTH_ENABLED=true
OAUTH_BASE_URL=https://mcp.yourdomain.com
OAUTH_ADMIN_USER=admin
OAUTH_ADMIN_PASSWORD=a-strong-password-here
```

On the desktop app these live in the **OAuth** section of the Configuration page, with the password kept in your OS keychain.

| Setting | What it's for |
|----------|-------------|
| `OAUTH_BASE_URL` | The https address Open Design connects to. OmniMem trusts this host and origin automatically |
| `OAUTH_ADMIN_USER` | The username the login page asks for |
| `OAUTH_ADMIN_PASSWORD` | The password the login page asks for. Make it strong, it guards your whole memory store |

Restart OmniMem (`sudo systemctl restart omnimem` on a server).

### 2. Put it behind HTTPS

A minimal Caddy config does it:

```
mcp.yourdomain.com {
    reverse_proxy localhost:8765
}
```

A Tailscale Funnel works too. See [the reverse proxy docs](../docs/reverse-proxy.md) for more.

Most proxies and tunnels terminate TLS and forward to OmniMem over plain http. That's fine: OmniMem accepts a browser origin that matches its own host whatever the scheme, so the login form isn't refused. If you serve under an extra hostname, add it with `MCP_ALLOWED_HOSTS` and `MCP_ALLOWED_ORIGINS`.

### 3. Check discovery answers

```bash
curl https://mcp.yourdomain.com/.well-known/oauth-authorization-server
```

You should get JSON with `authorization_endpoint`, `token_endpoint` and `registration_endpoint`. A `421` means the hostname isn't trusted: see [If something isn't working](#if-something-isnt-working).

### 4. Add OmniMem in Open Design

1. Open **Open Design** and go to its **Settings** (the MCP section's label depends on your version)
2. Add a **remote MCP server** or **custom connector**
3. Enter your OmniMem URL, including the `/mcp` path:

   ```
   https://mcp.yourdomain.com/mcp
   ```
4. Connect

Open Design takes it from there: it discovers the endpoints, registers as a public client, opens the OmniMem login page in your browser, and finishes the PKCE token exchange.

### 5. Sign in

1. Enter your admin username and password
2. Click **Sign in**
3. Your browser is sent back to Open Design's local callback and the connection completes

The OmniMem tools are now available to the Open Design agent.

## OAuth and access tokens together

If you also set `MCP_AUTH_TOKEN`, local clients like Claude Code keep using the access token while Open Design uses OAuth. `/mcp` accepts either.

## Session logs

From 7.2 OmniMem can also learn from what actually happened in a session, not only from what was remembered during it ([daydream](../docs/daydream.md)). There are two ways, and which one depends on where OmniMem runs.

Either way OmniMem takes the secrets out before anything is stored and keeps an index of the session, not the conversation. Nothing comes of it unless the same thing turns up in more than one session, and then only as a suggestion for you to accept. It does nothing while `DAYDREAM=off`.

### OmniMem on the same machine as Open Design

This is the desktop app, say. Open Design keeps its conversations in a database of its own, `app.sqlite` in its data folder, and OmniMem reads it there, read-only, writing nothing to it or beside it.

```bash
omnimem logs scan --client open-design "$HOME/.config/Open Design/namespaces/default/data"   # a dry run
omnimem logs import --client open-design                                                    # read them
```

Two things to know.

Open Design drives other agents for you (Claude Code, Codex, OpenCode and more), and those keep their own logs, which say more: exit codes, whole output. So a conversation answered by one of the agents OmniMem already reads is left to that agent's own log, and only the rest are read from Open Design's database, its bundled agent's among them.

And the adapter is built from Open Design's source and hasn't been checked against a real install yet, including where the data folder is. If it reads your sessions wrongly, or not at all, please open an issue.

A project's `.transcript.jsonl`, which Open Design writes when you finalise or hand off a design, can be uploaded on the settings panel's **Daydream** page instead.

![The Daydream page in OmniMem's settings panel, with its Overview, Sessions, Sources, Upload and Scrub rules tabs](../docs/images/guides/panel-daydream.webp)

*The **Daydream** page. A `.transcript.jsonl` goes in on the **Upload** tab.*

### OmniMem on another machine

This is a server Open Design reaches over HTTPS. It can't see Open Design's files, so the agent sends the session itself, with the `submit_session_log` tool. Add this to the instructions you give your Open Design agent:

```
At the end of a session, or when I ask, call OmniMem's submit_session_log with
client "open-design" and the turns of this session in order: what I asked, what
you did, each tool you used with its input and whether it worked. Keep
remembering decisions with remember() as you go; this is as well, not instead.
```

A session the agent reported is treated as its own account, which counts for half of what a log read from disk does.

## How it works

Open Design is a native desktop client, so it signs in as a public OAuth client. It uses PKCE with no client secret, registers a loopback redirect (`http://127.0.0.1:<port>/api/mcp/oauth/callback`) on a random port, and registers itself afresh every time it connects. On OmniMem's side, public clients get no secret and prove themselves with PKCE alone.

The flow is the OAuth 2.1 authorisation code flow with PKCE:

```
Open Design                  OmniMem
   |                            |
   |  GET /.well-known/oauth-   |
   |  authorization-server      |
   |--------------------------->|  Discovery
   |  <metadata>                |
   |<---------------------------|
   |                            |
   |  POST /register            |
   |  token_endpoint_auth_      |
   |  method: "none"            |
   |--------------------------->|  Registration (public client, no secret)
   |  <client_id>               |
   |<---------------------------|
   |                            |
   |  GET /authorize            |
   |  ?code_challenge=...       |
   |  &redirect_uri=            |
   |   http://127.0.0.1:PORT/.. |
   |--------------------------->|  Redirect to login page
   |  302 -> /oauth/login       |
   |<---------------------------|
   |                            |
   |  [You sign in]             |
   |  POST /oauth/login         |
   |--------------------------->|  Check credentials
   |  302 -> 127.0.0.1:PORT?    |
   |         code=...           |
   |<---------------------------|
   |                            |
   |  POST /token               |
   |  code + code_verifier      |
   |  (no client_secret)        |
   |--------------------------->|  Token exchange, PKCE checked
   |  <access_token, refresh>   |
   |<---------------------------|
   |                            |
   |  POST /mcp                 |
   |  Authorization: Bearer ... |
   |--------------------------->|  MCP requests
   |  <tool results>            |
   |<---------------------------|
```

Because it's a public client, OmniMem neither issues nor asks for a `client_secret`. The `code_verifier` is what proves the token request came from whoever started the flow. Access tokens last an hour and refresh automatically; a refresh chain lasts 30 days by default (`OAUTH_REFRESH_MAX_DAYS`), with the same rotation grace window claude.ai relies on.

## If something isn't working

- **Every request gets `421 Misdirected Request`.** Your public hostname isn't trusted. Check `OAUTH_BASE_URL` matches it, or add extra names to `MCP_ALLOWED_HOSTS`.
- **`403 Forbidden Origin` when submitting the login form.** You're serving under an origin OmniMem doesn't know about. Add it to `MCP_ALLOWED_ORIGINS`.
- **Discovery returns 404.** OAuth isn't on. Set `OAUTH_ENABLED=true` and restart OmniMem.
- **OmniMem refuses to start after switching on OAuth.** The base URL, username or password is missing, or the base URL isn't https. The error says which.
- **The browser can't reach `127.0.0.1:<port>` after signing in.** Open Design's local callback listener wasn't there. Make sure the app is still running and nothing blocks loopback, then connect again.
- **"Invalid or expired session" on the login page.** The sign-in took more than five minutes. Reconnect from Open Design.
- **"Too many failed attempts" on the login page.** The login rate limit tripped (`OAUTH_LOGIN_MAX_ATTEMPTS` within `OAUTH_LOGIN_WINDOW_SECONDS`). Wait out the window.
