# Quick Start

OmniMem 7 is one program. Pick how you want to run it, point your agent at it, and you're done. This page covers installing it (desktop app, server package, Docker or from source), connecting an agent, and bringing your memories across from 6.x.

Once it's running, everything talks to it at one address:

```
http://127.0.0.1:8765/mcp
```

## Choose how to run it

| Where | What to run | How you configure it |
|---|---|---|
| The machine you code on | The desktop app. It lives in the tray (or the menu bar on a Mac) and starts at login if you want it to | The settings panel, opened from the menu |
| A server, a Pi or a cloud box | Headless: `omnimem serve` under systemd, or the Docker image | Environment variables, or the settings panel at `/admin` on the same port (`omnimem admin-link` prints a sign-in link) |

Both run exactly the same memory engine.

## Install the desktop app

| Platform | Download | Notes |
|---|---|---|
| Windows 10 and 11 | `OmniMem-<version>-x64.msi` | Installs for you alone (no administrator) with a Start menu entry. Unsigned for now, so SmartScreen asks first: **More info**, then **Run anyway**. Windows on Arm runs it through x64 emulation |
| macOS | `OmniMem-<version>-arm64.dmg` | Apple silicon, macOS 13.4 or later (there's no Intel build). Drag it to Applications; it lives in the menu bar with no Dock icon |
| Linux | `omnimem-desktop-<version>-linux-<arch>.flatpak` | amd64 and arm64. `flatpak install --user omnimem-desktop-<version>-linux-<arch>.flatpak` installs it and fetches the GNOME runtime from Flathub, then it's in your applications as OmniMem (or run `flatpak run com.squarecows.OmniMem`). Its data lives in `~/.var/app/com.squarecows.OmniMem`. The sandbox can't see Claude Code, so instead of the menu's **Add to Claude Code**, run the `claude mcp add` line in [Connect your agent](#connect-your-agent) |
| Linux, without Flatpak | `omnimem-desktop-<version>-linux-<arch>.tar.gz` | The same app as a bare binary: amd64 and arm64, glibc 2.38 or newer, with GTK 3 and libayatana-appindicator3 installed |

On GNOME you'll want the AppIndicator extension to see the tray icon, Flatpak or not: without it the settings panel opens instead and tells you so.

Start OmniMem and the icon appears. The first start downloads the embedding model (about 90 MB, once), and the menu's status line reads `OmniMem: starting…` until it's ready.

### The menu

| Item | What it does |
|---|---|
| The status line | Whether OmniMem is running, and how many memories it holds |
| **Settings…** | Opens the settings panel in your browser |
| **Copy MCP URL** | Puts the address on your clipboard, for pasting into your agent's config |
| **Add to Claude Desktop** and **Add to Claude Code** | Sets either up for you, checking first so it's never added twice, and offering to switch an `omnimem` entry that points at another server (a 6.x install) to this one. OpenCode, Mistral Vibe, Codex and Kiro have **Add to …** and **Add hooks to …** items of their own, covered in [their guides](../guides/README.md) |
| **Session logs** (from 7.2) | **Daydream now**, and a submenu for each AI client whose sessions are on this machine, to read them now or as each one ends. See [daydream](daydream.md) |
| **Start at login** | Starts OmniMem when you sign in |
| **Quit OmniMem** | Stops it |

The settings panel is a set of pages in your browser, so closing its tab leaves OmniMem running. Launching OmniMem a second time opens the panel again and nothing else. [The settings panel](settings-panel.md) goes through it page by page.

![The settings panel's Dashboard, with memory counts, status lights and the busiest projects](images/guides/panel-dashboard.webp)

*The Dashboard, here over a made-up store. The lights at the top right say the store, the embedding model and enrichment are up.*

### Where your data lives

Everything is in one data folder:

| Platform | Data folder |
|---|---|
| Windows | `%APPDATA%\squarecows\OmniMem\data` |
| macOS | `~/Library/Application Support/com.squarecows.OmniMem` |
| Linux | `$XDG_DATA_HOME/omnimem` (usually `~/.local/share/omnimem`) |
| Linux Flatpak | `~/.var/app/com.squarecows.OmniMem/data/omnimem` |

The database (`omnimem.db`), `feeds.yml`, `backups/` and `omnimem.env` (your saved settings) all sit in there.

### The omnimem command, from the Flatpak

The Flatpak carries the same `omnimem` binary as every other install, but a sandbox can't put a command on your PATH. You can reach it through Flatpak itself, with any of [the other commands](#the-other-commands) after the app's name:

```bash
flatpak run com.squarecows.OmniMem stats
```

If you'd rather type plain `omnimem`, this line writes a two-line script to `~/.local/bin/omnimem` that does the same:

```bash
mkdir -p ~/.local/bin && printf '#!/bin/sh\nexec flatpak run --command=omnimem com.squarecows.OmniMem "$@"\n' > ~/.local/bin/omnimem && chmod +x ~/.local/bin/omnimem
```

Most distributions already have `~/.local/bin` on the PATH; if `omnimem` isn't found afterwards, add it in your shell's profile. When OmniMem is running as the Flatpak, the settings panel's Configuration page shows the same line with a Copy button. The commands still run inside the sandbox, so they use the app's data folder and see only what the app can.

## Install on a server

### Debian, Ubuntu, Fedora and friends

You need glibc 2.38 or newer: Debian 13, Ubuntu 24.04, Fedora 39 or later. (The ONNX Runtime library OmniMem embeds with sets that floor.) Grab the package for your architecture from the [releases page](https://code.squarecows.com/ric/omnimem/releases) and install it:

```bash
sudo apt install ./omnimem_<version>_amd64.deb        # or _arm64.deb
sudo dnf install ./omnimem-<version>-1.x86_64.rpm     # or .aarch64.rpm
```

Development builds are spelt with a tilde in the package names (`omnimem_7.2.0~dev_amd64.deb`), so the release they lead up to always counts as newer.

For anything else there's `omnimem-<version>-linux-<arch>.tar.gz`: unpack it and run `sudo ./install.sh`, which puts the binary in `/usr/local/bin` and sets up the same service.

Either way you get a systemd service, `omnimem.service`, that runs `omnimem serve` as its own `omnimem` user and starts straight away, on `127.0.0.1:8765`. There are no GUI libraries involved, so it's happy on a minimal server.

| What | Where |
|---|---|
| Settings | One private file, `/var/lib/omnimem/settings/omnimem.env`, also reachable through `/etc/omnimem/omnimem.env`. The settings panel at `/admin` can edit it too |
| Data | `/var/lib/omnimem`: the database, `feeds.yml`, backups and the embedding model |

```bash
sudo -u omnimem nano /var/lib/omnimem/settings/omnimem.env  # unused settings are commented out
sudo systemctl restart omnimem
curl http://127.0.0.1:8765/healthz     # {"status": "ok"}
journalctl -u omnimem -f               # its log
```

Run the other commands as the service's user, so they read the same settings and the same database. `stats` is a quick way to see that the store is there and what's in it:

```
$ sudo -u omnimem omnimem stats
namespace     records  vectors
episodic            6        6
project             2        2
knowledge           3        3
preference          2        2
skill               0        0
```

To open the settings panel, ask for a sign-in link and open it in your browser:

```
$ sudo -u omnimem omnimem admin-link
http://127.0.0.1:8765/admin/sign-in?code=Jq7…
Open it within 5 minutes; it works once.
```

Removing the package stops the service but leaves `/var/lib/omnimem` alone: your memories aren't the package's to delete.

### Docker

```bash
docker run -d --name omnimem \
  -p 127.0.0.1:8765:8765 \
  -e MCP_HOST=0.0.0.0 \
  -e MCP_AUTH_TOKEN=pick-a-long-random-string \
  -e OMNIMEM_DB=/data/omnimem.db \
  -v omnimem-data:/data \
  richarvey/omnimem
```

Binding to `0.0.0.0` inside the container means OmniMem won't start without a token (or OAuth), which is exactly what you want. The [Docker guide](../guides/docker.md) has a Compose file and the rest of the details.

## Connect your agent

OmniMem speaks MCP over streamable HTTP at:

```
http://127.0.0.1:8765/mcp
```

(The desktop app's **Copy MCP URL** gives you exactly this.) SSE has gone, so if an old config says `"type": "sse"` or ends in `/sse`, change it.

| Agent | Guide | How it connects |
|-------|-------|-----------|
| claude.ai | [../guides/claude-ai.md](../guides/claude-ai.md) | Streamable HTTP + OAuth 2.1 |
| Open Design | [../guides/open-design.md](../guides/open-design.md) | Streamable HTTP + OAuth 2.1 (public client, PKCE) |
| Claude Code | [../guides/claude-code.md](../guides/claude-code.md) | Streamable HTTP |
| Claude Desktop | [../guides/claude-desktop.md](../guides/claude-desktop.md) | Streamable HTTP |
| GitHub Copilot | [../guides/github-copilot.md](../guides/github-copilot.md) | Streamable HTTP |
| GitLab Duo | [../guides/gitlab-duo.md](../guides/gitlab-duo.md) | Streamable HTTP |
| Cursor | [../guides/cursor.md](../guides/cursor.md) | Streamable HTTP |
| AWS Kiro | [../guides/kiro.md](../guides/kiro.md) | Streamable HTTP |
| Hermes Agent | [../guides/hermes.md](../guides/hermes.md) | Hooks and a memory provider plugin; streamable HTTP for the full tool set |
| OpenCode | [../guides/opencode.md](../guides/opencode.md) | Streamable HTTP |
| OpenAI Codex CLI | [../guides/codex.md](../guides/codex.md) | Streamable HTTP |
| Mistral Vibe | [../guides/vibe.md](../guides/vibe.md) | Streamable HTTP |
| Mistral | [../guides/mistral.md](../guides/mistral.md) | Streamable HTTP + OAuth 2.1 |
| Lumo | [../guides/lumo.md](../guides/lumo.md) | Streamable HTTP + OAuth 2.1 |

### Claude Code, as the example

**Claude Code** is the quickest to show. Either run:

```bash
claude mcp add --transport http --scope user omnimem http://127.0.0.1:8765/mcp
```

or add it to `~/.claude.json` yourself:

```json
{
  "mcpServers": {
    "omnimem": {
      "type": "http",
      "url": "http://127.0.0.1:8765/mcp"
    }
  }
}
```

If you've set `MCP_AUTH_TOKEN`, send it along:

```json
{
  "mcpServers": {
    "omnimem": {
      "type": "http",
      "url": "http://127.0.0.1:8765/mcp",
      "headers": {
        "Authorization": "Bearer your-token-here"
      }
    }
  }
}
```

To stop Claude Code asking permission for every OmniMem call, allow the lot in `~/.claude/settings.json`:

```json
{
  "permissions": {
    "allow": [
      "mcp__omnimem__*"
    ]
  }
}
```

(If you've already got entries in `allow`, add `"mcp__omnimem__*"` to them.)

That's it. The server hands its usage guide to every agent that connects, through MCP's `instructions` field, so there's no file to copy into your projects. Your agent will load project context at the start of a session, check the graveyard before suggesting things, and store what it learns as it goes. If your setup ignores MCP instructions, or you want to tweak them, there's a copy in `claude_config/CLAUDE.md`.

## Coming from 6.x

Your memories come with you, and they behave the same. The same steps work from 3.x onwards: 3.x backups use the same format and import the same way.

1. On 6.x, take a backup: ask your agent to call `dump_to_file()`, or use the Backups page in the old web UI. You get a JSON file.
2. Stop 6.x, or at least make sure it isn't on port 8765.
3. Bring the backup into 7, one of two ways:
   - **Desktop app**: open **Settings…**, go to **Backups**, upload the file and restore it.
   - **Command line**: `omnimem import omnimem_backup.json`, run as `sudo -u omnimem omnimem import omnimem_backup.json` on a server. It says which database it's importing into. If you haven't run OmniMem yet there isn't one, so add `--create`.

Backups don't carry vectors, so every memory is embedded again on the way in. That's roughly 8 ms a memory, so a few thousand take well under a minute. It also brings back any memory 6.x had stopped finding because its stored vector had gone missing or stale.

### What changes, and what doesn't

The vectors and the compiled skill bodies are identical to 6.x, so nothing needs retuning. Recall scoring has three deliberate changes:

- Recency declines from day one, so a memory older than 90 days ranks a little lower than it did. The relevance floor reads raw similarity, so it drops nothing extra.
- An abandoned outcome scores 1.0 rather than 0.1.
- Abandonment no longer auto-suppresses approach names.

A few things from 6.x are gone on purpose: Valkey, the Compose stack, the web UI on port 8080, `/metrics`, and the SSE transport. The [configuration page](configuration.md#gone-since-6x) lists the settings that went with them.

If you installed 6.x by cloning this repository, keep that clone on 6.x: `main` is 7 now and has no Compose file, so a `git pull` followed by `docker compose build` fails. Run `git checkout v6.7.x` in the clone first, and the guides' update steps work as before.

## Build from source

You'll need Rust 1.92 or newer ([rustup](https://rustup.rs) is easiest) and a C toolchain. On a Mac that's Xcode's command line tools:

```bash
xcode-select --install
```

Then:

```bash
git clone https://code.squarecows.com/ric/omnimem.git && cd omnimem
git checkout v7.2.x
```

**Headless**, no GUI dependencies at all:

```bash
cargo build --release -p omnimem
./target/release/omnimem serve
```

With no `OMNIMEM_DB` set, `serve` keeps its database in the same data folder the desktop app uses ([above](#where-your-data-lives)), with `feeds.yml` and `backups/` beside it, wherever you run it from. When it's up, the log ends with the address it's listening on:

```
… INFO omnimem_embed::engine: ONNX embedding model loaded dimension=384 pooling=Mean max_seq_length=256 …
… INFO omnimem_engine::llm: enrichment worker started
… INFO omnimem_mcp::http: settings panel at /admin address=127.0.0.1:8765
```

**The desktop app** needs the `desktop` feature. On macOS and Windows that's all:

```bash
cargo build --release -p omnimem --features desktop
./target/release/omnimem            # no command runs the desktop app
```

On a Mac the app lives in the menu bar, opens the settings panel in your browser and keeps secrets in the Keychain. That build has had less exercise than the Linux one, so if it misbehaves, [an issue on GitHub](https://github.com/richarvey/OmniMem/issues) with the error text is welcome. To get the installable app rather than a bare binary, `scripts/macos-package.sh` builds `OmniMem.app` and puts it in a DMG under `dist/macos`, which is what CI does. It needs the `aarch64-apple-darwin` target, and a Homebrew Rust only has its host's.

On Linux you also need the GTK and AppIndicator development packages first. On Debian or Ubuntu:

```bash
sudo apt install libgtk-3-dev libayatana-appindicator3-dev
```

The first start downloads the embedding model into your Hugging Face cache (`~/.cache/huggingface/hub` unless `HF_HOME` says otherwise). If you already ran 6.7, it's probably there.

## The other commands

The binary does more than serve:

| Command | What it does |
|---|---|
| `omnimem serve` | Run the MCP server, the RSS scheduler and the enrichment worker |
| `omnimem stdio` | Run the MCP server for one client, on stdin and stdout. See [OmniMem over stdio](stdio.md) |
| `omnimem healthcheck` | Check that the configured local server answers `/healthz` over HTTP or HTTPS |
| `omnimem admin-link` | Print a link that signs a browser in to the settings panel at `/admin`. It works once, within five minutes |
| `omnimem import <backup.json>` | Bring in a backup, 6.x's or 7's, and embed it (`--no-embed` to skip embedding, `--create` if there's no database yet). RSS feeds in it are added to the reading list where they're missing. A server already running on the database finds the imported memories on its next recall, with no restart |
| `omnimem export <file>` | Write every memory to a backup in the same format (`--feeds` to include the RSS reading list, `--audit` for the audit log) |
| `omnimem audit` | Show the audit log, newest first (`--key`, `--since`, `--actor`, `--action`, `--json`). Empty until `AUDIT_LOG` is on. See [the audit log](audit-log.md) |
| `omnimem stats` | Records and vectors per namespace |
| `omnimem search "<query>"` | Raw similarity search, handy for checking an import (`--namespace`, `--top-k`, `--project`, `--all-states`, `--valid-at`, `--known-at`, `--json`) |
| `omnimem rss` | Run one feed check now (`--dry-run` shows what it would ingest) |
| `omnimem embed "<text>"` | Embed some text and print the start of the vector |
| `omnimem contradictions` | List the memories linked as contradicting each other, and settle a pair from a terminal. See [settling a contradiction](features.md#settling-a-contradiction) |
| `omnimem trust` | List, confirm or reject what OmniMem concluded for itself. See [trust](features.md#trust) |
| `omnimem logs` | Session logs, for [daydream](daydream.md): `import`, `scan`, `daydream`, `sources` and `signals` |
| `omnimem cloud` | Enrol an instance with [OmniMem Cloud](cloud.md) |
| `omnimem hook [session-start\|session-end]` | Answer a Claude Code hook, so memory works without the agent choosing to use it. See [the hooks guide](claude-code-hook.md) |
| `omnimem install-hooks` | Add those hooks to Claude Code's `~/.claude/settings.json`, or with `--project` to this project's `.claude/settings.json`. Events that already have one are left alone (`--dry-run` shows what it would add). `--opencode`, `--vibe`, `--codex`, `--kiro`, `--cursor` and `--hermes` set up those clients instead |

Every command takes `--db <file>` (or `OMNIMEM_DB`), and `OMNIMEM_LOG` sets the log level (`debug`, `info`, `warn`). Without either, a command uses the same database as the install it's run on: the server package's on a Linux server, otherwise the desktop app's. Only `serve`, the desktop app and `import --create` will start a new database; the others stop and say where they looked.

## Next steps

- [Configuration](configuration.md): every setting
- [RSS feeds and the knowledge base](rss-knowledge.md): passive knowledge ingestion
- [Using it from multiple machines](remote-access.md): reverse proxies, OAuth 2.1 for claude.ai, the security checklist
- [Features in depth](features.md): the lifecycle, the graveyard, experience scoring and the rest
