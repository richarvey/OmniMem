# Setting Up OmniMem on a Raspberry Pi

A Raspberry Pi under the desk is a lovely home for OmniMem. It's on all the time, it sips power, and OmniMem 7 is a single arm64 binary that doesn't care that it's not a proper server. At the end of this page the Pi will be running OmniMem as a systemd service, with an access token, and your agent on another machine will be connected to it.

In 6.x this meant four containers and a vector database squeezed onto a Pi. Now it's a `.deb` and a systemd service.

> **The easy way is OmniMem Cloud.** Once OmniMem is running, [enrol it](omnimem-cloud.md) and the dashboard can give it a public HTTPS address such as `https://brave-otter-t.omnimem.cloud`, with no domain, certificate or open port, for €7, £6 or $8 a month. It can also keep a sealed backup a day for two months, for €1.50, £1.25 or $1.75 a month.
>
> If you'd rather run it all on systems of your own, this guide is the self-hosted way.

## Before you start

- **Raspberry Pi 4 or Pi 5** with 2 GB of RAM or more. OmniMem itself uses a few hundred MB, most of which is the embedding model
- **Raspberry Pi OS (64-bit)**, Bookworm or later. The 32-bit OS won't do: the build is arm64
- **An SD card or SSD with a few GB free.** The binary, the model and a database of thousands of memories are all small. An SSD makes everything nicer
- An Anthropic API key if you want the Claude-powered extras (optional)

## Step 1: Install the package

