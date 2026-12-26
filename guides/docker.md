# Running OmniMem in Docker

OmniMem 7 is one binary, so the Docker setup is one container. No Valkey, no web UI container, no RSS worker, no Compose file with four services and a health check dance. One image, one volume, one port.

The image is `richarvey/omnimem`, built for amd64 and arm64, and it runs `omnimem serve`: the MCP server, the RSS scheduler and the background enrichment worker, all in the one process. It's the headless build, configured with environment variables, and it serves the settings panel at `/admin` on the same port. At the end of the quick start you'll have it running with an access token, its data on a volume, and an address to give your AI client.

> **The easy way is OmniMem Cloud.** Once OmniMem is running, [enrol it](omnimem-cloud.md) and the dashboard can give it a public HTTPS address such as `https://brave-otter-t.omnimem.cloud`, with no domain, certificate or open port, for €7, £6 or $8 a month. It can also keep a sealed backup a day for two months, for €1.50, £1.25 or $1.75 a month.
>
> If you'd rather run it all on systems of your own, this guide is the self-hosted way.

## Before you start

- A machine with Docker, amd64 or arm64
- `openssl` to generate the access token
- An Anthropic API key if you want the Claude-powered extras (optional)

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
  richarvey/omnimem:7.2.0
```

Grab the token you generated, you'll need it for your clients:

```bash
docker exec omnimem printenv MCP_AUTH_TOKEN
```

Check it's up:

```bash
curl http://127.0.0.1:8765/healthz
```

That should answer `{"status": "ok"}`, no token needed. The image checks the same thing itself, so `docker ps` shows the container as healthy once the model has loaded, and Compose can wait on `condition: service_healthy`.

`docker logs omnimem` shows it starting. The line to look for:

```text
… INFO omnimem_mcp::http: OmniMem MCP server listening on /mcp address=… auth="bearer" scheme="http"
```

### What the options do

- **`/data`** holds everything that matters: the SQLite database, `feeds.yml`, and the `backups` folder, which all live beside the database.
- **`HF_HOME=/data/hf-cache`** keeps the embedding model on the volume. The first start downloads it from Hugging Face; after that it's read from the cache and nothing touches the network.
- **`MCP_HOST=0.0.0.0`** is needed inside a container, because the port has to be reachable from outside it. OmniMem refuses to listen beyond localhost without authentication, which is why the token is there. Take it out and the container exits with an error telling you so.
- The image already sets `OMNIMEM_DB`, `HF_HOME` and `MCP_HOST` to those values, so they're spelt out here only so you can see them. The token is the one thing it can't choose for you.
- It runs as uid 1000, like the 6.x images. A named volume sorts out ownership itself; if you bind mount a folder instead, `chown 1000:1000` it first.
- **`-p 127.0.0.1:8765:8765`** publishes the port on the host's loopback only. Drop the `127.0.0.1:` part if other machines should reach it directly.

## With Compose

For plain HTTP, copy `packaging/docker/docker-compose.yml` from the repository:

```yaml
services:
  omnimem:
    image: richarvey/omnimem:7.2.0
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
# MISTRAL_API_KEY=...             # or Mistral, for any model setting written mistral:<model>
```

Generate the token with `openssl rand -hex 32`, then `docker compose up -d`.

To run a feature on Mistral rather than Claude, set its model with a `mistral:` prefix, such as `FACT_EXTRACTION_MODEL=mistral:mistral-small-latest`. Without either key everything still works: RSS summaries fall back to truncation and the model-powered extras switch off. The [configuration reference](../docs/configuration.md) has every other setting.

## Connect your AI client

Point your client at `http://127.0.0.1:8765/mcp` and send the token as a bearer header. For Claude Code:

```bash
claude mcp add --transport http omnimem http://127.0.0.1:8765/mcp \
  --header "Authorization: Bearer your-token-here" \
  --scope user
```

The [connection guides](README.md) cover the other agents.

## The settings panel

The panel is at `/admin` on the same port. To sign in, ask the container for a link:

```bash
docker exec <container> omnimem admin-link
```

```text
http://127.0.0.1:8765/admin/sign-in?code=Jq7…
Open it within 5 minutes; it works once.
```

Or set `OAUTH_ADMIN_USER` and `OAUTH_ADMIN_PASSWORD`, and `/admin` asks for those.

The panel only opens over HTTPS or from the same machine, and a published container port arrives from Docker's bridge. So for `http://localhost:8765/admin` straight to the container, set `ADMIN_ALLOW_HTTP=true` and publish the port to localhost only (`-p 127.0.0.1:8765:8765`).

The Configuration page can't change the image's settings file, so settings stay in the environment. `ADMIN_PANEL=false` turns the panel off.

## A client that starts the container itself

Some clients and catalogues don't connect to a URL: they run an MCP server as a process and talk to it over standard input and output. From 7.2 the image does that with `stdio` in place of the default `serve`:

```bash
docker run -i --rm -v omnimem-data:/data richarvey/omnimem:7.2.0 stdio
```

Keep the `-i` and the volume. No port is published and no token is needed, since nothing listens. See [OmniMem over stdio](../docs/stdio.md) for what a stdio process runs and what it leaves to a server.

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

The 7.2 development checkout can serve HTTPS and fetch its own certificate. Images older than 7.2 don't understand these settings. Both HTTPS Compose files pin `omnimem-server:7.3.2`, a **local** image. Build it from this checkout on the Linux Docker host first:

```bash
scripts/linux-package.sh
scripts/docker-image.sh
```

Then:

