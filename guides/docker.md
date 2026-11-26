# Running OmniMem in Docker

OmniMem 7 is one binary, so the Docker setup is one container. No Valkey, no web UI container, no RSS worker, no Compose file with four services and a health check dance. One image, one volume, one port.

The image is `richarvey/omnimem`, built for amd64 and arm64, and it runs `omnimem serve`: the MCP server, the RSS scheduler and the background enrichment worker, all in the one process. It's the headless build, configured with environment variables, and it serves the settings panel at `/admin` on the same port. To sign in, run `docker exec <container> omnimem admin-link` and open the link it prints within five minutes, or set `OAUTH_ADMIN_USER` and `OAUTH_ADMIN_PASSWORD`. The panel only opens over HTTPS or from the same machine, and a published container port arrives from Docker's bridge, so for `http://localhost:8765/admin` straight to the container set `ADMIN_ALLOW_HTTP=true` and publish the port to localhost only (`-p 127.0.0.1:8765:8765`). The Configuration page can't change the image's settings file, so settings stay in the environment. `ADMIN_PANEL=false` turns the panel off.

Inside, it's the same `.deb` the Linux server packages ship, installed on Debian 13. Every v7 tag publishes `richarvey/omnimem:<version>`; `latest` is the newest release and never moves for a `-dev` tag, so pin a version (`7.0.12`) when you want upgrades to be your decision. Before each one is pushed, CI checks that it refuses to start without a token and, with one, serves MCP and reports healthy.

## Quick start

```bash
docker run -d --name omnimem \
  --restart unless-stopped \
  -p 127.0.0.1:8765:8765 \
  -v omnimem-data:/data \
  -e OMNIMEM_DB=/data/omnimem.db \
  -e HF_HOME=/data/hf-cache \
  -e MCP_HOST=0.0.0.0 \
  -e MCP_AUTH_TOKEN="$(openssl rand -hex 32)" \
  richarvey/omnimem:7.0.12
```

A few things are going on there:

- **`/data`** holds everything that matters: the SQLite database, `feeds.yml`, and the `backups` folder, which all live beside the database.
- **`HF_HOME=/data/hf-cache`** keeps the embedding model on the volume. The first start downloads it from Hugging Face; after that it's read from the cache and nothing touches the network.
- **`MCP_HOST=0.0.0.0`** is needed inside a container, because the port has to be reachable from outside it. OmniMem refuses to listen beyond localhost without authentication, which is why the token is there. Take it out and the container exits with an error telling you so.
- The image already sets `OMNIMEM_DB`, `HF_HOME` and `MCP_HOST` to those values, so they're spelt out here only so you can see them. The token is the one thing it can't choose for you.
- It runs as uid 1000, like the 6.x images. A named volume sorts out ownership itself; if you bind mount a folder instead, `chown 1000:1000` it first.
- **`-p 127.0.0.1:8765:8765`** publishes the port on the host's loopback only. Drop the `127.0.0.1:` part if other machines should reach it directly.

Grab the token you generated, you'll need it for your clients:

```bash
docker exec omnimem printenv MCP_AUTH_TOKEN
```

Check it's up:

```bash
curl http://127.0.0.1:8765/healthz
```

That should answer `{"status": "ok"}`, no token needed. The image checks the same thing itself, so `docker ps` shows the container as healthy once the model has loaded, and Compose can wait on `condition: service_healthy`.

## With Compose

If you'd rather keep it in a file, `packaging/docker/docker-compose.yml` in the repository is the one to copy. Without its optional HTTPS part it comes to this:

```yaml
services:
  omnimem:
    image: richarvey/omnimem:7.0.12
    restart: unless-stopped
    ports:
      - "127.0.0.1:8765:8765"
    volumes:
      - omnimem-data:/data
    env_file:
      - omnimem.env

volumes:
  omnimem-data:
```

And `omnimem.env` beside it:

```bash
OMNIMEM_DB=/data/omnimem.db
HF_HOME=/data/hf-cache
MCP_HOST=0.0.0.0
MCP_AUTH_TOKEN=paste-a-long-random-token-here
# ANTHROPIC_API_KEY=sk-ant-...   # fact extraction, query expansion, contradiction checks, RSS summaries
```

Then `docker compose up -d`. Generate the token with `openssl rand -hex 32`.

Without `ANTHROPIC_API_KEY` everything still works: RSS summaries fall back to truncation and the Claude-powered extras switch off. The [configuration reference](../docs/configuration.md) has every other setting.

## Connecting your agent

Point your client at `http://127.0.0.1:8765/mcp` and send the token as a bearer header. For Claude Code:

```bash
claude mcp add --transport http omnimem http://127.0.0.1:8765/mcp \
  --header "Authorization: Bearer your-token-here" \
  --scope user
```

The [connection guides](README.md) cover the other agents.

## RSS feeds

Put your reading list in `feeds.yml` on the volume (at `/data/feeds.yml`, beside the database). OmniMem checks it when it starts, every `RSS_SCHEDULE_HOURS` (6 by default), and whenever the file changes:

```yaml
feeds:
  - name: "Rust Blog"
    url: "https://blog.rust-lang.org/feed.xml"
    topics: ["rust", "programming"]
```

To edit it from the host, bind mount a folder instead of using a named volume, or copy it in with `docker cp`. See [RSS and knowledge](../docs/rss-knowledge.md) for the full format.

## HTTPS with Let's Encrypt

From 7.2 OmniMem can answer HTTPS itself and fetch its own certificate from Let's Encrypt. You need a DNS name pointing at the machine and port 443 open to the internet.

