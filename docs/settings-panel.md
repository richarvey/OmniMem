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
- **HTTPS, or this machine.** The panel accepts HTTPS directly, or through a proxy in `ADMIN_TRUSTED_PROXIES` that sets `X-Forwarded-Proto: https` or `Forwarded: proto=https`. Only `127.0.0.1` and `::1` are trusted by default. See [putting a proxy in front](reverse-proxy.md#putting-a-proxy-in-front) for the proxy settings. Direct HTTP from the same machine still works, but not through OmniMem Cloud's tunnel: `cloudflared` hands requests over on loopback, yet they arrive on a listener of the tunnel's own and are never taken for this machine, so through the tunnel the panel needs HTTPS at Cloudflare's end, as the tunnel's own name always has. If the network is private already (WireGuard, Tailscale, a container port published to localhost only), `ADMIN_ALLOW_HTTP=true` allows plain HTTP too.
- **Failed logins are limited** per address with the OAuth login's settings, `OAUTH_LOGIN_MAX_ATTEMPTS` (10) in `OAUTH_LOGIN_WINDOW_SECONDS` (900). The panel keeps its own count.
- **The pages run no inline script** and every response carries the same Content Security Policy, plus `X-Frame-Options: DENY` and `Referrer-Policy: same-origin`, so a sign-in link can't leak to another site in a referrer.

`ADMIN_PANEL=false` turns the panel off altogether, for an install that should only ever speak MCP. That's how OmniMem Cloud runs.

## Pages

In the order the sidebar lists them:

| Page | What it does |
|---|---|
| **Dashboard** | What needs your attention, memories added by week, namespace counts and state breakdowns, the busiest projects, experience, article intake, daydream, recent activity, the enrichment queue, and a version check (a marker in the sidebar, from `UPDATE_CHECK`). Counts are cached for `DASHBOARD_STATS_TTL` seconds (60) |
| **New memory** | Store a memory, with the duplicate check shown inline and the namespace defaults for licence and provenance |
| **Search** | Semantic search through the full recall pipeline, weak matches marked. **True on** and **Known on** ask what was true, or what OmniMem believed, on a day ([bi-temporal memory](bitemporal.md)). A memory's own page shows when it was true and lets you change it |
| **Unconfirmed** | Facts and preferences OmniMem concluded for itself that nothing has vouched for yet, and what daydream suggests from your session logs. You confirm the right ones and reject the wrong ones. An agent can't |
| **Contradictions** | Each pair still in dispute once, both sides side by side, with **A is current**, **B is current**, **Both stand** and **Not a contradiction** (an optional reason, and a box to deprioritise the out-of-date memory). A click is your approval and records the resolution on both memories. Above them, **Proposed by an agent** lists resolutions an agent proposed that couldn't be put to you through MCP, each with **Accept** and **Discard**. See [settling a contradiction](features.md#settling-a-contradiction) |
| **Duplicates** | Scan a namespace for near-identical clusters and archive the extras |
| **Memories** | Browse every memory with namespace, state, project, licence and provenance filters. `licence=unknown` is the queue of records nobody has classified. Rows carry deprioritise and delete actions and a recall-heat bar. **Preferences**, **Articles** and **Learned knowledge** in the sidebar are this list with a filter already set |
| A memory's own page | Full content and metadata, experience data and contradictions. Edit tags, set the licence (with an optional note) and the provenance, through the same engine as `retag`, `set_licence` and `set_provenance`, so extracted facts follow and `updated_at` isn't touched |
| **Projects** | List, create, edit and delete projects, with domain chips, a domain filter, a **Suggest** button that drafts domains from the stack and recurring tags, and bulk deprioritise and reinstate |
| **Skills** | Compiled skills with their rules, sources and load counts, plus **Pending proposals**: every stashed draft or diff, including ones an agent proposed over MCP, each with **Accept** and **Discard** (a count shows beside the Skills link while any wait; `HUMAN_APPROVAL` is on the Configuration page). **New skill** runs the same propose-and-accept gate as `compile_skill`, and refuses a domain that already has a skill (recompiles stay with the MCP tool, which shows the diff). Skills can be deleted but never edited |
| **Daydream** | What OmniMem has learned from your agents' session logs, and everything that decides what it may read. See [below](#daydream) |
| **Experience** | How attempts ended (one bar, each part a link to its memories) and how hard they were (a column for each effort from 1 to 5, split by how it ended), then breakthroughs and the most effortful work, with the graveyard on its own page (**Graveyard**, under it in the sidebar) |
| **RSS feeds** | Edit the reading list: URLs, topics, mode, project label, licence and skill influence scores. Upload or download `feeds.yml` whole. Every change is mirrored for the skill compiler and picked up by the scheduler. See [RSS feeds and the knowledge base](rss-knowledge.md) |
| **Suppressions** | Add and remove suppressed topics |
| **Audit log** | The log of changes (see [the audit log](audit-log.md)), newest first, filtered by key, actor, action and date. Each memory's page has a **History** section with its own rows |
| **Telemetry** | Two tabs. **Recall**: how much of the store recall reaches (recalled lately, gone cold, never recalled, as one bar), then the most recalled with a bar each, what has gone cold (no recall in `TELEMETRY_COLD_DAYS`, 60) and what has never been recalled, skills included. **Token overhead**: what OmniMem costs an agent's context before any tool is called (the instructions, tool definitions and deferred tool names, measured from what the server sends, as shares of one bar), then calls, time, tokens and errors for each tool with a reset button |
| **Backups** | Create, upload (up to 100 MB), preview, restore, download and delete the backups kept on this machine. Tick **Include RSS feeds** to put the reading list in a new backup, and **Include audit log** to put the audit log in. Restoring a backup that has an audit log adds the rows you don't have, and restoring a backup that has feeds adds the ones you don't already list (matched by URL) and leaves the rest alone. Restores go through the same path as `restore_from_file`, so every migration runs and memories are re-embedded |
| **Configuration** | Everything a headless install sets as environment variables, with a box to find a setting by its name or what it does. See [Configuration](#configuration) below |

**Daydream** sits under Memory, after Skills: [daydream](daydream.md), from 7.2, with **Daydream now** at the top of the page. Its tabs are described [below](#daydream).

### Cloud

Three more pages appear in a **Cloud** section of the sidebar once the instance is enrolled with [OmniMem Cloud](cloud.md) (`omnimem cloud enrol <code>`), within a few seconds and without a restart. An instance that isn't enrolled has no Cloud section, and nothing about OmniMem Cloud on any page.

Under them is a link, **OmniMem Cloud**, which opens this instance's own page on the OmniMem Cloud dashboard in a new tab (`https://omnimem.cloud/app/instance?id=<its id>`). You sign in to the dashboard there as usual: the panel hands it nothing but the instance's id, in the address.

| Page | What it does |
|---|---|
| **Cloud backups** | The backups OmniMem Cloud holds for the account: how many, how long ago the newest was made and what it holds, what they come to, and when the oldest goes; a chart with a column a day, so a day with no backup shows; and the list, each to restore (with its settings, if you tick the box), download still sealed, or delete. Before there is a backup key the page offers to make one or to take one from a recovery code, and shows the code once. **Back up now** and **Show the recovery code** are at the top |
| **Telepathy** | Everything `omnimem telepathy` does, for an instance with no shell, such as a hosted one. Before joining: join by pairing (type the code another machine shows) or with the recovery code, each with **Keep only the sync key** (ticked on an instance with a name under omnimem.cloud). Joined: the group and whether telepathy is on there, how far this machine has read and what is waiting to go, why it stopped if it did, the machines with when each last sent and read, the conflicts waiting with links to where they are settled, and who fetches the group's feeds (with a warning when nobody does); **Sync now**, at the top, sends what is waiting and reads what the group has straight away, says how many changes went each way (or why it couldn't), and the page keeps how the last one went; **Add a machine** shows a pairing code once, and **Leave telepathy** stops it and keeps every memory. And what OmniMem Cloud can and can't see. See [Telepathy](../guides/telepathy.md) |
| **Tunnel** | OmniMem Cloud's tunnel: off, starting, connected, or in trouble with the reason, the name it is reached by, and which `cloudflared` runs it (and whether OmniMem downloaded it). Below that, whether a tunnel is offered or this instance has stopped asking (`CLOUD_TUNNEL`). Nothing to set here: the tunnel is switched on and off in the OmniMem Cloud dashboard. See [A tunnel from the dashboard](cloud.md#a-tunnel-from-the-dashboard) |

### Daydream

| Tab | What it does |
|---|---|
| **Overview** | Sessions read, the ones something was noticed in, suggestions made and how many you have confirmed, each a link to what it counts; sessions by week; what was noticed and why calls failed; where the suggestions stand; what the scrub gate took out; and the sessions by client and by project |
| **Sessions** | The sessions read, filtered by client, project, what was found and what is held, with **Release** for one that was held and **Delete** for any. Each opens a page of its own: a strip of its turns, what was noticed at which turn, what the gate took out by rule, and the suggestions it counted towards |
| **Sources** | A card for each client whose sessions are on this machine, with **Read now** and a switch for each folder. A client with no files to read opens to the lines to give its agent, and the clients that aren't here are folded away |
| **Upload** | Takes a log or a zip of them (up to `MAX_UPLOAD_MB`, 100), scans it in your browser before anything is sent and shows what the scrub gate finds, by rule and never by value, then imports it |
| **Scrub rules** | Lists the rules that took something out in the last 30 days and every rule in force, takes your own rule files (gitleaks' format, refused if they don't compile), allowlist entries and secrets of your own (kept as a fingerprint: only the label, length and date are ever shown), and has a box to try a piece of text against the rules, which is checked and thrown away |

What daydream suggests appears under **Unconfirmed**, in a group of its own, and a suggested memory's page lists the sessions it was seen in.

### Skill export and import

**Export** writes a checksummed zip of the skill, its source memories and any RSS feeds that influence its domain. **Import** takes a bundle (up to 20 MB), previews exactly what would be added, and writes only when you confirm. It's strictly additive: nothing already on the receiving side is overwritten, and a feed that's already in the reading list at most gains the influence entry it was missing.

### Downloads

Skill exports, backups and `feeds.yml` download through the browser like any other file, so they land wherever your browser puts downloads, on whichever machine you're browsing from.

## Configuration

The Configuration page edits the settings file, grouped as MCP server, OAuth, the settings panel, Claude, recall, the audit log, session logs, RSS, skills, embeddings, updates, OmniMem Cloud, and the dashboard and telemetry pages. Each setting shows its default, and a note when a real environment variable is overriding it. The [configuration reference](configuration.md) lists them all.

In the Flatpak the page starts with **Use omnimem in a terminal**: a line to paste once that writes a small `~/.local/bin/omnimem` script, so the command works in a terminal as it does with every other install. See [the omnimem command, from the Flatpak](quick-start.md#the-omnimem-command-from-the-flatpak).

| What | Where it goes |
|---|---|
| Ordinary settings | Validated together and written to the settings file: `omnimem.env` in the data folder on a desktop, or whichever file the server loaded (`OMNIMEM_ENV_FILE`). Nothing is written if any value is refused, and hand-written lines the page doesn't know about are kept |
| Secrets (`MCP_AUTH_TOKEN`, `OAUTH_ADMIN_PASSWORD`, `ANTHROPIC_API_KEY`, `MISTRAL_API_KEY` and `HF_TOKEN`) | The OS keychain on a desktop: Keychain on macOS, Credential Manager on Windows, the Secret Service on Linux. A server has no keychain, so they go into the settings file beside everything else, which keeps its permissions (and is readable by its owner alone if the page creates it). Either way they're never shown again once saved. You can replace or clear them |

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
