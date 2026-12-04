# Setting Up OmniMem on macOS

On a Mac, OmniMem is a menu bar app. At the end of this page it will be sitting next to the clock running your memory server, with Claude Code connected to it. No Docker Desktop, and no `.env` file to get wrong.

With [Homebrew](https://brew.sh) it's one line, then open OmniMem from Applications:

```bash
brew install --cask richarvey/tap/omnimem
```

The rest of this page says what you'll see and what your choices are.

## Before you start

- **An Apple silicon Mac on macOS 13.4 (Ventura) or later.** There's no Intel build: the ONNX Runtime library OmniMem's embeddings run on has no prebuilt Intel macOS version, so an Intel Mac would need it compiled from source
- Somewhere around a few hundred MB of free RAM for the embedding model. Any Mac from the last several years is fine
- An Anthropic API key if you want the Claude-powered extras (optional)

## Step 1: Install the app

The quick way is Homebrew:

```bash
brew install --cask richarvey/tap/omnimem
```

That puts **OmniMem** in Applications and the `omnimem` command on your PATH. `brew upgrade --cask omnimem` fetches a newer release when there is one.

Or by hand:

1. Download `OmniMem-<version>-arm64.dmg` from the [releases page](https://code.squarecows.com/ric/omnimem/releases). The DMG is for Apple silicon Macs
2. Open it and drag **OmniMem** into **Applications**

Either way, open OmniMem from Applications. The app is signed and notarised, so macOS opens it without the "unidentified developer" nonsense.

There's no Dock icon. OmniMem lives in the menu bar as `<o>`, green brackets around a ring with a green dot in it. That's deliberate: it's a background service you glance at, not a window you manage.

## Step 2: First start

The first time it runs, OmniMem downloads the embedding model (all-MiniLM-L6-v2) and loads it. The menu bar menu says it's starting while that happens. After that it reads the model from the cache and starts in a second or so.

Click the menu bar icon and you'll see:

| Menu item | What it does |
|---|---|
| A status line | Says whether OmniMem is running and how many memories it holds |
| **Settings…** | Opens the settings panel |
| **Copy MCP URL** | Puts `http://127.0.0.1:8765/mcp` on your clipboard for your client config |
| **Add to …** | One for each client found on this machine that doesn't have OmniMem yet: Claude Desktop, Claude Code, OpenCode, Mistral Vibe, Codex and Kiro. Does the setup for you (see below) |
| **Add hooks to …** | For OpenCode, Mistral Vibe, Codex and Kiro: adds OmniMem's dead-end guard and session briefing to that client |
| **Session logs** (from 7.2) | **Daydream now**, and a submenu for each AI client whose sessions are on this machine, to read them now or as each one ends. See [daydream](../docs/daydream.md) |
| **Start at login** | Tick it and OmniMem comes up whenever you log in |
| **Quit OmniMem** | Stops it |

Tick **Start at login**. You want your memory there before you start work, not after you've remembered to open it.

Each **Add to** item checks the client's settings first, so OmniMem is never added twice. Once it's there the item reads **✓ In Claude Desktop** until you restart the client, and after that it drops out of the menu, since there's nothing left to do. If the client already has an `omnimem` server pointing somewhere else (your old 6.x server, say) it offers **Switch Claude Desktop here (now old-server.example)** instead, naming where it points now. If you've changed OmniMem's access token since a client was set up, the item reads **Update the token in Claude Desktop**. Restart the client afterwards so it connects. The hooks items behave the same way, ending at **✓ Hooks in Codex** and the like; each client's own guide says what its hooks do.

Only one copy runs at a time. Open OmniMem again while it's running and it opens the settings panel in your browser instead of starting a second server.

## Step 3: Settings

**Settings…** opens the settings panel in your browser, already signed in, with everything the old 6.x web dashboard had: memories, projects, experience and the graveyard, skills, feeds, telemetry and backups. The panel is a set of pages at `/admin` on the same address as the MCP server, so on your own machine that's `http://127.0.0.1:8765/admin`, which nothing else on your network can reach. The menu item signs you in with a link that works once, so there's no password to set up. See [the settings panel](../docs/settings-panel.md).

The **Configuration** page is where the settings live. The ones you'll most likely touch:

- **Anthropic API key**: switches on fact extraction, query expansion, contradiction checks and RSS summaries. Without it OmniMem still works: it summarises RSS by truncation and skips the Claude extras
- **Access token**: only needed if something other than this Mac will connect
- **Port**: 8765 unless something else wants it

![The Configuration page's MCP server card, with the listen address, port, access token and public URL](../docs/images/guides/panel-configuration.webp)

*The **MCP server** card on the Configuration page: the port and the access token are here.*

Secrets (the API key, the access token, the OAuth password) go into your macOS Keychain and aren't shown again once saved. Everything else is written to `omnimem.env` in the data folder. Changes apply when you restart OmniMem, and the page tells you so.

Your data lives in `~/Library/Application Support/com.squarecows.OmniMem`: the database, `feeds.yml` and the `backups` folder.

## Step 4: Check it's running

The status line at the top of the menu bar menu tells you, with the memory count. From a terminal:

```bash
curl http://127.0.0.1:8765/healthz
```

That should answer `{"status": "ok"}`.

## Connect your AI client

For Claude Code, pick **Add to Claude Code** from the menu bar menu and you're done. Or by hand, with the address from **Copy MCP URL**:

```bash
claude mcp add --transport http omnimem http://127.0.0.1:8765/mcp --scope user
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

The [connection guides](README.md) cover Claude Desktop, Cursor, Copilot and the rest.

The [Claude Code hooks](../docs/claude-code-hook.md) brief every session and stop known dead ends. With Homebrew, `omnimem` is on your PATH:

```bash
omnimem install-hooks
```

From the DMG it isn't, so run it from inside the app:

```bash
/Applications/OmniMem.app/Contents/MacOS/omnimem install-hooks
```

## RSS feeds (optional)

Open **Settings…** and go to **RSS feeds**. Add a feed with its URL, name, topics and licence class, and OmniMem picks it up straight away. It also checks every six hours by default (**Check feeds every (hours)** on the Configuration page).

Prefer a file? The reading list is `feeds.yml` in the data folder, and the feeds page can upload and download it.

## Backups

**Settings… → Backups** creates a backup, restores one (re-embedding everything as it goes), and downloads one through your browser, so it lands wherever your browser saves files. Your agent can do the same with the `dump_to_file` tool. Backups are JSON files in the `backups` folder beside the database.

## Updating

With Homebrew:

```bash
brew upgrade --cask omnimem
```

From the DMG: quit OmniMem from the menu bar, download the newer `.dmg`, and drag **OmniMem** to Applications again, replacing the old one. Then open it. Either way your memories are left alone, and the database migrates itself on start.

## Using the Mac from other machines

If a laptop or another computer should use the OmniMem on this Mac, it has to listen beyond localhost. On the Configuration page:

1. Set **Listen address** to `0.0.0.0`
2. Set an **Access token** (generate one with `openssl rand -hex 32`)
3. Restart OmniMem

OmniMem refuses to listen beyond localhost without a token or OAuth, so step 2 isn't optional. Then find the Mac's address:

```bash
ipconfig getifaddr en0
```

Point the other machine's client at `http://<mac-ip>:8765/mcp` with the token as a bearer header. For anything outside your own network, put it behind HTTPS: see [remote access](../docs/remote-access.md), or the [Tailscale Funnel guide](omnimem-setup-linux-tailscale.md) for the idea.

## A Mac mini as a headless server

If the Mac is a server in a cupboard and nobody's logged in, the menu bar app is the wrong shape, because it runs in your login session. Run the Docker image instead: see [Running OmniMem in Docker](docker.md). The headless `.deb`, `.rpm` and tarball are Linux only.

## Coming from 6.x

1. On 6.x, call `dump_to_file` (or use the old web UI's Backups page)
2. In the new app, open **Settings… → Backups**, upload the file and restore it

Backups don't carry vectors, so every memory gets re-embedded, at roughly 8 ms each. Then change your client configs from `/sse` to `/mcp`. You can retire Docker Desktop if OmniMem was the only thing using it.

## If something isn't working

- **No menu bar icon.** On a Mac with a crowded menu bar, macOS hides icons that don't fit, and a notch doesn't help. Quit a few other menu bar apps, or open OmniMem again from Applications to bring up the settings panel.
- **The status line says OmniMem failed.** It gives the reason. The usual suspects are the port being in use (change **Port**) or a non-local **Listen address** with no access token.
- **Port 8765 is taken.** Change **Port** on the Configuration page, restart, then use **Copy MCP URL** again so your clients get the new address.
- **The first start sits at "starting".** It's downloading the embedding model. Give it a minute on a slow connection.
