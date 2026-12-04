# The Settings Panel

OmniMem's settings panel is a set of web pages at `/admin`, on the same address as the MCP server: `http://127.0.0.1:8765/admin` on a desktop, `https://mcp.example.com/admin` behind a proxy. It's where you browse and tidy memories, accept what agents propose, and change settings. The desktop app opens it in your browser, and a server or a Docker container serves it the same way, so there's one panel everywhere instead of a settings panel per operating system.

To open it: on a desktop choose **Settings…** from the tray or menu bar icon, and on a server run `omnimem admin-link` and open the link it prints.

![The settings panel's Dashboard, with memory counts, status lights for the store, model and enrichment, and the busiest projects](images/guides/panel-dashboard.webp)

*The **Dashboard**, the first page you land on. The sidebar on the left leads to every other page.*

## Opening it

### On a desktop

The app (the Windows MSI, the macOS DMG or the Flatpak) puts an icon in your tray or menu bar while it runs. Its menu has:

| Item | What it does |
|---|---|
| A status line | Shows the memory count |
| **Settings…** | Opens the panel in your browser, already signed in |
| **Copy MCP URL** | Copies the server's address, for pasting into a client's config |
| **Add to Claude Desktop** and **Add to Claude Code** | Check the client's settings and add OmniMem, or switch an `omnimem` entry pointing elsewhere to this server, but never add it twice. OpenCode, Mistral Vibe, Codex and Kiro have an **Add to** item of their own, each with an **Add hooks to** item beside it |
| **Session logs** (from 7.2) | **Daydream now**, and a submenu for each AI client whose sessions are on this machine, to read them now or as each one ends. See [daydream](daydream.md) |
| **Start at login** | Starts the app when you log in |
| **Quit OmniMem** | Quits the app |

**Settings…** signs you in with a link that works once, within a minute, so there's no password to set up on your own machine. Launching the app a second time opens the panel instead of starting another server.

On GNOME without the AppIndicator extension there's no tray, so the app opens the panel as soon as it starts, with a note at the top saying what to install.

### On a server

Sign in one of two ways:

- **With a sign-in link.** Run `omnimem admin-link` on the server and open the link it prints. It works once, within five minutes. In Docker that's `docker exec <container> omnimem admin-link`.
- **With the admin password.** Set `OAUTH_ADMIN_USER` and `OAUTH_ADMIN_PASSWORD`, the same pair the OAuth login page uses (OAuth itself doesn't have to be on), and `/admin` asks for them.

The link looks like this:

```console
$ omnimem admin-link
http://127.0.0.1:8765/admin/sign-in?code=Jq7…
Open it within 5 minutes; it works once.
```

While the engine loads (and on first start, downloads the embedding model) the pages show a starting screen, then fill in.

## Who gets in

The panel is where a person accepts a skill an agent proposed, settles a contradiction and confirms what OmniMem believes, so it has to stay a person's:

- **Only a panel session opens it.** The MCP bearer token (`MCP_AUTH_TOKEN`) and OAuth access tokens are never read on `/admin`, so an agent connected over MCP can't reach the pages it would need to approve its own work.
- **Sessions live on the server**, as hashes in the store, for `ADMIN_SESSION_HOURS` (12). **Sign out**, in the footer, ends a session everywhere, and a restart keeps you signed in. The cookie is `HttpOnly`, `SameSite=Strict`, scoped to `/admin`, and `Secure` behind HTTPS.
- **Changes must come from the panel's own pages.** A form post or an htmx request has to carry `Sec-Fetch-Site: same-origin` (or, from an older browser, an `Origin` matching the server). With the strict cookie, no other site can make your browser change anything.
- **HTTPS, or this machine.** The panel accepts HTTPS directly, or through a proxy in `ADMIN_TRUSTED_PROXIES` that sets `X-Forwarded-Proto: https` or `Forwarded: proto=https`. Only `127.0.0.1` and `::1` are trusted by default. See [putting a proxy in front](reverse-proxy.md#putting-a-proxy-in-front) for the proxy settings. Direct HTTP from the same machine still works. If the network is private already (WireGuard, Tailscale, a container port published to localhost only), `ADMIN_ALLOW_HTTP=true` allows plain HTTP too.
- **Failed logins are limited** per address with the OAuth login's settings, `OAUTH_LOGIN_MAX_ATTEMPTS` (10) in `OAUTH_LOGIN_WINDOW_SECONDS` (900). The panel keeps its own count.
- **The pages run no inline script** and every response carries the same Content Security Policy, plus `X-Frame-Options: DENY` and `Referrer-Policy: same-origin`, so a sign-in link can't leak to another site in a referrer.

`ADMIN_PANEL=false` turns the panel off altogether, for an install that should only ever speak MCP. That's how OmniMem Cloud runs.

## Pages

In the order the sidebar lists them:

| Page | What it does |
|---|---|
| **Dashboard** | Namespace counts and state breakdowns, recent activity, the enrichment queue, and a version check (a marker in the sidebar, from `UPDATE_CHECK`). Counts are cached for `DASHBOARD_STATS_TTL` seconds (60) |
| **New memory** | Store a memory, with the duplicate check shown inline and the namespace defaults for licence and provenance |
| **Search** | Semantic search through the full recall pipeline, weak matches marked. **True on** and **Known on** ask what was true, or what OmniMem believed, on a day ([bi-temporal memory](bitemporal.md)). A memory's own page shows when it was true and lets you change it |
| **Unconfirmed** | Facts and preferences OmniMem concluded for itself that nothing has vouched for yet, and what daydream suggests from your session logs. You confirm the right ones and reject the wrong ones. An agent can't |
| **Contradictions** | Each pair still in dispute once, both sides side by side, with **A is current**, **B is current**, **Both stand** and **Not a contradiction** (an optional reason, and a box to deprioritise the out-of-date memory). A click is your approval and records the resolution on both memories. Above them, **Proposed by an agent** lists resolutions an agent proposed that couldn't be put to you through MCP, each with **Accept** and **Discard**. See [settling a contradiction](features.md#settling-a-contradiction) |
| **Duplicates** | Scan a namespace for near-identical clusters and archive the extras |
| **Memories** | Browse every memory with namespace, state, project, licence and provenance filters. `licence=unknown` is the queue of records nobody has classified. Rows carry deprioritise and delete actions and a recall-heat bar. **Preferences**, **Articles** and **Learned knowledge** in the sidebar are this list with a filter already set |
| A memory's own page | Full content and metadata, experience data and contradictions. Edit tags, set the licence (with an optional note) and the provenance, through the same engine as `retag`, `set_licence` and `set_provenance`, so extracted facts follow and `updated_at` isn't touched |
| **Projects** | List, create, edit and delete projects, with domain chips, a domain filter, a **Suggest** button that drafts domains from the stack and recurring tags, and bulk deprioritise and reinstate |
| **Skills** | Compiled skills with their rules, sources and load counts, plus **Pending proposals**: every stashed draft or diff, including ones an agent proposed over MCP, each with **Accept** and **Discard** (a count shows beside the Skills link while any wait; `HUMAN_APPROVAL` is on the Configuration page). **New skill** runs the same propose-and-accept gate as `compile_skill`, and refuses a domain that already has a skill (recompiles stay with the MCP tool, which shows the diff). Skills can be deleted but never edited |
| **Experience** | Effort stats, outcomes, breakthroughs and the most effortful work, with the graveyard on its own page (**Graveyard**, under it in the sidebar) |
| **RSS feeds** | Edit the reading list: URLs, topics, mode, project label, licence and skill influence scores. Upload or download `feeds.yml` whole. Every change is mirrored for the skill compiler and picked up by the scheduler. See [RSS feeds and the knowledge base](rss-knowledge.md) |
| **Suppressions** | Add and remove suppressed topics |
| **Audit log** | The log of changes (see [the audit log](audit-log.md)), newest first, filtered by key, actor, action and date. Each memory's page has a **History** section with its own rows |
| **Telemetry** | Most recalled, gone cold (no recall in `TELEMETRY_COLD_DAYS`, 60), never recalled, skills included |
| **Token overhead** | What OmniMem costs an agent's context before any tool is called (the instructions, tool schemas and deferred tool names, measured from what the server sends), plus per-tool call counts, durations and errors with a reset button. A button on the Telemetry page opens it |
| **Session logs** | [Daydream](daydream.md), from 7.2. **Daydream now** is at the top of the page, and its four tabs are described [below](#session-logs) |
| **Backups** | Create, upload (up to 100 MB), preview, restore, download and delete backups. Tick **Include RSS feeds** to put the reading list in a new backup, and **Include audit log** to put the audit log in. Restoring a backup that has an audit log adds the rows you don't have, and restoring a backup that has feeds adds the ones you don't already list (matched by URL) and leaves the rest alone. Restores go through the same path as `restore_from_file`, so every migration runs and memories are re-embedded |
| **Configuration** | Everything a headless install sets as environment variables. See [Configuration](#configuration) below |
| **Tunnel** | The WireGuard tunnel out to a server of your own, on a Linux server: how it is doing (the handshake, the traffic, or why it is down), and a box to paste a peer config into. A config is only taken where OmniMem could bring it up and a token or OAuth is set, and its keys are never shown again. See [WireGuard tunnel to your own server](remote-access.md#wireguard-tunnel-to-your-own-server) |

### Session logs

| Tab | What it does |
|---|---|
| **Sources** | Lists every client, where it keeps its sessions and what has been read, with **Read now** for each and a switch for each folder. A client with no files to read shows the lines to give its agent instead |
| **Upload** | Takes a log or a zip of them (up to `MAX_UPLOAD_MB`, 100), scans it in your browser before anything is sent and shows what the scrub gate finds, by rule and never by value, then imports it |
| **Scrub rules** | Lists the rules in force with how often each fired in the last 30 days, takes your own rule files (gitleaks' format, refused if they don't compile), allowlist entries and secrets of your own (kept as a fingerprint: only the label, length and date are ever shown), and has a box to try a piece of text against the rules, which is checked and thrown away |
| **History** | Lists the sessions read, with **Release** for one that was held and **Delete** for any |

What daydream suggests appears under **Unconfirmed**, marked as daydream's.

### Skill export and import

**Export** writes a checksummed zip of the skill, its source memories and any RSS feeds that influence its domain. **Import** takes a bundle (up to 20 MB), previews exactly what would be added, and writes only when you confirm. It's strictly additive: nothing already on the receiving side is overwritten, and a feed that's already in the reading list at most gains the influence entry it was missing.

### Downloads

Skill exports, backups and `feeds.yml` download through the browser like any other file, so they land wherever your browser puts downloads, on whichever machine you're browsing from.

## Configuration

The Configuration page edits the settings file, grouped as MCP server, the WireGuard tunnel, OAuth, the settings panel, Claude, recall, the audit log, session logs, RSS, skills, embeddings, updates, OmniMem Cloud, and the dashboard and telemetry pages. Each setting shows its default, and a note when a real environment variable is overriding it. The [configuration reference](configuration.md) lists them all.

| What | Where it goes |
|---|---|
| Ordinary settings | Validated together and written to the settings file: `omnimem.env` in the data folder on a desktop, or whichever file the server loaded (`OMNIMEM_ENV_FILE`). Nothing is written if any value is refused, and hand-written lines the page doesn't know about are kept |
| Secrets (`MCP_AUTH_TOKEN`, `OAUTH_ADMIN_PASSWORD`, `ANTHROPIC_API_KEY` and `HF_TOKEN`) | The OS keychain on a desktop: Keychain on macOS, Credential Manager on Windows, the Secret Service on Linux. A server has no keychain, so they go into the settings file beside everything else, which keeps its permissions (and is readable by its owner alone if the page creates it). Either way they're never shown again once saved. You can replace or clear them |

Two rules hold everywhere:

- **Changes apply at the next start.** OmniMem reads the file (and the keychain) before anything else runs.
- **A real environment variable always wins** over both.

### Where the file is

On a desktop it's `omnimem.env` in the data folder, beside the database, `feeds.yml` and `backups/`:

| System | Data folder |
|---|---|
| Windows | `%APPDATA%\squarecows\OmniMem\data` |
| macOS | `~/Library/Application Support/com.squarecows.OmniMem` |
| Linux | `$XDG_DATA_HOME/omnimem` |

On a Linux server the panel saves `/var/lib/omnimem/settings/omnimem.env`. The file belongs to the service user (`0600`). The old path, `/etc/omnimem/omnimem.env`, is a link to it in a directory only root can change. An upgrade carries your existing file across, including panel edits. The service can replace its settings without write access to `/etc` or the packaged defaults in `/usr/share/omnimem`. To edit by hand:

```bash
sudo -u omnimem nano /var/lib/omnimem/settings/omnimem.env
```

In the Docker image use the environment or mount your own file. Where a file is read-only the page says so, and a server configured purely by environment variables shows nothing to edit.

## Where the panel came from

From 7.0 to 7.0.9 the panel lived only in the desktop app's window, served over a private `omnimem://` scheme so no socket could reach it. That kept it safe, but a server had no panel at all. 7.1 puts it on HTTP and pays for that properly: a sign-in, server-side sessions, CSRF checks and HTTPS.

## What happened to /metrics

It went with the web UI. The numbers it exposed (memory counts, recall counters, cold and never-recalled memories, tool calls and errors) are on the Dashboard, Telemetry and Token overhead pages instead.
