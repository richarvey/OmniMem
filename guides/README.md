# Guides

Two kinds of guide live here. The first kind gets OmniMem running on a machine. The second connects an AI client to it. If you have neither yet, start with a machine, then come back for your client.

OmniMem speaks MCP over Streamable HTTP at `/mcp`, so anything that can use a remote MCP server can use it. On a local install the address is `http://127.0.0.1:8765/mcp`, and the desktop app's **Copy MCP URL** menu item puts it on your clipboard.

Once it's running, its settings panel is where you see what it holds:

![The settings panel's Dashboard, with memory counts, status lights and the busiest projects](../docs/images/guides/panel-dashboard.webp)

*The Dashboard, here over a made-up store. The three lights at the top right say the store, the embedding model and enrichment are all up.*

## Connecting your agent

Pick your client. Each guide starts with the quickest way in, then covers access tokens, hooks and session logs where the client has them.

| Agent | How it connects |
|-------|-----------------|
| [Claude Code](claude-code.md) | Native HTTP, access token as a header |
| [Claude Desktop](claude-desktop.md) | Through the `mcp-remote` bridge |
| [claude.ai](claude-ai.md) | OAuth 2.1, needs a public HTTPS address |
| [Cursor](cursor.md) | Native HTTP, Agent mode |
| [GitHub Copilot](github-copilot.md) | Native HTTP in VS Code, Agent mode |
| [GitLab Duo](gitlab-duo.md) | Native HTTP, no custom headers |
| [Kiro](kiro.md) | Native HTTP, access token as a header, plus hooks for the dead-end guard and briefing |
| [Hermes Agent](hermes.md) | Hooks for the dead-end guard, briefing and daydream, and OmniMem as its memory provider |
| [Lumo](lumo.md) | OAuth 2.1 over HTTPS, with a trailing slash on `/mcp/` |
| [Lumo Code](lumo-code.md) | Native HTTP, access token as a header, plus a hook for the briefing |
| [OpenCode](opencode.md) | Remote server, access token or OAuth |
| [OpenAI Codex CLI](codex.md) | Native HTTP, plus hooks for the dead-end guard and briefing |
| [Open Design](open-design.md) | OAuth 2.1 as a public client |
| [Mistral](mistral.md) | OAuth 2.1, needs a public HTTPS address that isn't Tailscale Funnel |
| [Mistral Vibe](vibe.md) | Native HTTP, plus hooks for the dead-end guard and briefing |

## Running OmniMem somewhere

On your own computer, the desktop app is the least work: macOS or Windows below. On a server, pick the guide that matches how you want to reach it from outside.

The easy way to reach any of them from outside is [OmniMem Cloud](omnimem-cloud.md): enrol the machine, switch a tunnel on in the dashboard, and it has a public HTTPS address with nothing to set up. The guides below are the self-hosted way, for when you'd rather use systems of your own.

| Where | What it uses |
|-------|--------------|
| [macOS](omnimem-setup-macos.md) | The menu bar app, from Homebrew or the DMG |
| [Windows](omnimem-setup-windows.md) | The tray app from the MSI (not signed yet) |
| [Raspberry Pi](omnimem-setup-raspberry-pi.md) | The arm64 `.deb` and its systemd service |
| [AWS](omnimem-setup-aws-linux.md) | The `.deb` or `.rpm`, with Caddy for HTTPS |
| [Google Cloud](omnimem-setup-gcp-linux.md) | The `.deb`, with Caddy for HTTPS |
| [Linux with Tailscale Funnel](omnimem-setup-linux-tailscale.md) | The `.deb`, Funnel and OAuth, for claude.ai |
| [Linux with a Cloudflare Tunnel](omnimem-setup-linux-cloudflare.md) | The `.deb`, a named tunnel on your own domain and OAuth |
| [Docker](docker.md) | The single headless image |

For everything else, start with the [quick start](../docs/quick-start.md).

## OmniMem Cloud

[Connecting to OmniMem Cloud](omnimem-cloud.md) enrols any OmniMem with the optional service: a dashboard that shows it's healthy, a public HTTPS address for claude.ai and Mistral without opening a port, and backups sealed on your machine.

## More than one machine

Run OmniMem on several machines and want them to share one memory? [Telepathy](telepathy.md) keeps them in step through OmniMem Cloud, sealed so the relay can't read it, with a hosted instance for claude.ai and Mistral if you want one.
