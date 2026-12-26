# Architecture

OmniMem 7 is one binary. In 6.x it was four containers (Valkey, the Python MCP server, a web UI and an RSS worker) and a Compose file holding them together. Now it's a single process that keeps its own database, serves MCP and the settings panel, runs the RSS scheduler and, on a desktop, draws its own tray icon. This page is for anyone who wants to know what's inside that process: the crates, the storage, how a recall is ranked, and the decisions behind it.

Nothing leaves your machine unless you ask it to. Embeddings are computed locally, and the Anthropic API is only called for the optional extras.

```mermaid
flowchart LR
    agent["AI agent<br/>Claude Code · claude.ai · Cursor · ..."]
    user["You, at the desktop"]

    subgraph omnimem["omnimem (one process)"]
        mcp["MCP server<br/>streamable HTTP at /mcp<br/>bearer token or OAuth 2.1"]
        panel["Settings panel<br/>/admin, behind its own sign-in"]
        rss["RSS scheduler"]
        enrich["Enrichment worker"]
        engine["Memory engine<br/>recall · lifecycle · skills"]
        embed["Embedder<br/>ONNX Runtime · all-MiniLM-L6-v2"]
        store[("SQLite file<br/>+ vectors held in memory")]
    end

    agent -- "MCP · :8765" --> mcp
    user --> panel
    mcp --> engine
    panel --> engine
    rss --> engine
    enrich --> engine
    engine --> embed
    engine --> store
    rss -. "optional" .-> haiku["Claude Haiku"]
    enrich -. "optional" .-> haiku
```

One embedder serves every caller. In 6.x each Python service loaded its own copy of the model, which is a daft way to spend 900 MB.

## What it answers over the network

Four things and nothing else:

| Path | What it is |
|---|---|
| `/mcp` | The MCP server, over streamable HTTP |
| The OAuth routes | Discovery, register, authorize, token, revoke and the login page, when OAuth is on |
| `/healthz` | A health check, with no sign-in |
| `/admin` | The [settings panel](settings-panel.md), behind its own sign-in. `ADMIN_PANEL=false` takes it away |

There's no `/metrics` any more, and no web UI on a port of its own. Everything the old dashboard showed lives in the settings panel. In 7.0 that panel was handed to the desktop app's window through a custom protocol and never touched a socket; from 7.1 it's the pages at `/admin`, which the desktop app opens in your browser.

## How it runs

| Command | What runs |
|---|---|
| `omnimem serve` | Headless: the engine, the enrichment worker, the RSS scheduler and the MCP server, configured by environment variables. That's what the Linux packages and the Docker image run |
| `omnimem` with no command (on a build with the `desktop` feature) | The desktop app: the same services on background threads, with the platform event loop on the main thread driving a tray or menu bar icon, whose **Settings…** item opens the settings panel. See [the settings panel](settings-panel.md) |

`serve` says what it started as it comes up:

```
… INFO omnimem_embed::engine: loading ONNX embedding model repo="sentence-transformers/all-MiniLM-L6-v2" file=onnx/model.onnx
… INFO omnimem_embed::engine: ONNX embedding model loaded dimension=384 pooling=Mean max_seq_length=256 …
… INFO omnimem_app::services: no ANTHROPIC_API_KEY or MISTRAL_API_KEY: fact extraction, query expansion and contradiction checks are off, and RSS summaries fall back to truncation
… INFO omnimem_engine::llm: enrichment worker started
… INFO omnimem_mcp::http: settings panel at /admin address=127.0.0.1:8765
```

