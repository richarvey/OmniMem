# OmniMem Documentation

Everything that used to live in one very long README, in sensible pieces. This is the index: find the page for the thing you want to understand or configure. If you haven't got OmniMem running yet, the [quick start](quick-start.md) is the page you want, and the [project README](../README.md) has the overview.

These pages describe OmniMem 7, the single Rust binary, first released as 7.0.3. 6.x's docs live on the `v6.7.x` branch.

## Getting started

| Page | What's in it |
|---|---|
| [Quick start](quick-start.md) | Installing, building from source, moving from 6.x, connecting your agent |
| [Configuration](configuration.md) | Every setting, where the desktop app and headless installs keep them, and their defaults |
| [Using it from multiple machines](remote-access.md) | Reverse proxies, the security checklist, OAuth 2.1 for claude.ai, and fixing 421 and 403 errors |
| [OmniMem over stdio](stdio.md) | `omnimem stdio`, for a client that starts its MCP servers itself, and what it runs and doesn't |
| [OmniMem Cloud](cloud.md) | Enrolling an instance that runs in your own account, and exactly what it reports |
| [Telepathy, the guide](../guides/telepathy.md) | Keeping your machines' memories in step: setting it up, a hosted instance, feeds, conflicts, and leaving |
| [Telepathy, the reference](telepathy.md) | What travels, how it merges, and what OmniMem Cloud can and can't see |
| [Reverse proxy examples](reverse-proxy.md) | Traefik and Caddy configs |

## Using OmniMem

| Page | What's in it |
|---|---|
| [Features in depth](features.md) | The memory lifecycle, the graveyard, experience scoring, deduplication, contradiction detection, the session briefing, auto-maintenance |
| [Bi-temporal memory](bitemporal.md) | When a memory was true, when OmniMem believed it, and recall's `valid_at` and `known_at` |
| [The audit log](audit-log.md) | A record of who changed what, on by default for state changes and deletes, with levels, and where to read it |
| [The skill compiler](skill-compiler.md) | Compiling experience into SKILL.md documents, the propose-and-accept gate, promoted reference material |
| [RSS feeds and the knowledge base](rss-knowledge.md) | Passive knowledge ingestion and promotion |
| [MCP tool reference](mcp-tools.md) | All 50 tools with their parameters |
| [Daydream](daydream.md) | Learning from the session logs your AI clients already keep, with secrets taken out by a scrub gate before anything is stored and every suggestion yours to accept |
| [Claude Code hooks](claude-code-hook.md) | Briefing a session at its start, stopping a known dead end before it runs, and recording what a session did |
| [The agent guide](agent-guide.md) | The long-form guidance an agent gets, which the tool descriptions point at |
| [The settings panel](settings-panel.md) | The pages at `/admin`, which the desktop app opens in your browser, page by page |

## Internals

| Page | What's in it |
|---|---|
| [Architecture](architecture.md) | The one process, the recall pipeline and the design decisions behind it |
| [Atlas evidence](atlas-evidence.md) | Each Agent Memory Atlas mark, the code that earns it, the test that fails without it, and its limits |
| [Memory types overview](memory-types.md) | The storage model all five namespaces share. One page each for [episodic](memory-episodic.md), [project](memory-project.md), [knowledge](memory-knowledge.md), [preference](memory-preference.md) and [skill](memory-skill.md) |
| [The Rust port plan](rust-port-plan.md) | How 7.0 was built, phase by phase, and what it promises to keep from 6.x |
| [The v7 change spec](v7-change-spec.md) | The Mycelium adapter that follows the port |
| [The 7.2 spec](daydream-spec.md) | Daydream and the scrub gate, as they were specified |

## Connection and deployment guides

The guides live in [../guides/](../guides/), with [an index of their own](../guides/README.md).

| Kind | Guides |
|---|---|
| Connecting an agent | [claude.ai](../guides/claude-ai.md), [Claude Code](../guides/claude-code.md), [Claude Desktop](../guides/claude-desktop.md), [Cursor](../guides/cursor.md), [GitHub Copilot](../guides/github-copilot.md), [GitLab Duo](../guides/gitlab-duo.md), [AWS Kiro](../guides/kiro.md), [Hermes Agent](../guides/hermes.md), [OpenCode](../guides/opencode.md), [Mistral Vibe](../guides/vibe.md), [Mistral](../guides/mistral.md), [Lumo](../guides/lumo.md), [OpenAI Codex CLI](../guides/codex.md) and [Open Design](../guides/open-design.md) |
| Running OmniMem somewhere | [Docker](../guides/docker.md), [macOS](../guides/omnimem-setup-macos.md), [Windows](../guides/omnimem-setup-windows.md), [Raspberry Pi](../guides/omnimem-setup-raspberry-pi.md), [AWS (Linux)](../guides/omnimem-setup-aws-linux.md), [GCP (Linux)](../guides/omnimem-setup-gcp-linux.md), [Linux with Tailscale Funnel](../guides/omnimem-setup-linux-tailscale.md) and [Linux with a Cloudflare Tunnel](../guides/omnimem-setup-linux-cloudflare.md) |
