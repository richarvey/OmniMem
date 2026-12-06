# Using It from Multiple Machines

One OmniMem, every machine you work from. Same memories, same graveyard, same project context, whether you're in Claude Code on your laptop or in claude.ai on your phone.

Out of the box OmniMem only listens on `127.0.0.1:8765`, so nothing else can reach it. Opening it up takes three things:

1. **A listen address other clients can reach** (`MCP_HOST`).
2. **Authentication**: a bearer token (`MCP_AUTH_TOKEN`), OAuth, or both.
3. **HTTPS**, which usually means a reverse proxy in front. [Authentication and reverse proxies](reverse-proxy.md) has the proxy configs, and [HTTPS without a proxy](reverse-proxy.md#https-without-a-proxy) covers giving OmniMem a certificate of its own.

This page covers the first two, the `421` and `403` errors you meet on the way, and a WireGuard tunnel for a machine that should open nothing at all.

## Listening beyond this machine

Set `MCP_HOST` to the address to listen on (`0.0.0.0` for everything). OmniMem fails closed: a non-loopback address with no `MCP_AUTH_TOKEN` and no OAuth refuses to start, with a message saying so:

```text
refusing to start: MCP_HOST=0.0.0.0 is not loopback but no authentication is configured. Set MCP_AUTH_TOKEN or turn on OAuth (OAUTH_ENABLED), or bind MCP_HOST to 127.0.0.1
```

I'd rather it didn't start than quietly hand your memory to the local network.

![The MCP server card on the Configuration page, with fields for the listen address, port, access token and public URL](images/guides/panel-configuration.webp)

*The **MCP server** card on the settings panel's **Configuration** page has all three: the listen address, the access token and the public URL.*

Then point your clients at the public URL, which always ends in `/mcp`:

```text
https://mcp.yourdomain.com/mcp
```

The [connection guides](../guides/) cover each agent.

## Two ways to authenticate

| | Setting | Who it suits |
|---|---|---|
| **A bearer token** | `MCP_AUTH_TOKEN` | The simple one. Every client sends `Authorization: Bearer <token>`, compared in constant time. Claude Code, Cursor and most coding agents are happy with that |
| **OAuth 2.1** | `OAUTH_ENABLED` and three more | What claude.ai and other OAuth clients need: they discover the server, register themselves, send you to a login page and manage their own tokens |

You can have both at once. Local agents keep using the token while claude.ai signs in with OAuth.

[The bearer token](reverse-proxy.md#the-bearer-token) says where to set a token and how to give it to a client. The rest of this section is OAuth.

## OAuth 2.1 for claude.ai

Turn it on with four settings (in the environment, `/etc/omnimem/omnimem.env`, or the settings panel's **Configuration** page; on a desktop the password goes to the keychain):

```bash
OAUTH_ENABLED=true
OAUTH_BASE_URL=https://mcp.yourdomain.com   # where clients reach OmniMem
OAUTH_ADMIN_USER=admin
OAUTH_ADMIN_PASSWORD=a-strong-password-here
```

`OAUTH_BASE_URL` has to be https (plain http is only accepted for localhost) with no query string or fragment. If OAuth is switched on and any of those four are missing or wrong, OmniMem refuses to start: it never runs without the OAuth you asked for. 6.x logged a warning and carried on, and you found out when claude.ai couldn't connect.

Add the connector in claude.ai with your `https://mcp.yourdomain.com/mcp` URL and it does the rest: discovery, registration, the browser login and the tokens. Mistral's Le Chat (Intelligence, Connectors, Custom MCP Connector, OAuth 2.1) works the same way.

### The routes it serves

With OAuth on, OmniMem is its own authorisation server:

| Route | What it's for |
|---|---|
| `/.well-known/oauth-authorization-server` | Server metadata (RFC 8414), also answered with a trailing slash |
| `/.well-known/oauth-protected-resource/mcp` | Where `/mcp` says to get a token (RFC 9728), also answered with a trailing slash and at `/.well-known/oauth-protected-resource` |
| `/register` | Dynamic client registration (RFC 7591). Public clients get no secret and use PKCE alone. A client asking for scopes other than `omnimem` (`openid`, `offline_access`) is registered for `omnimem` and not refused |
| `/authorize` | The authorisation code flow, PKCE with S256 only |
| `/oauth/login` | The login page |
| `/token` | Code exchange and refresh |
| `/revoke` | Token revocation (RFC 7009) |
| `/icon.svg`, `/favicon.svg`, `/favicon.ico`, `/oauth/icon.svg` | The icon claude.ai shows for the connector |

Every OAuth request is logged with its path, status, `Origin` and `User-Agent`, and so is a call to `/mcp` with no credentials, so when a client says it can't connect, the log shows how far it got. A `curl -X POST .../mcp` that prints nothing is fine: add `-i` and you'll see the `401` and the `WWW-Authenticate` header that sends a client to sign in.

### More than one address

A client checks that the documents it's sent name the address it connected to, and gives up if they don't. So with one `OAUTH_BASE_URL`, only that address can sign in: change it and every client using the old one is cut off. To be reachable by more than one, list them all:

```bash
OAUTH_BASE_URL=https://box.tailnet.ts.net,https://mcp.yourdomain.com
```

Each request is answered with the entry for the host it was made to: the documents, the `WWW-Authenticate` challenge and the login page all use that address. A host that matches none gets the first. Every listed host is allowed through the Host check automatically.

This is how claude.ai and Mistral's Le Chat can share one server. Le Chat couldn't reach a Tailscale Funnel address at all (not a single request arrived), while claude.ai can, so a Funnel name for claude.ai and a Cloudflare Tunnel name for Le Chat, both listed, covers both.

`*` answers any host with its own address, `https://` plus the `Host` header (`http://` for localhost). It decides what the documents say, never who gets in: the Host check still refuses a host that isn't allowed, so pair it with `MCP_ALLOWED_HOSTS`. That suits a tunnel whose address changes, such as a Cloudflare quick tunnel, where listing it would mean editing the setting on every restart:

```bash
OAUTH_BASE_URL=https://box.tailnet.ts.net,*
MCP_ALLOWED_HOSTS=*.trycloudflare.com
```

### Staying signed in

Access tokens last an hour. Refresh tokens rotate every time they're used. Four settings decide the rest:

| Setting | Default | What it does |
|---|---|---|
| `OAUTH_REFRESH_MAX_DAYS` | 30 (90 at most) | How long a chain of refresh tokens lasts before you have to sign in again |
| `OAUTH_REFRESH_GRACE_SECONDS` | 120 | How long a rotated refresh token still works. Using it in that window returns the same new pair |
| `OAUTH_LOGIN_MAX_ATTEMPTS` | 10 | Failed logins allowed per address in the window before the login page starts refusing that address |
| `OAUTH_LOGIN_WINDOW_SECONDS` | 900 | That window |

The grace window is there for claude.ai, which keeps several connections open and can refresh the same token from more than one at once. Without it every refresh but the first would fail and it would sign you out.

Behind a reverse proxy every login arrives from the proxy's address, so the login limit applies to everyone at once.

Codes and both tokens are for the `/mcp` URL in the protected-resource document. Clients may omit `resource` at authorisation, exchange or refresh: the advertised URL is used. A token for one advertised URL cannot open or refresh at another. If you list several public addresses, have the proxy preserve `Host` so OmniMem can tell them apart. Upgrading from a version that stored tokens without a resource takes one new sign-in; the client registrations are kept.

Clients and tokens live in the database, so restarting OmniMem signs nobody out. Tokens are stored as SHA-256 hashes, never the tokens themselves.

## `421 Misdirected Request` or `403 Forbidden Origin`

These look like OAuth or token failures. They aren't. They're the Host and Origin guard, which stops a hostile web page from talking to your server through someone's browser (DNS rebinding and friends).

Most setups need nothing extra: set `OAUTH_BASE_URL` (or `MCP_PUBLIC_URL` if you're only using a bearer token) to the address clients use.

| Answer | What it means | What is allowed |
|---|---|---|
| `421 Misdirected Request` | The `Host` header isn't on the allowed list. A `curl` to localhost still works, which is what makes this one confusing. 7.0.4 and earlier answered `/mcp` with `403 Forbidden: Host header is not allowed` instead; it's the same problem | localhost, `127.0.0.1`, `::1`, the listen address, the hosts of `OAUTH_BASE_URL` and `MCP_PUBLIC_URL`, and anything in `MCP_ALLOWED_HOSTS` |
| `403 Forbidden Origin` | A browser sent an `Origin` that isn't allowed | An origin on the list (the origins of `OAUTH_BASE_URL` and `MCP_PUBLIC_URL`, `http://localhost:<port>`, `http://127.0.0.1:<port>`, and `MCP_ALLOWED_ORIGINS`), loopback talking to loopback, or the server's own host |

That last rule, the server's own host, ignores the scheme on purpose. A proxy that terminates TLS forwards the request over plain http while your browser says `Origin: https://...`, and in 6.x that mismatch got the login form a 403. It doesn't any more.

A quick check from outside:

```bash
curl -s -o /dev/null -w '%{http_code}\n' https://mcp.yourdomain.com/.well-known/oauth-authorization-server
```

`200` is good. `421` means the hostname isn't allowed, and a `404` means OAuth isn't switched on.

### Where the guard sits

It sits in front of `/mcp` and the OAuth routes, ahead of the token check, so a request for a host that isn't allowed gets 421 whether or not it carries a token. A probe without a token that gets 401 has therefore passed the Host check.

The Origin half applies only to `/mcp`, `/authorize` and the login page. Discovery, `/register`, `/token` and `/revoke` carry no cookie and answer any origin, since a client that runs them from its own web page (Le Chat does, from `https://chat.mistral.ai`) was refused there until 7.0.7.

The server logs each refusal with the setting to change, and warns at startup when it listens on `0.0.0.0` with no public URL or allowed hosts set, since every remote client would be refused.

### Allowing more hosts and origins

For additional hostnames:

```bash
MCP_ALLOWED_HOSTS=mcp.example.com,alt.example.com
MCP_ALLOWED_ORIGINS=https://alt.example.com
```

Each entry is a host name or an IP address:

| Entry | What it allows |
|---|---|
| `10.0.0.5` | Without a port it matches any port: `10.0.0.5:8765` and `10.0.0.5:443` |
| `10.0.0.5:8765` | With a port, only that port |
| `*.example.com` | Any name under example.com (but not example.com itself), which suits a tunnel that hands out a new name each time, like `*.trycloudflare.com` |
| `*` | Any Host at all, which switches the guard's Host check off, so only use it when something in front of OmniMem checks the host for you |

Connecting straight to a cloud machine by its IP is the common case that needs this:

```bash
MCP_ALLOWED_HOSTS=203.0.113.10
```

FastMCP's `FASTMCP_HTTP_ALLOWED_HOSTS` and `FASTMCP_HTTP_ALLOWED_ORIGINS` JSON-array knobs are gone with FastMCP.

## WireGuard tunnel to your own server

If you already run a WireGuard server with a proxy on it (Traefik, say), OmniMem can call out and join it, and the proxy forwards a public name on 443 down the tunnel. The machine OmniMem runs on opens nothing: no inbound port, no public address needed, and it can sit behind a NAT.

This is for OmniMem on a Linux server, with the kernel's own WireGuard (5.6 or newer). On a Mac, on Windows, in the desktop app or in the Docker image, use [Tailscale](../guides/omnimem-setup-linux-tailscale.md) for the same job: it is WireGuard underneath, and it brings its own client for each of them.

### 1. On the WireGuard server

Give the instance a peer entry and hand it a peer config:

```ini
# the server's own interface
[Interface]
PrivateKey = …
Address = 10.66.66.1/24
ListenPort = 51820

[Peer]                       # this OmniMem
PublicKey = …
AllowedIPs = 10.66.66.2/32
```

```ini
# the config for OmniMem
[Interface]
PrivateKey = …
Address = 10.66.66.2/24

[Peer]
PublicKey = …                # the server's
Endpoint = wg.example.com:51820
AllowedIPs = 10.66.66.0/24
```

### 2. On OmniMem

As root on a server installed from the `.deb` or `.rpm` (7.2 or later) or the cloud image. It needs `wireguard-tools` for `wg`:

```bash
sudo omnimem-tunnel peer.conf
```

It copies the config to `/var/lib/omnimem/wireguard/omnimem.conf` (readable by OmniMem alone, since it holds a private key), sets `WIREGUARD_CONFIG_FILE`, gives the service the one permission it needs, restarts it and waits for the server to answer.

| Command | What it does |
|---|---|
| `sudo omnimem-tunnel peer.conf` | Sets the tunnel up from a config file, as above |
| `sudo omnimem-tunnel --allow` | Run once, then paste the config into the panel's **Tunnel** page (at `/admin/tunnel`; it is in the menu only on an instance enrolled with OmniMem Cloud), which shows the handshake and the traffic afterwards |
| `sudo omnimem-tunnel --off` | Takes the tunnel away again |
| `sudo omnimem-tunnel --forbid` | Removes the permission. The cloud image has it from the start, so there the Tunnel page works without `--allow` |

OmniMem goes on listening where it did, and also listens on its tunnel address on the same port: `http://10.66.66.2:8765` here. When `MCP_HOST` is every address (`0.0.0.0` or `::`, as in Docker or a server answering HTTPS on 443), Linux won't let the tunnel's address share that port, so the tunnel takes 8765 instead, or `WIREGUARD_PORT` if you set it. With `MCP_HOST=0.0.0.0` and `MCP_PORT=8765` there's nothing left to choose, so OmniMem refuses to start until `WIREGUARD_PORT` names another port. That listener is plain HTTP, because the tunnel does the encrypting and the proxy the HTTPS, and it has the same token, OAuth, Host and Origin checks as the other. A tunnel with no `MCP_AUTH_TOKEN` and no OAuth refuses to start, like any listener beyond this machine.

### 3. On the proxy

Forward your own name, say `omnimem.example.com`, to that address. In Caddy, which fetches and renews the certificate itself:

```caddyfile
omnimem.example.com {
    reverse_proxy 10.66.66.2:8765
}
```

Or in Traefik 3, with a certificate resolver you've already set up (`le` here):

```yaml
http:
  routers:
    omnimem:
      rule: "Host(`omnimem.example.com`)"
      tls: { certResolver: le }
      service: omnimem
  services:
    omnimem:
      loadBalancer:
        servers:
          - url: "http://10.66.66.2:8765"
```

Then tell OmniMem its public name, so it accepts it as a `Host`, and give clients that:

```bash
MCP_PUBLIC_URL=https://omnimem.example.com
```

To reach the settings panel through the proxy as well, name the proxy's tunnel address in `ADMIN_TRUSTED_PROXIES` (`10.66.66.1` here), so its word that the request arrived over HTTPS counts.

None of this needs OmniMem Cloud: the server, the proxy and the name are all yours. [The WireGuard guide](../guides/omnimem-setup-linux-wireguard.md) walks through it from a fresh VPS. OmniMem Cloud uses the same machinery to [hand out a tunnel from its dashboard](cloud.md#a-tunnel-from-the-dashboard), but that's a separate thing.

### What it deliberately doesn't do

- **It isn't `wg-quick`.** OmniMem makes the interface itself and never runs as root. `PostUp` and the other hooks in a config are never run, and `DNS` and `Table` are ignored; the Tunnel page names any it found
- **It never becomes this machine's default route.** `AllowedIPs = 0.0.0.0/0` is accepted from the server but only the tunnel's own networks are routed down it, so OmniMem's calls to Claude and your feeds leave as they always did. With a one-host `Address` (`/32`) that leaves no way back to the proxy, which the Tunnel page refuses: give the address its network, as above
- **A tunnel that is down stops nothing.** If the server isn't there, the config is wrong or someone removes the interface, OmniMem says so in its log and on the Tunnel page and tries again, after 5 seconds and then less often, up to every 5 minutes. A peer with no `PersistentKeepalive` gets 25 seconds, since an instance that only calls out would otherwise never be reachable

## Security checklist

- Keep `MCP_HOST` on `127.0.0.1` unless something else really needs to reach it
- Use HTTPS for anything beyond your own network: on a proxy, with `MCP_ACME_DOMAIN` (OmniMem fetches the certificate), or with `MCP_TLS_CERT` and `MCP_TLS_KEY` (you give it one)
- Use a long random `MCP_AUTH_TOKEN` (`openssl rand -base64 32` does the job) and a strong OAuth password
- `/healthz` is the only route that needs no authentication, and it says nothing but `{"status": "ok"}`

What OmniMem does for you: constant-time token and password checks, the fail-closed start, the Host and Origin guard, backup filenames checked against path traversal, and size caps on uploaded backups, skill bundles and fetched RSS pages.
