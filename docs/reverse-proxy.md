# Authentication and Reverse Proxies

This page covers the bearer token, the proxy configs that put HTTPS in front of OmniMem, and HTTPS from OmniMem itself with no proxy. It's for anyone reaching OmniMem from another machine. If you only use it from the machine it runs on, you need none of this: see [no proxy at all](#no-proxy-at-all).

OmniMem serves everything on port 8765: the MCP endpoint, the OAuth routes when OAuth is on, and the [settings panel](settings-panel.md) at `/admin`. The panel signs people in itself and only opens over HTTPS (or from the same machine). A proxy that terminates TLS must be trusted to report the browser's protocol. `ADMIN_PANEL=false` keeps `/admin` off the network if all you want to expose is MCP.

[Using it from multiple machines](remote-access.md) covers OAuth for claude.ai and the 421 and 403 errors.

> **The easy way is OmniMem Cloud.** [Enrol OmniMem](../guides/omnimem-cloud.md) and switch a tunnel on in the dashboard, and it's reachable at a public HTTPS address such as `https://brave-otter-t.omnimem.cloud`, with its token or OAuth in front and nothing opened on the machine. It's €7, £6 or $8 a month.
>
> If you have systems of your own to do it with, this page is the self-hosted way.

## The bearer token

Set `MCP_AUTH_TOKEN` and every request to `/mcp` has to carry `Authorization: Bearer <token>`. Leave it unset and `/mcp` is open, which is fine on `127.0.0.1` and refused anywhere else (unless OAuth is on).

Where to set it:

| Install | Where |
|---|---|
| Desktop app | The settings panel's **Configuration** page (**Access token**), which keeps it in the OS keychain |
| Linux packages | `/etc/omnimem/omnimem.env` |
| Docker | `-e MCP_AUTH_TOKEN=...` or your Compose file's environment |

Make a decent one:

```bash
openssl rand -base64 32
```

With a token set, the start-up log says so:

```text
2026-12-04T17:00:52.379099Z  INFO omnimem_mcp::http: OmniMem MCP server listening on /mcp address=127.0.0.1:8765 auth="bearer" scheme="http"
```

Then give it to your client. Claude Code, for example:

```bash
claude mcp add --transport http omnimem https://mcp.example.com/mcp \
  --header "Authorization: Bearer your-secret-token"
```

or in `~/.claude.json`:

```json
{
  "mcpServers": {
    "omnimem": {
      "type": "http",
      "url": "https://mcp.example.com/mcp",
      "headers": {
        "Authorization": "Bearer your-secret-token"
      }
    }
  }
}
```

Without a valid token `/mcp` answers `401` with a `WWW-Authenticate` header. With OAuth on, that header also names the protected resource document, which is how claude.ai finds the login.

## Putting a proxy in front

Whichever proxy you use, three things matter:

1. **Forward to port 8765** and pass the whole path through. `/mcp`, `/.well-known/...`, `/authorize`, `/token` and the rest all need to arrive.
2. **Don't buffer.** Streamable HTTP answers can arrive as a stream of events, so turn response buffering off.
3. **Tell OmniMem its public address** with `OAUTH_BASE_URL` (OAuth) or `MCP_PUBLIC_URL` (token only), so the Host and Origin guard accepts it.

Run OmniMem with `MCP_HOST=127.0.0.1` when the proxy is on the same machine, so the only way in is through the proxy.

For `/admin`, `ADMIN_TRUSTED_PROXIES` defaults to `127.0.0.1,::1`. If the proxy connects from another machine or container, set it to the proxy's actual source IP as seen by OmniMem. List literal addresses separated by commas. The proxy must remove incoming `Forwarded` and `X-Forwarded-Proto` headers and set the protocol itself, for example `X-Forwarded-Proto: https`. OmniMem accepts a single hop, and if both headers are set they must agree.

### Caddy

```caddyfile
mcp.example.com {
    reverse_proxy 127.0.0.1:8765 {
        header_up -Forwarded
        flush_interval -1
    }
}
```