Download the arm64 `.deb` from the [releases page](https://code.squarecows.com/ric/omnimem/releases) and install it:

```bash
sudo apt install ./omnimem_<version>_arm64.deb
```

That gives you:

- `omnimem` on your path
- a systemd service, `omnimem.service`, running `omnimem serve` as its own `omnimem` system user
- configuration in `/etc/omnimem/omnimem.env`
- data in `/var/lib/omnimem`: the database, `feeds.yml`, backups and the model cache

It's the headless build: no desktop libraries and no tray icon. You configure it with the environment file, and talk to it through your agent, the CLI and the [settings panel](#the-settings-panel) in a browser.

## Step 2: Configure it

Open the environment file:

```bash
sudo -u omnimem nano /var/lib/omnimem/settings/omnimem.env
```

That's the file itself, owned by the `omnimem` user. `/etc/omnimem/omnimem.env` is a link to it.

By default OmniMem only listens on `127.0.0.1`, which is no good if your laptop is the thing connecting. To use it from other machines on your network, listen on everything and set an access token:

```bash
MCP_HOST=0.0.0.0
MCP_AUTH_TOKEN=paste-a-long-random-token-here
```

Generate a token with:

```bash
openssl rand -hex 32
```

The token isn't optional here. OmniMem refuses to start listening beyond localhost without a token or OAuth, which is the kind of nagging I'm happy to have.

If you want AI-powered RSS summaries, fact extraction and contradiction checks, add:

```bash
ANTHROPIC_API_KEY=sk-ant-your-key-here
```

Without it OmniMem still works: RSS summaries fall back to truncation and the Claude extras stay off.

Every other setting is in the [configuration reference](../docs/configuration.md).

## Step 3: Start it

```bash
sudo systemctl enable --now omnimem
```

The first start downloads the embedding model into `/var/lib/omnimem`, which takes a minute on a Pi. Watch it:

```bash
journalctl -u omnimem -f
```

You're looking for the line saying the MCP server is listening on `/mcp`:

```text
… INFO omnimem_mcp::http: OmniMem MCP server listening on /mcp address=… auth="bearer" scheme="http"
```

Press `Ctrl+C` to stop following the log. OmniMem keeps running, and comes back after a reboot.

## Step 4: Check it's running

```bash
curl http://localhost:8765/healthz
```

That should answer `{"status": "ok"}`. From another machine, swap `localhost` for the Pi's address (`hostname -I` on the Pi tells you).

## Connect your AI client

On the machine where you run Claude Code:

```bash
claude mcp add --transport http omnimem http://<your-pi-ip>:8765/mcp \
  --header "Authorization: Bearer your-token-here" \
  --scope user
```

Allow the OmniMem tools without a prompt each time, in `~/.claude/settings.json`:

```json
{
  "permissions": {
    "allow": [
      "mcp__omnimem__*"
    ]
  }
}
```

The [connection guides](README.md) cover the other agents.

## The settings panel

The panel is at `/admin` on the same port. To sign in, run `omnimem admin-link` on the Pi for a sign-in link, or set `OAUTH_ADMIN_USER` and `OAUTH_ADMIN_PASSWORD`. From another machine it wants HTTPS, or `ADMIN_ALLOW_HTTP=true` on a private network (see [the settings panel](../docs/settings-panel.md)).

![The settings panel's Dashboard, with memory counts and status lights for the store, the model and enrichment](../docs/images/guides/panel-dashboard.webp)

*The Dashboard: memory counts, and the Store, Model and Enrichment status lights.*

## RSS feeds (optional)

The reading list is `/var/lib/omnimem/feeds.yml`:

```bash
sudo -u omnimem nano /var/lib/omnimem/feeds.yml
```

```yaml
feeds:
  - name: "Rust Blog"
    url: "https://blog.rust-lang.org/feed.xml"
    topics: ["rust", "programming"]
  - name: "Raspberry Pi News"
    url: "https://www.raspberrypi.com/news/feed/"
    topics: ["raspberry-pi", "hardware"]
```

OmniMem notices the change and checks the feeds. It also checks when it starts and every six hours (`RSS_SCHEDULE_HOURS`). To see what a feed would bring in without storing anything:

```bash
sudo -u omnimem omnimem --db /var/lib/omnimem/omnimem.db rss --dry-run
```

See [RSS and knowledge](../docs/rss-knowledge.md) for licences, digests and skill influence.

## Updating

Download the new `.deb` and install it over the top:

```bash
sudo apt install ./omnimem_<new-version>_arm64.deb
sudo systemctl restart omnimem
```

The database migrates itself when OmniMem starts.

## Backups

Ask your agent to call `dump_to_file`, which writes a JSON backup into `/var/lib/omnimem/backups`. Or from the CLI:

```bash
sudo -u omnimem omnimem --db /var/lib/omnimem/omnimem.db export /var/lib/omnimem/backups/omnimem-$(date +%Y%m%d).json
```

Copy those somewhere that isn't the Pi's SD card. SD cards die, usually on the day you needed them.

## Docker instead

If you already run everything on the Pi in containers, the `richarvey/omnimem` image is multi-arch and runs as happily there. See [Running OmniMem in Docker](docker.md).

## Coming from 6.x

1. On 6.x, call `dump_to_file` (or use the web UI's Backups page) and copy the JSON file to the Pi
2. Stop the old stack: `docker compose down` in the 6.x folder
3. Import the backup:

```bash
sudo -u omnimem omnimem --db /var/lib/omnimem/omnimem.db import backup.json
sudo systemctl restart omnimem
```

The import re-embeds every memory. At roughly 8 ms each on a desktop CPU a few thousand memories take under a minute; a Pi is slower, so give it a bit longer. Then change your clients from `/sse` to `/mcp`.

## If something isn't working

- **The service won't start.** `journalctl -u omnimem -e`. The most common reason is `MCP_HOST=0.0.0.0` without `MCP_AUTH_TOKEN`, which OmniMem refuses on purpose. The log says so.
- **The first start takes ages.** It's downloading the embedding model. On a slow connection, go and make a cup of tea.
- **Can't connect from another machine.** Check `MCP_HOST=0.0.0.0` is set, the service was restarted, and your client is sending the token. `curl http://<pi-ip>:8765/healthz` from the other machine tells you whether the network part works.
- **Clients get 401.** The token after `Bearer` has to match `MCP_AUTH_TOKEN` exactly.
