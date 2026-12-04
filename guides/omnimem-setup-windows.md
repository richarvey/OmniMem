# Setting Up OmniMem on Windows

On Windows, OmniMem is a tray app. You run the installer, open it from the Start menu, and it sits down by the clock running your memory server. At the end of this page Claude Code will be connected to it. No Docker Desktop, no WSL, and no administrator rights either: it installs for you alone.

One thing to know up front: **the installer isn't signed yet.** Code-signing certificates for Windows cost real money every year, and OmniMem doesn't have one at the moment, so Windows will warn you before it runs it. The steps below show you how to get past that, and how to check you've got the genuine file first. The Mac app is signed and notarised; the Windows one will be once there's a certificate.

## Before you start

- **Windows 10 or 11 on an x64 PC.** There's no Arm build of the installer yet
- **The Microsoft Visual C++ Redistributable (x64).** Most PCs already have it, because so many apps install it. If yours doesn't, the installer says so and stops, and Step 2 covers it
- Somewhere around a few hundred MB of free RAM for the embedding model
- An Anthropic API key if you want the Claude-powered extras (optional)

## Step 1: Download the installer

Download `OmniMem-<version>-x64.msi` from the [latest release](https://code.squarecows.com/ric/omnimem/releases/latest), or use the **Windows** button on [omnimem.org](https://omnimem.org/#install).

Your browser may object first. Edge in particular says the file "isn't commonly downloaded". That's because it's unsigned and new, not because anything's wrong with it. In Edge, hover over the download, click the **…** menu, then **Keep**, then **Show more** and **Keep anyway**.

### Check it's the real thing

Because the installer isn't signed, Windows can't tell you who made it. You can check for yourself. Every file on the release has a `.sha256` file beside it holding its checksum. Download `OmniMem-<version>-x64.msi.sha256` too, then in PowerShell, in your Downloads folder:

```powershell
Get-FileHash .\OmniMem-<version>-x64.msi -Algorithm SHA256
Get-Content .\OmniMem-<version>-x64.msi.sha256
```

The long hex string from the first command should match the one at the start of the second. If it doesn't, don't run the installer. Download it again, and if it still doesn't match, [open an issue](https://code.squarecows.com/ric/omnimem/issues).

## Step 2: Run the installer

Double-click the `.msi`. This is where the unsigned bit shows up properly: Windows SmartScreen puts up a blue box saying **"Windows protected your PC"**, with only a **Don't run** button.

1. Click **More info**. The publisher shows as **Unknown publisher**, which is what unsigned means
2. Click **Run anyway**

The installer then runs without asking for an administrator, because it only installs for your account:

- The app goes into `%LOCALAPPDATA%\Programs\OmniMem`, alongside `DirectML.dll`, which ONNX Runtime needs for the embeddings (Windows' own copy can be too old)
- **OmniMem** appears in the Start menu

If it stops with a message about the Visual C++ Redistributable, OmniMem's embedding engine needs Microsoft's C++ runtime and your PC hasn't got it. Download it from Microsoft at [aka.ms/vs/17/release/vc_redist.x64.exe](https://aka.ms/vs/17/release/vc_redist.x64.exe) and run that (this one does want an administrator, and it is signed). Then run the OmniMem installer again.

## Step 3: First start

Open **OmniMem** from the Start menu. There's no window to manage: it lives in the tray as `<o>`, green brackets around a ring with a green dot in it.

Windows tucks new tray icons away, so if you can't see it, click the **^** arrow by the clock. To keep it in view, drag it out onto the taskbar, or on Windows 11 go to **Settings → Personalization → Taskbar → Other system tray icons** and switch OmniMem on.

The first time it runs, OmniMem downloads the embedding model (all-MiniLM-L6-v2) and loads it. The tray menu says it's starting while that happens. After that it reads the model from the cache and starts in a second or so.

Click the tray icon and you'll see:

| Menu item | What it does |
|---|---|
| A status line | Says whether OmniMem is running and how many memories it holds |
| **Settings…** | Opens the settings panel |
| **Copy MCP URL** | Puts `http://127.0.0.1:8765/mcp` on your clipboard for your client config |
| **Add to …** | One for each client found on this machine that doesn't have OmniMem yet: Claude Desktop, Claude Code, OpenCode, Mistral Vibe, Codex and Kiro. Does the setup for you (see below) |
| **Add hooks to …** | For OpenCode, Mistral Vibe, Codex and Kiro: adds OmniMem's dead-end guard and session briefing to that client |
| **Session logs** (from 7.2) | **Daydream now**, and a submenu for each AI client whose sessions are on this machine, to read them now or as each one ends. See [daydream](../docs/daydream.md) |
| **Start at login** | Tick it and OmniMem comes up whenever you sign in |
| **Quit OmniMem** | Stops it |

Tick **Start at login**. You want your memory there before you start work, not after you've remembered to open it.

Each **Add to** item checks the client's settings first, so OmniMem is never added twice. Once it's there the item reads **✓ In Claude Desktop** until you restart the client, and after that it drops out of the menu, since there's nothing left to do. If the client already has an `omnimem` server pointing somewhere else (your old 6.x server, say) it offers **Switch Claude Desktop here (now old-server.example)** instead, naming where it points now. If you've changed OmniMem's access token since a client was set up, the item reads **Update the token in Claude Desktop**. Restart the client afterwards so it connects. The hooks items behave the same way, ending at **✓ Hooks in Codex** and the like; each client's own guide says what its hooks do.

Only one copy runs at a time. Open OmniMem again while it's running and it opens the settings panel in your browser instead of starting a second server. A running status line with a memory count is your check that the install worked.

## Step 4: Settings

**Settings…** opens the settings panel in your browser, already signed in, with everything the old 6.x web dashboard had: memories, projects, experience and the graveyard, skills, feeds, telemetry and backups. The panel is a set of pages at `/admin` on the same address as the MCP server, so on your own machine that's `http://127.0.0.1:8765/admin`, which nothing else on your network can reach. The menu item signs you in with a link that works once, so there's no password to set up. See [the settings panel](../docs/settings-panel.md).

The **Configuration** page is where the settings live. The ones you'll most likely touch:

- **Anthropic API key**: switches on fact extraction, query expansion, contradiction checks and RSS summaries. Without it OmniMem still works: it summarises RSS by truncation and skips the Claude extras
- **Access token**: only needed if something other than this PC will connect
- **Port**: 8765 unless something else wants it

![The Configuration page's MCP server card, with the listen address, port, access token and public URL](../docs/images/guides/panel-configuration.webp)

*The **MCP server** card on the Configuration page: the port and the access token are here.*

Secrets (the API key, the access token, the OAuth password) go into Windows Credential Manager and aren't shown again once saved. Everything else is written to `omnimem.env` in the data folder. Changes apply when you restart OmniMem, and the page tells you so.

Your data lives in `%APPDATA%\squarecows\OmniMem\data`: the database, `feeds.yml` and the `backups` folder. Paste that into File Explorer's address bar to go straight there.

## Connect your AI client

For Claude Code, pick **Add to Claude Code** from the tray menu and you're done. Or by hand, with the address from **Copy MCP URL**:

```powershell
claude mcp add --transport http omnimem http://127.0.0.1:8765/mcp --scope user
```

Allow the OmniMem tools without a prompt each time, in `%USERPROFILE%\.claude\settings.json`:

```json
{
  "permissions": {
    "allow": [
      "mcp__omnimem__*"
    ]
  }
}
```

The [Claude Code hooks](../docs/claude-code-hook.md) brief every session and stop known dead ends. The installer doesn't put `omnimem.exe` on your PATH, so to install them, run it from where it's installed:

```powershell
& "$env:LOCALAPPDATA\Programs\OmniMem\omnimem.exe" install-hooks
```

The [connection guides](README.md) cover Claude Desktop, Cursor, Copilot and the rest.

## RSS feeds (optional)

Open **Settings…** and go to **RSS feeds**. Add a feed with its URL, name, topics and licence class, and OmniMem picks it up straight away. It also checks every six hours by default (**Check feeds every (hours)** on the Configuration page).

Prefer a file? The reading list is `feeds.yml` in the data folder, and the feeds page can upload and download it.

## Backups

**Settings… → Backups** creates a backup, restores one (re-embedding everything as it goes), and downloads one through your browser, so it lands wherever your browser saves files. Your agent can do the same with the `dump_to_file` tool. Backups are JSON files in the `backups` folder beside the database.

## Updating

Quit OmniMem from the tray, download the newer `.msi` and run it, SmartScreen and all. It replaces the old version in place and leaves your data alone. Then open OmniMem from the Start menu again.

## Using this PC from other machines

If a laptop or another computer should use the OmniMem on this PC, it has to listen beyond localhost. On the Configuration page:

1. Set **Listen address** to `0.0.0.0`
2. Set an **Access token**. Any long random string will do; in PowerShell, `-join ((1..32) | % { '{0:x2}' -f (Get-Random -Max 256) })` makes one
3. Restart OmniMem

OmniMem refuses to listen beyond localhost without a token or OAuth, so step 2 isn't optional. When it restarts, Windows Defender Firewall may ask whether to let OmniMem through: allow it on private networks only. Then find the PC's address with `ipconfig` (the **IPv4 Address** line), and point the other machine's client at `http://<pc-ip>:8765/mcp` with the token as a bearer header.

For anything outside your own network, put it behind HTTPS: see [remote access](../docs/remote-access.md), or the [Tailscale Funnel guide](omnimem-setup-linux-tailscale.md) for the idea.

## Coming from 6.x

1. On 6.x, call `dump_to_file` (or use the old web UI's Backups page)
2. In the new app, open **Settings… → Backups**, upload the file and restore it

Backups don't carry vectors, so every memory gets re-embedded, at roughly 8 ms each. Then change your client configs from `/sse` to `/mcp`. You can retire Docker Desktop if OmniMem was the only thing using it.

## Uninstalling

Quit OmniMem from the tray first. Then go to **Settings → Apps → Installed apps**, find **OmniMem**, and choose **Uninstall**. The uninstall removes the app but leaves your memories in `%APPDATA%\squarecows\OmniMem\data`, so a reinstall picks up where you left off. Delete that folder too if you want them gone.

## If something isn't working

- **"Windows protected your PC" with no Run button.** Click **More info** first. **Run anyway** only appears after that. If your PC is managed by work and there's still no button, your IT department has blocked unsigned apps, and there's nothing OmniMem can do about that until it's signed. The [Docker guide](docker.md) is the way round it, if Docker's allowed.
- **The installer stops about the Visual C++ Redistributable.** Install it from [Microsoft](https://aka.ms/vs/17/release/vc_redist.x64.exe), then run the OmniMem installer again.
- **No tray icon.** Look under the **^** arrow by the clock. If it's not there either, open OmniMem from the Start menu again to bring up the settings panel and see what the status says.
- **The status line says OmniMem failed.** It gives the reason. The usual suspects are the port being in use (change **Port**) or a non-local **Listen address** with no access token.
- **Port 8765 is taken.** Change **Port** on the Configuration page, restart, then use **Copy MCP URL** again so your clients get the new address.
- **The first start sits at "starting".** It's downloading the embedding model. Give it a minute on a slow connection, and check a proxy or firewall isn't blocking huggingface.co.
- **Settings doesn't open a browser.** OmniMem opens the panel in your default browser once the services are running. If nothing appears, check Windows has a default browser set, then choose **Settings…** again.