Caddy sorts out the certificate for you.

### nginx

```nginx
server {
    listen 443 ssl;
    server_name mcp.example.com;

    ssl_certificate     /etc/letsencrypt/live/mcp.example.com/fullchain.pem;
    ssl_certificate_key /etc/letsencrypt/live/mcp.example.com/privkey.pem;

    location / {
        proxy_pass http://127.0.0.1:8765;
        proxy_http_version 1.1;
        proxy_set_header Host $host;
        proxy_set_header Forwarded "";
        proxy_set_header X-Forwarded-Proto $scheme;
        proxy_buffering off;
        proxy_read_timeout 1h;
    }
}
```

### Traefik

With OmniMem in a container next to Traefik:

```yaml
services:
  omnimem:
    image: richarvey/omnimem
    environment:
      MCP_HOST: 0.0.0.0
      ADMIN_TRUSTED_PROXIES: ${TRAEFIK_PROXY_IP}
      OAUTH_ENABLED: "true"
      OAUTH_BASE_URL: https://mcp.example.com
      OAUTH_ADMIN_USER: admin
      OAUTH_ADMIN_PASSWORD: ${OAUTH_ADMIN_PASSWORD}
    volumes:
      - omnimem-data:/data
    labels:
      - "traefik.enable=true"
      - "traefik.http.routers.omnimem.rule=Host(`mcp.example.com`)"
      - "traefik.http.routers.omnimem.entrypoints=websecure"
      - "traefik.http.routers.omnimem.tls.certresolver=letsencrypt"
      - "traefik.http.services.omnimem.loadbalancer.server.port=8765"

volumes:
  omnimem-data:
```

`MCP_HOST: 0.0.0.0` is needed inside a container so Traefik can reach it, and OAuth (or a token) is what lets that start.

### Cloudflare Tunnel

No proxy on the machine at all: `cloudflared` dials out to Cloudflare and forwards to `127.0.0.1:8765`, so nothing listens on the internet. Use a named tunnel with a hostname on your own domain, not a quick tunnel, whose `trycloudflare.com` name changes on every restart. [The Cloudflare guide](../guides/omnimem-setup-linux-cloudflare.md) covers it from start to finish, including the Cloudflare security settings that block MCP clients.

### Basic auth at the proxy

You can still put basic auth in front, but only if every client can send it, and claude.ai can't. For a token-only setup it adds little over `MCP_AUTH_TOKEN` itself. If you use OAuth, leave the OAuth routes and `/mcp` without proxy auth or the sign-in can't work.

## HTTPS without a proxy

From 7.2 OmniMem can answer HTTPS itself, which suits a server with nothing else running on it. There are two ways: it fetches the certificate, or you give it one. A proxy is still the better choice when the machine serves anything else on port 443.

Either way the port answers HTTPS and only HTTPS: a plain `http://` request gets nothing back. A setting that is half made refuses to start and says what is wrong. The settings panel at `/admin` counts this as HTTPS, so it opens from another machine without `ADMIN_ALLOW_HTTP`.

### OmniMem fetches the certificate

Give it the DNS name, and it gets a certificate from Let's Encrypt and renews it:

```bash
MCP_HOST=0.0.0.0
MCP_PORT=443
MCP_AUTH_TOKEN=a-long-random-token
MCP_ACME_DOMAIN=omnimem.example.com
MCP_ACME_EMAIL=you@example.com
```

Clients then connect to `https://omnimem.example.com/mcp`. The name is accepted as a `Host` on its own, so `MCP_PUBLIC_URL` is only needed when clients use a port other than 443.

What it needs, and what it does:

