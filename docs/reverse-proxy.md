# Authentication and Reverse Proxies

OmniMem serves everything on port 8765: the MCP endpoint, the OAuth routes when OAuth is on, and the [settings panel](settings-panel.md) at `/admin`. The panel signs people in itself and only opens over HTTPS (or from the same machine), so a proxy that terminates TLS needs to send `X-Forwarded-Proto: https`, which Caddy, Traefik and nginx's usual configs do. `ADMIN_PANEL=false` keeps `/admin` off the network if all you want to expose is MCP.

This page covers the bearer token and some proxy configs. [Using it from multiple machines](remote-access.md) covers OAuth for claude.ai and the 421 and 403 errors.

## The bearer token

Set `MCP_AUTH_TOKEN` and every request to `/mcp` has to carry `Authorization: Bearer <token>`. Leave it unset and `/mcp` is open, which is fine on `127.0.0.1` and refused anywhere else (unless OAuth is on).

Where to set it:

- **Desktop app:** the Configuration page, which keeps it in the OS keychain
- **Linux packages:** `/etc/omnimem/omnimem.env`
- **Docker:** `-e MCP_AUTH_TOKEN=...` or your Compose file's environment

Make a decent one:

```bash
openssl rand -base64 32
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

### Caddy

```
mcp.example.com {
    reverse_proxy 127.0.0.1:8765 {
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

From 7.2 OmniMem can answer HTTPS itself, which suits a server with a certificate and nothing else running on it. Give it the certificate and its key as PEM files:

```bash
MCP_HOST=0.0.0.0
MCP_AUTH_TOKEN=a-long-random-token
MCP_PUBLIC_URL=https://omnimem.example.com:8765
MCP_TLS_CERT=/etc/omnimem/tls/fullchain.pem
MCP_TLS_KEY=/etc/omnimem/tls/privkey.pem
```

With both set, the port answers HTTPS and only HTTPS: a plain `http://` request gets nothing back. Set one without the other, or point them at a pair that doesn't go together, and OmniMem refuses to start and says which file is the problem. The settings panel at `/admin` counts this as HTTPS, so it opens from another machine without `ADMIN_ALLOW_HTTP`.

A few things to know:

- **OmniMem doesn't fetch the certificate.** Get it from whatever you already use (certbot, your company's CA, `tailscale cert`). It checks the two files every minute and serves a renewed pair from the next connection on, with no restart. A pair caught half way through a renewal is left alone and the old one carries on.
- **The certificate has to cover the name clients use**, and that name goes in `MCP_PUBLIC_URL` (or `OAUTH_BASE_URL`) as usual. `https://127.0.0.1:8765` on the server itself will complain about the name, because no certificate is for `127.0.0.1`.
- **OmniMem's user has to be able to read both files.** The packaged service runs as `omnimem` and can't see `/home` or `/root`, and certbot's `/etc/letsencrypt/live` is root only. Copying the pair into `/etc/omnimem/tls` from a certbot deploy hook is the easy way: `install -o omnimem -g omnimem -m 600`.
- **It stays on `MCP_PORT`**, 8765 unless you change it. Port 443 needs the service to be allowed to bind it (`AmbientCapabilities=CAP_NET_BIND_SERVICE` in a systemd override).
- **In Docker**, mount the two files and set the same variables, or switch on the Let's Encrypt container in `packaging/docker/docker-compose.yml`, which fetches and renews the certificate for you: the [Docker guide](../guides/docker.md#https-with-lets-encrypt) walks through it. The health check only looks for an open port when `MCP_TLS_CERT` is set, since it can't speak HTTPS.

A proxy is still the better choice when the machine serves anything else, or when you want it to fetch and renew the certificate for you, which Caddy does out of the box.

## No proxy at all

If you only use OmniMem from the machine it runs on, you need none of this. For the odd remote session, an SSH tunnel is hard to beat:

```bash
ssh -L 8765:127.0.0.1:8765 your-server
```

then connect to `http://127.0.0.1:8765/mcp` as if it were local. A private network like Tailscale works the same way without the tunnel.