Add the name to `omnimem.env`:

```bash
MCP_ACME_DOMAIN=omnimem.example.com
MCP_ACME_EMAIL=you@example.com
```

and publish port 443 in place of the localhost one:

```yaml
    ports:
      - "443:8765"
```

`docker compose up -d`, give it a few seconds to fetch the certificate, and:

```bash
curl https://omnimem.example.com/healthz
```

Let's Encrypt checks the name by connecting to it on port 443, at first and at every renewal, so the port stays open. The certificate, its key and the Let's Encrypt account live in `/data/acme` on the volume, so recreating the container asks for nothing. OmniMem renews the certificate 60 days into its 90 and serves the new one without a restart. Setting `MCP_ACME_DOMAIN` agrees to Let's Encrypt's terms on your behalf.

Add `MCP_ACME_DIRECTORY=staging` while you're trying it out. Let's Encrypt allows only a handful of real certificates a week for one name, and its staging certificates don't count towards that, though no client trusts them. If the certificate can't be fetched, `docker compose logs omnimem` says why. [HTTPS without a proxy](../docs/reverse-proxy.md#https-without-a-proxy) has the rest.

### With a certbot container instead

If port 443 can't reach the container but port 80 can, or you'd rather certbot held the certificate, `packaging/docker/docker-compose.yml` carries a second container that fetches it over port 80 and keeps it renewed. It's commented out. In the Compose file:

1. Delete the `#` from every line that starts with `#` followed by spaces, keeping the spaces.
2. Put your own name in `DOMAIN` and `MCP_PUBLIC_URL`, and your email in `EMAIL`.
3. Take out the line marked "without HTTPS", so the plain port isn't published.

Leave `MCP_ACME_DOMAIN` out of `omnimem.env`: it's one or the other. `docker compose up -d` then starts certbot, waits for the first certificate, and starts OmniMem on port 443.

How it fits together:

- **certbot** asks for the certificate, then looks twice a day for a renewal that's due, which is 30 days before it runs out. Let's Encrypt calls the name on port 80 each time.
- Each new certificate is copied to a volume the two containers share, readable only by OmniMem's user. certbot's own copy is root only, which OmniMem can't read.
- **OmniMem** checks those files every minute and serves a new certificate from the next connection on. Nothing restarts.

`CERTBOT_ARGS` set to `--staging` is the same trial run as above.

If the machine already runs a web server on ports 80 and 443, use a proxy that does the certificate for you instead, as below.

## Behind a reverse proxy, or with OAuth

For claude.ai and other OAuth clients, add the OAuth settings and put a TLS proxy in front:

```bash
OAUTH_ENABLED=true
OAUTH_BASE_URL=https://mcp.yourdomain.com
OAUTH_ADMIN_USER=admin
OAUTH_ADMIN_PASSWORD=a-strong-password-here
```

OmniMem only serves `/mcp`, the OAuth routes and `/healthz`, so the whole thing proxies to port 8765. See [remote access](../docs/remote-access.md) and [claude.ai](claude-ai.md).

## Pinning versions

Pin a release tag rather than `latest`:

```yaml
image: richarvey/omnimem:7.0.12
```

Releases are listed on the [Forgejo releases page](https://code.squarecows.com/ric/omnimem/releases).

## Building the image yourself

From a checkout, with Docker:

```bash
scripts/linux-package.sh    # the server .deb for this machine's architecture
scripts/docker-image.sh     # omnimem-server:<version>-<arch>, built and tested
```

That's what CI runs on each Linux runner. `packaging/docker/Dockerfile` is the whole recipe.

## Updating

```bash
docker compose pull
docker compose up -d
```

The database migrates itself on start. It's still worth taking a backup first (below), because I'm careful, not reckless.

## Backups

Everything is in one SQLite file, but don't copy it while OmniMem is writing. Take a proper backup instead:

- ask your agent to call `dump_to_file`, which writes a JSON backup into `/data/backups`, or
- run the CLI inside the container:

```bash
docker exec omnimem omnimem export /data/backups/omnimem-$(date +%Y%m%d).json
```

Restore with the `restore_from_file` tool, or `omnimem import`.

## Coming from the 6.x containers

6.x ran four containers with Valkey underneath. To move across:

1. On 6.x, call `dump_to_file` (or use the web UI's Backups page)
2. Copy the JSON file onto the new volume, for example `docker cp backup.json omnimem:/data/backups/`
3. Import it:

```bash
docker exec omnimem omnimem import /data/backups/backup.json
```

Backups don't carry vectors, so the import re-embeds every memory, at roughly 8 ms each. A few thousand memories take under a minute; 25,000 take about three and a half.

The old `VALKEY_*`, `WEB_*` and `MCP_TRANSPORT` settings are gone, and clients that used `/sse` need to switch to `/mcp`.

## Troubleshooting

**The container exits straight away**: `docker logs omnimem`. The usual cause is `MCP_HOST=0.0.0.0` with no `MCP_AUTH_TOKEN` and no OAuth, which OmniMem refuses on purpose. The other is OAuth switched on with a setting missing; the log names it.

**The first start is slow**: it's downloading the embedding model. Subsequent starts read it from `HF_HOME`.

**Clients get 401**: the token after `Bearer` has to match `MCP_AUTH_TOKEN` exactly.

**Clients get 421 (403 on 7.0.5 and earlier)**: the Host header isn't trusted. Connecting by the machine's IP counts too. Set `OAUTH_BASE_URL` or `MCP_PUBLIC_URL` to the public address, or add names to `MCP_ALLOWED_HOSTS`.