- **Port 443 of the name has to reach OmniMem.** Let's Encrypt proves the name is yours by connecting to it on port 443 and asking for a one-off certificate only your server could have made (the TLS-ALPN-01 challenge). It does that again at every renewal, so the port stays open. Nothing is needed on port 80, and no DNS credentials.
- **Listening on 443** needs the service to be allowed to bind it. For the packaged service that is a systemd override with `AmbientCapabilities=CAP_NET_BIND_SERVICE`. Forwarding 443 to another port works as well (`-p 443:8765` in Docker, a firewall redirect elsewhere), with `MCP_PORT` left alone.
- **The first certificate takes a few seconds.** Until it arrives nothing can connect over HTTPS. If it can't be fetched (the DNS name doesn't point here yet, the port is closed), OmniMem says why in its log and tries again after 2 minutes, then 10, then 30, and less often after that, because Let's Encrypt counts failures against the name.
- **It renews two thirds of the way through the certificate's life**, 60 days into Let's Encrypt's 90, and serves the new one from the next connection on with no restart.
- **The certificate, its key and the Let's Encrypt account are kept in an `acme` folder beside the database**, readable only by OmniMem's user, so a restart asks for nothing. Keep the folder when you move the data: Let's Encrypt allows only a handful of certificates a week for one name.
- **No wildcards**, which this challenge can't prove, and no bare IP addresses.
- **Setting `MCP_ACME_DOMAIN` agrees to [Let's Encrypt's subscriber agreement](https://letsencrypt.org/repository/)** on your behalf, as certbot's `--agree-tos` does.

Two more settings are for other certificate authorities:

| Setting | What it does |
|---|---|
| `MCP_ACME_DIRECTORY` | `staging` uses Let's Encrypt's test certificates while you try it out: no client trusts them, and they don't count towards the rate limits. Any other ACME certificate authority works by giving its directory URL here |
| `MCP_ACME_ROOT` | Names the root of a certificate authority of your own, such as step-ca |

### You give it a certificate

For a company CA, `tailscale cert`, or a certificate certbot already looks after, point OmniMem at the two PEM files:

```bash
MCP_HOST=0.0.0.0
MCP_AUTH_TOKEN=a-long-random-token
MCP_PUBLIC_URL=https://omnimem.example.com:8765
MCP_TLS_CERT=/etc/omnimem/tls/fullchain.pem
MCP_TLS_KEY=/etc/omnimem/tls/privkey.pem
```

Set one without the other, or point them at a pair that doesn't go together, and OmniMem refuses to start and says which file is the problem. Setting these as well as `MCP_ACME_DOMAIN` is refused too.

A few things to know:

- **Whatever made the certificate renews it.** OmniMem checks the two files every minute and serves a renewed pair from the next connection on, with no restart. A pair caught half way through a renewal is left alone and the old one carries on.
- **The certificate has to cover the name clients use**, and that name goes in `MCP_PUBLIC_URL` (or `OAUTH_BASE_URL`) as usual. `https://127.0.0.1:8765` on the server itself will complain about the name, because no certificate is for `127.0.0.1`.
- **OmniMem's user has to be able to read both files.** The packaged service runs as `omnimem` and can't see `/home` or `/root`, and certbot's `/etc/letsencrypt/live` is root only. Copying the pair into `/etc/omnimem/tls` from a certbot deploy hook is the way I'd do it: `install -o omnimem -g omnimem -m 600`.
- **It stays on `MCP_PORT`**, 8765 unless you change it.

### In Docker

Use the 7.2 image and `packaging/docker/compose.acme.yml` for native ACME on port 443, or `packaging/docker/compose.certbot.yml` for validation on port 80. The [Docker guide](../guides/docker.md#https-with-lets-encrypt) covers building the image and selecting the right file. Both wait for an HTTPS response from `/healthz`; an open socket alone doesn't mean the first certificate is ready.

## No proxy at all

If you only use OmniMem from the machine it runs on, you need none of this. For the odd remote session, an SSH tunnel is hard to beat:

```bash
ssh -L 8765:127.0.0.1:8765 your-server
```

then connect to `http://127.0.0.1:8765/mcp` as if it were local. A private network like Tailscale works the same way without the tunnel.