1. Copy `packaging/docker/compose.acme.yml` beside `omnimem.env`. Keep the same Compose project name and working directory when upgrading, so the named data volume stays attached. Back up a pre-7.2 database first: older binaries can't open the migrated database.
2. Point a DNS name at the machine and open port 443 to the internet.
3. Put the name and contact address in `.env` beside the Compose file:

   ```bash
   DOMAIN=omnimem.example.com
   EMAIL=you@example.com
   ```

   Compose uses `DOMAIN` for `MCP_ACME_DOMAIN`; `omnimem.env` still holds the server settings, including the token.
4. Start it and wait for the first certificate:

   ```bash
   docker compose -f compose.acme.yml up -d --wait
   curl https://omnimem.example.com/healthz
   ```

Let's Encrypt checks the name by connecting to it on port 443, at first and at every renewal, so the port stays open. The certificate, its key and the Let's Encrypt account live in `/data/acme` on the volume, so recreating the container asks for nothing. OmniMem renews the certificate 60 days into its 90 and serves the new one without a restart. Setting `MCP_ACME_DOMAIN` agrees to Let's Encrypt's terms on your behalf.

Add `MCP_ACME_DIRECTORY=staging` to `omnimem.env` while you're trying it out. Let's Encrypt allows only a handful of real certificates a week for one name, and its staging certificates don't count towards that, though clients don't normally trust them.

The image's `omnimem healthcheck` reads the same settings file and environment as `serve` and requires an HTTPS 200 with `status: ok` from `/healthz`. It doesn't verify the public name or issuer on this local connection; `curl` above checks those too. If the certificate can't be fetched, `docker compose -f compose.acme.yml logs omnimem` says why. [HTTPS without a proxy](../docs/reverse-proxy.md#https-without-a-proxy) has the rest.

### With a certbot container instead

If the authority can reach port 80 for validation, you can have certbot fetch and renew the certificate instead. Port 443 still serves clients. Build the same local image as above, then copy `packaging/docker/compose.certbot.yml` **and** `packaging/docker/certbot-publish.py` beside `omnimem.env` and `.env`. Use the same `DOMAIN` and `EMAIL` in `.env`. Leave `MCP_ACME_DOMAIN` out of `omnimem.env`.

```bash
docker compose -f compose.certbot.yml up -d --wait
curl https://omnimem.example.com/healthz
```

How it fits together:

- **certbot** asks for the certificate, then looks twice a day for a renewal that's due, which is 30 days before it runs out. Let's Encrypt calls the name on port 80 each time.
- The sidecar validates the chain and key together and publishes them with a single rename to `/tls/identity.pem`, readable only by OmniMem's user. An interrupted renewal leaves the previous pair in place. Existing `letsencrypt` and `omnimem-tls` volumes are reused, including any separate PEM files an earlier version of this set-up left in them.
- **OmniMem** checks the bundle every minute and serves a new certificate from the next connection on. Nothing restarts.

For a trial run put `CERTBOT_ARGS=--staging` in `.env`.

If the machine already runs a web server on ports 80 and 443, use a proxy that does the certificate for you instead, as below.

## Behind a reverse proxy, or with OAuth

For claude.ai and other OAuth clients, add the OAuth settings and put a TLS proxy in front:

```bash
OAUTH_ENABLED=true
OAUTH_BASE_URL=https://mcp.yourdomain.com
OAUTH_ADMIN_USER=admin
OAUTH_ADMIN_PASSWORD=a-strong-password-here
```

OmniMem serves `/mcp`, the OAuth routes, `/healthz` and the settings panel at `/admin`, all on one port, so the whole thing proxies to port 8765. See [remote access](../docs/remote-access.md) and [claude.ai](claude-ai.md).

## Pinning versions

Inside, the image is the same `.deb` the Linux server packages ship, installed on Debian 13. Every v7 tag publishes `richarvey/omnimem:<version>`. `latest` is the newest release and never moves for a `-dev` tag. Before each one is pushed, CI checks that it refuses to start without a token and, with one, serves MCP and reports healthy.

Pin a release tag rather than `latest` when you want upgrades to be your decision:

```yaml
image: richarvey/omnimem:7.2.0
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

With Compose, change the tag in your Compose file to the new version, then:

```bash
docker compose pull
docker compose up -d
```

With the `docker run` from the quick start, the container has to be made again from the new image. Your memories are in the `omnimem-data` volume, which stays. Note the access token first, since a new one would lock your clients out:

```bash
TOKEN="$(docker exec omnimem printenv MCP_AUTH_TOKEN)"
docker pull richarvey/omnimem:<new version>
docker stop omnimem && docker rm omnimem
docker run -d --name omnimem \
  --restart unless-stopped \
  -p 127.0.0.1:8765:8765 \
  -v omnimem-data:/data \
  -e OMNIMEM_DB=/data/omnimem.db \
  -e HF_HOME=/data/hf-cache \
  -e MCP_HOST=0.0.0.0 \
  -e MCP_AUTH_TOKEN="$TOKEN" \
  richarvey/omnimem:<new version>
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

## If something isn't working

- **The container exits straight away.** `docker logs omnimem`. The usual cause is `MCP_HOST=0.0.0.0` with no `MCP_AUTH_TOKEN` and no OAuth, which OmniMem refuses on purpose. The other is OAuth switched on with a setting missing; the log names it.
- **The first start is slow.** It's downloading the embedding model. Subsequent starts read it from `HF_HOME`.
- **Clients get 401.** The token after `Bearer` has to match `MCP_AUTH_TOKEN` exactly.
- **Clients get 421 (403 on 7.0.5 and earlier).** The Host header isn't trusted. Connecting by the machine's IP counts too. Set `OAUTH_BASE_URL` or `MCP_PUBLIC_URL` to the public address, or add names to `MCP_ALLOWED_HOSTS`.