The other commands are for moving data and poking at a store: `import` (a backup, 6.x's or 7's), `export`, `stats`, `search`, `embed` and `rss` (one ingestion cycle by hand, or `--dry-run` to see what it would fetch). `hook` answers a Claude Code hook, reading the store directly rather than over MCP; see [the hooks guide](claude-code-hook.md). The [quick start](quick-start.md#the-other-commands) lists every command.

## Crates

| Crate | Holds |
|---|---|
| `omnimem-core` | Namespaces, keys, record types, validation, the licence and provenance vocabularies, the content hash, the settings overlay every crate reads through |
| `omnimem-embed` | The ONNX engine and model resolution (local folder, Hugging Face cache, download pinned to a revision) |
| `omnimem-store` | SQLite schema and migrations, the in-memory vector matrix, filtered exact k-NN, backup import and export, the OAuth tables |
| `omnimem-engine` | The recall pipeline, dedup, contradictions, lifecycle, experience, projects and domains, lineage, chunking, dates, the skill compiler, scan and transfer, maintenance, enrichment, and daydream: importing session logs, the detectors and the suggestions |
| `omnimem-llm` | The Anthropic Messages client, with retries |
| `omnimem-mcp` | The 50 tools and their descriptions, the instructions, bearer and OAuth 2.1 auth, the Host and Origin guard |
| `omnimem-rss` | Feed fetching and parsing, summary and digest modes, the licence gate, the scheduler |
| `omnimem-scrub` | The scrub gate (7.2): gitleaks-format rules, the `RawText` and `CleanText` types that keep unscanned text from being printed or stored, fingerprints of secrets you name. No model, no network, no logging |
| `omnimem-scrub-wasm` | The same gate as a `.wasm`, for the panel's in-browser scan of an upload |
| `omnimem-transcripts` | Session logs from AI clients (7.2): one model of a session, and an adapter for each client that reads its files into it |
| `omnimem-settings` | The settings panel's pages, its routes, and the sign-in that guards them at `/admin` |
| `omnimem-app` | What the server and the desktop app share: opening the engine, running the services, the data folder, the single-instance lock |
| `omnimem-desktop` | The tray or menu bar icon, opening the settings panel, start at login |
| `omnimem` | The binary and its subcommands |

The GUI crate sits outside the workspace's default members, so a plain `cargo build` needs no GTK.

## Storage

One SQLite file in WAL mode. `feeds.yml` and the `backups/` folder live beside it.

| Install | Where the database is by default |
|---|---|
| A Linux server install | `/var/lib/omnimem/omnimem.db` |
| Everything else, `omnimem serve` included | `omnimem.db` in the desktop app's data folder |

`OMNIMEM_DB` (or `--db`) points it anywhere.

| Table | What's in it |
|---|---|
| `memories` | One row per memory. The record is a JSON object of fields, and the columns anything filters or sorts on (namespace, state, project, feed, timestamps, content hash) are generated from it and indexed. A 6.x field with no column survives an import untouched |
| `vectors` | 384 little-endian float32s per memory, the same encoding Valkey held |
| `kv` | Everything that was a non-memory Valkey key: `meta:*` hashes, recall logs, suppressed topics, caches. Expiry is enforced on read |
| `enrich_queue` | Fact extraction jobs. Durable, so a crash no longer loses one |
| `oauth_clients`, `oauth_codes`, `oauth_tokens` | OAuth state. Codes and tokens are stored as SHA-256 hashes, so a copy of the database holds nothing a client could present |
| `audit` | The [audit log](audit-log.md), one row per change |
| `transcript_sources`, `transcript_sessions`, `daydream_signals` | [Daydream](daydream.md) (7.2): where session logs are and how far each was read, one row per session read, and what the detectors found. Never the conversation itself |
| `scrub_rules`, `scrub_fingerprints` | The scrub gate (7.2): your own rule files and allowlist entries, and registered secrets as a salted SHA-256 and a length |

Keys are unchanged from 6.x (`mem:episodic:{ULID}`, `mem:project:{name}`, `mem:knowledge:{id}`, `mem:preference:{ULID}`, `mem:skill:gen:{domain}-{user}`), and the [memory type specifications](memory-types.md) document every field.

### Vector search

On start, every vector is loaded into one contiguous matrix per namespace and kept in step with writes. A query takes dot products against the rows that pass the filter (the vectors are unit length, so that's cosine similarity) and keeps the top k.

It's exact, not approximate. At OmniMem's scale (tens of thousands of memories) a full scan of a 384-dimension matrix takes a few milliseconds and gives the same answer every time, which the skill compiler and the v7 clustering rules depend on. Filters are plain SQL, so the valkey-search tag-query quirks and index drift went out with Valkey.

### Embeddings

all-MiniLM-L6-v2, 384 dimensions, run through ONNX Runtime with the same Rust tokeniser the 6.7 Python engine used. The vectors match the 6.x reference vectors to within 1e-4, so an imported store recalls the same way it did before. The model downloads into the shared Hugging Face cache on first start; `HF_HUB_OFFLINE` keeps it off the network once it's there.

## The recall pipeline

Every `recall()` runs the same steps:

```mermaid
flowchart TB
    q["query"] --> fast["abandoned fast-path<br/>keyword scan of the graveyard, no embedding"]
    fast --> embed["embed the query"]
    embed --> search["exact vector search<br/>at least 20 candidates per namespace<br/>(50 or more under a project filter)"]
    search --> filter["drop archived, deleted,<br/>out-of-project and suppressed"]
    filter --> score["multiply: surface score × recency<br/>× experience weight × date boost"]
    score --> extras["reinstate candidates<br/>contradiction warnings"]
    extras --> rank["merge namespaces, collapse facts<br/>into their sources, re-rank"]
    rank --> floor["relevance floor and weak-match flag"]
    floor --> out["top_k, then log the recall<br/>and bump the counters"]
```

The ranking formula:

```
score = similarity x surface_score x recency x experience_weight x date_boost
```

| Term | Where it comes from |
|---|---|
| Surface score | The lifecycle state: active 1.0, deprioritised 0.2 (`DEPRIORITISED_WEIGHT`), archived 0 |
| Recency | Declines steadily from the day a memory is written, reaching 0.9 at `RECENCY_DECAY_DAYS` (90), after which it loses 5% per 30 days and bottoms out at 0.3. An abandoned-approach warning never falls below 0.6 however old it is |
| Experience weight | Rewards hard-won lessons, up to 1.8x for effort 5. [Features in depth](features.md#experience-scoring) has the table |
| Date boost | Up to 1.5x, when the query mentions a date and the memory has an `event_date` close to it |

Recency means yesterday's memory outranks an identical one from three months ago. 6.x stayed at 1.0 for the first 90 days, so past them the multiplier is 0.1 lower than it was; the floor and weak band below read raw similarity, so that reorders results without dropping or flagging any.

After the formula, three rules decide what you get back:

- **Reinstate candidates.** A deprioritised memory whose reinstate hints match the query comes back as a reinstate candidate with a fixed score of 0.6.
- **The floor and the weak band.** Results whose raw similarity falls below `RECALL_MIN_SCORE` (0.15) are dropped, and ones under `RECALL_WEAK_SCORE` (0.40) are flagged `weak_match`, so `top_k` is a ceiling rather than a quota.
- **Facts fold into their sources.** When an extracted fact and its verbatim source both make the cut, the source wins.

A memory's [trust](features.md#trust) weighs on the final score too, and so does [whether it's still true](bitemporal.md).

## Design decisions that still hold

- **ULIDs** for memory keys: sortable and collision-free
- **Licence and provenance are reported, never scored on.** Landing a field and changing ranking with it are separate decisions
- **Skills are compiled deterministically.** The same source memories render a byte-identical body, so recompiles don't propose noise diffs. A golden fixture written by the 6.7.1 Python holds the Rust renderer to that
- **Skill writes are gated** behind propose and accept. Experience and graveyard writes aren't. That asymmetry is the whole point
- **Domains route, they never label memories.** A project declares its kinds of work; the memories inside don't inherit them
- **Fail closed.** A non-loopback `MCP_HOST` with no token and no OAuth refuses to start, and so does OAuth that's switched on but incomplete
- **The settings panel signs people in itself.** It sits at `/admin` beside `/mcp`, but only a panel session opens it: an MCP token or OAuth access token never does, so an agent can't reach the pages where a person approves its work. It wants HTTPS (or this machine) and a same-origin request for every change, and `ADMIN_PANEL=false` takes it off the network altogether

## Compared with 6.x

| | What |
|---|---|
| Stays the same | The 48 tool names 6.x had (7.0.12 adds a 49th, `end_validity`, and 7.2 a 50th, `submit_session_log`), parameters and defaults, the JSON they return, the vectors, skill bodies, the backup file format, skill bundles, `feeds.yml`, and every environment variable apart from the Valkey and web UI ones |
| Changed on purpose | Three things. The tool descriptions were trimmed (the `Args:` blocks duplicated the schema; the full guidance moved to `docs/agent-guide.md`). Recall scoring differs in recency, the abandoned weight and auto-suppression, all covered above. Project-namespace results carry their `tags`, which 6.x's project index never returned |
| Gone | Valkey, the Compose stack, the web UI and `/metrics` over HTTP, the SSE transport (streamable HTTP, and from 7.2 [stdio](stdio.md) for a client that starts OmniMem itself) and the PyTorch backend |

To move across, run `dump_to_file` on 6.x and import the file with `omnimem import <file>` or the settings panel's Backups page. The full port plan, with the evidence for each phase, is in [rust-port-plan.md](rust-port-plan.md).
