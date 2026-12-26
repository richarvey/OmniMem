# Configuration

OmniMem runs with no configuration at all: it listens on `127.0.0.1:8765`, keeps everything local, and leaves the Claude Haiku features off until you give it an API key. This page lists every setting you can change, with its default.

Change a setting on the settings panel's **Configuration** page, in `omnimem.env`, or as an environment variable. Whichever you use, it applies the next time OmniMem starts.

## Where settings live

| Install | Ordinary settings | Secrets |
|---|---|---|
| The desktop app | `omnimem.env` in the [data folder](quick-start.md#install-the-desktop-app) | Your operating system's keychain: Keychain on macOS, Credential Manager on Windows, the Secret Service on Linux |
| A server (`omnimem serve`, the packages, the Docker image) | Environment variables, and a settings file if there is one | The settings file it loaded, if OmniMem may write it |

The secrets are these four. Once saved they are never shown again:

- `MCP_AUTH_TOKEN`
- `OAUTH_ADMIN_PASSWORD`
- `ANTHROPIC_API_KEY`
- `HF_TOKEN`

### The Configuration page

The settings panel has a **Configuration** page: **Settings… → Configuration** on a desktop, `/admin/configuration` on a server ([the settings panel](settings-panel.md) says how to open it). It saves to the places in the table above.

![The Configuration page's MCP server card, with fields for the listen address, port, access token and public URL](images/guides/panel-configuration.webp)

*The **MCP server** card: the listen address, the port, the **Access token** (`MCP_AUTH_TOKEN`) and the public URL.*

Changes apply the next time OmniMem starts, and the page tells you so. Anything the page doesn't list can still go in `omnimem.env` by hand: the page keeps lines it doesn't recognise.

### The settings file

Headless installs (`omnimem serve`, the packages, the Docker image) read environment variables, and a settings file if there is one. OmniMem looks for it in this order:

1. The file `OMNIMEM_ENV_FILE` names. The service unit uses `/var/lib/omnimem/settings/omnimem.env`. A file named explicitly that can't be read stops OmniMem starting.
2. `/etc/omnimem/omnimem.env` on Linux. The packages make this a link to the service's file.
3. `omnimem.env` in the desktop app's data folder.

The packages' file, `/etc/omnimem/omnimem.env`, lists every setting on this page with the unused ones commented out. [`.env.example`](../.env.example) in the repo is the same list.

OmniMem reads the file itself rather than through systemd, so a comment can follow a value:

```bash
MCP_PORT=8765  # the default
```

Quote a value that itself holds ` #`.

Run commands as the service user to use the same private settings and database:

```bash
sudo -u omnimem omnimem stats
```

### What wins, and how values are read

A real environment variable wins, on every kind of install. If `MCP_PORT` is set in the environment, the desktop app uses it over whatever the Configuration page saved, and the page points that out.

Flags accept `true`, `1` or `yes` (any case). Anything else, or leaving it unset, means off. A number that doesn't parse is logged and the default is used.

## The database

| Setting | Default | What it does |
|---|---|---|
| `OMNIMEM_DB` | `/var/lib/omnimem/omnimem.db` on Linux where the server package is installed, otherwise `omnimem.db` in the desktop app's data folder | The SQLite database. `feeds.yml` and `backups/` default to the folder it's in. Also available as `--db` on every command. Only `serve`, the desktop app and `import --create` start a new one; every other command stops and says where it looked |
| `OMNIMEM_ENV_FILE` | *(unset)* | The settings file to read, as [above](#the-settings-file). Set it in the environment, not in the file |
| `OMNIMEM_LOG` | `info` for `serve` and the desktop app, `warn` for the other commands | Log level or filter, such as `debug` or `omnimem_mcp=debug,info` |

## MCP server

| Setting | Default | What it does |
|---|---|---|
| `MCP_HOST` | `127.0.0.1` | Address to listen on. Anything other than loopback needs `MCP_AUTH_TOKEN` or OAuth, or OmniMem refuses to start. Use `0.0.0.0` inside Docker |
| `MCP_PORT` | `8765` | Port. Clients connect to `http://address:port/mcp`, or `https://` with `MCP_ACME_DOMAIN` or `MCP_TLS_CERT` |
| `MCP_AUTH_TOKEN` | *(unset)* | A shared bearer token clients send as `Authorization: Bearer <token>`. Compared in constant time. Works alongside OAuth |
| `MCP_PUBLIC_URL` | *(unset)* | Where clients reach OmniMem through a proxy or tunnel, comma separated for more than one. Their hosts and origins are trusted automatically. It only names addresses, so `*` here trusts nothing: use `MCP_ALLOWED_HOSTS=*` to accept any host. With OAuth on, `OAUTH_BASE_URL` does this job too |
| `MCP_ALLOWED_HOSTS` | *(unset)* | Extra `Host` headers to accept, comma separated, on top of localhost, the bind address and the hosts of `MCP_PUBLIC_URL` and `OAUTH_BASE_URL`. A host without a port matches any port, `host:port` only that one, `*.example.com` any name under example.com, and `*` allows any host. A host that isn't allowed gets `421 Misdirected Request`, before any token check |
| `MCP_ALLOWED_ORIGINS` | *(unset)* | Extra browser origins (`scheme://host[:port]`) to accept on `/mcp` and the login page, comma separated, and `*` for any. Mistral's Le Chat needs `https://chat.mistral.ai` |
| `MCP_TLS_CERT` | *(unset)* | A PEM file holding the server's certificate, then any intermediates. Set with `MCP_TLS_KEY` and the port answers HTTPS and not HTTP, for a server with no proxy in front. The files are checked every minute, so a renewed certificate is served without a restart. See [HTTPS without a proxy](reverse-proxy.md#https-without-a-proxy) |
| `MCP_TLS_KEY` | *(unset)* | The certificate's private key, a PEM file. Set both or neither: one without the other refuses to start |
| `MCP_ACME_DOMAIN` | *(unset)* | The DNS name OmniMem fetches its own certificate for, from Let's Encrypt, comma separated for more than one. The port then answers HTTPS and not HTTP, and the name is accepted as a `Host` without listing it anywhere else. Let's Encrypt checks the name by connecting to it on port 443, so that port has to reach OmniMem, at first and at every renewal. Setting this agrees to the certificate authority's terms. Not with `MCP_TLS_CERT`, and no wildcards. See [HTTPS without a proxy](reverse-proxy.md#https-without-a-proxy) |
| `MCP_ACME_EMAIL` | *(unset)* | Where the certificate authority writes to about the certificate. Optional |
| `MCP_ACME_DIRECTORY` | Let's Encrypt | The certificate authority's ACME directory URL, or `staging` for Let's Encrypt's test certificates, which no client trusts but which don't count towards its rate limits |
| `MCP_ACME_ROOT` | *(unset)* | A PEM file holding the root certificate of an authority of your own (step-ca, say), trusted when talking to `MCP_ACME_DIRECTORY` |

See [remote access](remote-access.md) for putting OmniMem behind a reverse proxy, and what 421 and 403 errors mean.

## OAuth

For claude.ai and other clients that sign in rather than send a token. The admin username and password also sign you in to the [settings panel](settings-panel.md), whether or not OAuth is on.

| Setting | Default | What it does |
|---|---|---|
| `OAUTH_ENABLED` | off | Turn on the OAuth 2.1 authorisation server. If it's on but the three settings below aren't all set, OmniMem refuses to start and says which is missing |
| `OAUTH_BASE_URL` | *(unset)* | The address clients reach OmniMem at, such as `https://mcp.example.com`. Must be https, except for localhost. List several, comma separated, and each request is answered with the one whose host it was made to (the first answers any other), so one server can sign clients in over a Tailscale name and a Cloudflare one at once. `*` answers any host `MCP_ALLOWED_HOSTS` lets in, with its own address. Listed hosts and origins are trusted; `*` trusts none |
| `OAUTH_ADMIN_USER` | *(unset)* | The username the OAuth login page and the settings panel ask for |
| `OAUTH_ADMIN_PASSWORD` | *(unset)* | The password they ask for. Without the pair, the settings panel opens through sign-in links only |
| `OAUTH_REFRESH_MAX_DAYS` | `30` | How long a client stays signed in, however often it refreshes. 1 to 90 |
| `OAUTH_REFRESH_GRACE_SECONDS` | `120` | How long a replaced refresh token keeps working, returning the same new tokens, so clients refreshing at once (claude.ai does) aren't signed out. Up to 3600; `0` makes refresh tokens strictly single use |
| `OAUTH_LOGIN_MAX_ATTEMPTS` | `10` | Failed logins from one address before the login page refuses it for a while. `0` turns the limit off. The settings panel's login uses the same number, with its own count |
| `OAUTH_LOGIN_WINDOW_SECONDS` | `900` | How long a failed login counts towards that limit |

Clients, codes and tokens are kept in the database, so a restart keeps clients signed in. Each code and token is bound to the advertised MCP URL for its host. [Staying signed in](remote-access.md#staying-signed-in) covers rotation and upgrading from older tokens.

## Settings panel

The pages at `/admin`. See [the settings panel](settings-panel.md) for how sign-in works.

| Setting | Default | What it does |
|---|---|---|
| `ADMIN_PANEL` | `true` | Serve the settings panel at `/admin`. `false` leaves the HTTP surface as `/mcp`, the OAuth routes and `/healthz`, as OmniMem Cloud runs it. Turning it off from the panel closes the panel, so change it back in the settings file |
| `ADMIN_SESSION_HOURS` | `12` | How long a browser stays signed in to the panel. 1 to 2160 |
| `ADMIN_ALLOW_HTTP` | off | Open the panel over plain HTTP to other machines. It normally needs HTTPS (direct or through a trusted proxy) or a browser on the same machine. For a network that's private already, such as WireGuard, Tailscale or a container port published to localhost only |
| `ADMIN_TRUSTED_PROXIES` | `127.0.0.1,::1` | Comma-separated IP addresses of the proxies that connect directly to OmniMem. Only these peers may report HTTPS using `X-Forwarded-Proto` or `Forwarded`. An explicit list replaces the default. Configure the proxy to strip incoming forwarding headers and report the browser's protocol itself. OmniMem Cloud's tunnel needn't be listed: it has a listener of its own, and what arrives on it is never taken for this machine |
| `DASHBOARD_STATS_TTL` | `60` | Seconds the dashboard caches its counts. `0` recounts on every visit |
| `TELEMETRY_COLD_DAYS` | `60` | Days without a recall before the **Telemetry** page calls a memory gone cold |

## Language models

Everything here is optional. Without a key, OmniMem stores memories as written, recalls with the original query, confirms nothing as a contradiction, and truncates RSS articles instead of summarising them.

Claude Haiku is the default for all four features. Any of them can use Mistral instead: put `mistral:` in front of the model's name, as in `FACT_EXTRACTION_MODEL=mistral:mistral-small-latest`, and set `MISTRAL_API_KEY`. Each setting is read on its own, so you can run fact extraction on Mistral and leave contradiction checks on Claude, or the other way round. A setting whose provider has no key leaves that feature off, and the log says so at start. A bare name, or one starting `anthropic:`, goes to Anthropic. Mistral's names are the ones its API takes (`mistral-small-latest`, `mistral-large`), and a Mistral name without the prefix is sent to Anthropic, which refuses it.

Whichever provider you pick sees the text it's asked about: the memory being split into facts, the recall query, the two memories being compared, the article being summarised.

| Setting | Default | What it does |
|---|---|---|
| `ANTHROPIC_API_KEY` | *(unset)* | Turns on fact extraction, query expansion, contradiction checks and RSS summaries with Claude |
| `ANTHROPIC_BASE_URL` | `https://api.anthropic.com` | A different Messages API endpoint, such as a proxy |
| `MISTRAL_API_KEY` | *(unset)* | For every model setting that starts `mistral:`. Kept in the keychain on the desktop, like the Anthropic key |
| `MISTRAL_BASE_URL` | `https://api.mistral.ai` | A different chat completions endpoint, such as a proxy |
| `INGEST_MODE` | `full` | `full` stores a memory as written, then extracts atomic facts in the background (facts go to the knowledge namespace, preferences to the preference namespace). `raw` stores it and extracts nothing. Falls back to raw with no key for the fact extraction model |
| `ENRICHMENT_BATCH_MODE` | off | Send a whole `remember_document()` to one extraction call instead of one per chunk. Faster for big documents, with a bigger prompt |
| `FACT_EXTRACTION_MODEL` | `claude-haiku-5-5` | Model for fact extraction, and for daydream's rewording when `DAYDREAM_LLM` is on |
| `RECALL_EXPAND_QUERIES` | off | Rephrase every recall query with the query expansion model and merge the results, unless a call says otherwise. Without a key for that model recall searches the original query alone, and the log says so once |
| `RECALL_EXPAND_COUNT` | `3` | Variants per expanded query, 1 to 10 |
| `QUERY_EXPANSION_MODEL` | `claude-haiku-5-5` | Model for query expansion |
| `CONTRADICTION_MODEL` | `claude-haiku-5-5` | Model for the second tier of `check_contradictions()`, which confirms or rejects a pair the similarity check flagged |
| `RSS_SUMMARY_MODEL` | `claude-haiku-5-5` | Model for RSS article summaries and for splitting digest feeds into their items |

## Recall and maintenance

| Setting | Default | What it does |
|---|---|---|
| `MEMORY_RECALL_TOP_K` | `5` | Default number of recall results. A ceiling, not a target |
| `RECALL_MIN_SCORE` | `0.15` | Relevance floor on raw similarity. Anything below it is left out, so a short or empty result is a real answer. Abandoned-approach warnings and reinstate candidates are exempt. `0` keeps everything |
| `RECALL_WEAK_SCORE` | `0.40` | Results whose raw similarity is above the floor but below this come back marked `weak_match`: read them, don't build on them. With all-MiniLM-L6-v2, unrelated sentences that share a few words can reach the high 0.3s, so the band stops there (0.35 before 7.0.9). `0` turns the marker off |
| `RECALL_EXPERIENCE_SPAN` | `0` | How experience weight (from `record_experience`) moves a recall score. At `0` the score is multiplied by the weight, as in 6.x, so a weight of 1.8 lets a loose match at 0.45 (0.81) beat a close one at 0.75. Above `0` the weight is added instead, as `(weight - 1) × span`: with `0.05`, the strongest weight (2.0) is worth 0.05 of similarity and 1.8 is worth 0.04, enough to break a near-tie but not to outrank a clearly better match. Embedding models with a narrow score spread, such as bge-small-en-v1.5, need this most |
| `RECENCY_DECAY_DAYS` | `90` | Where the gentle decay ends and the steeper one begins. Recency declines from day one, reaching 0.9 here, then 5% per 30 days down to a 0.3 floor. 6.x stayed at 1.0 until here, so past it the multiplier is 0.1 lower than it was. The floor and weak band read raw similarity, so they don't move with it |
| `GRAVEYARD_SCOPE` | `project` | Whose dead ends warn. `project` keeps a `recall` or `recall_index` with a project filter, and the Claude Code hook, to dead ends recorded on that project (plus any recorded with no project). A recall with no project filter still sees them all, and so does `warn_if_abandoned`, which takes no project. `all` warns about any project's dead end and names the project it came from |
| `DEPRIORITISED_WEIGHT` | `0.2` | How much a deprioritised memory still counts |
| `TRUST_ENRICHMENT` | `candidate` | What a fact or preference the enrichment worker extracts from a memory starts as. `candidate` waits for a person to confirm it; `accepted` is your standing decision that extractions are believed from the start. Only new extractions follow it: to confirm ones already stored, see [trust](features.md#trust) |
| `TRUST_CANDIDATE_WEIGHT` | `0.9` | How much an extracted fact or preference no person has confirmed (trust `candidate`) counts in recall. A multiplier on the final score, about what 90 days of recency costs; the relevance floor reads raw similarity, so nothing drops out. `1.0` ranks them like any other. See [trust](features.md#trust) |
| `TRUST_DISPUTED_WEIGHT` | `0.8` | The same for a memory in an open contradiction the model confirmed (trust `disputed`). A link only the heuristic found doesn't dispute anything |
| `VALIDITY_EXPIRED_WEIGHT` | `0.8` | How much a memory whose `valid_to` has passed counts in an ordinary recall. It still comes back, carrying its `valid_to`, so it can't read as true today. A recall with `valid_at` doesn't apply it: it asks about another time. `1.0` ranks it like any other. See [bi-temporal memory](bitemporal.md) |
| `DEDUP_SIMILARITY_THRESHOLD` | `0.92` | Similarity at which a new memory is flagged as a duplicate |
| `CONTRADICTION_SIMILARITY_THRESHOLD` | `0.7` | Similarity at which two memories are checked for contradicting each other |
| `STALE_MEMORY_DAYS` | `30` | The briefing lists active memories untouched this long |
| `AUTO_MAINTENANCE_INTERVAL` | `10` | Briefings per project between maintenance runs (dedup, contradiction scan, article expiry). `0` turns it off |
| `ABANDONED_CACHE_TTL_SECONDS` | `60` | How long recall caches the list of abandoned approaches. Experience writes clear it straight away. `0` rescans every time |
| `PROJECT_DOMAIN_CACHE_TTL_SECONDS` | `60` | How long `recall(domain_filter=...)` caches which projects hold which domains. Project writes clear it. `0` rescans every time |
| `BACKUP_DIR` | `backups/` beside the database | Where `dump_to_file()` and the **Backups** page write, and where restores are read from |

## Audit log

Who changed what, and when. [The audit log](audit-log.md) covers the levels in full, and how to read it.

| Setting | Default | What it does |
|---|---|---|
| `AUDIT_LOG` | `lifecycle` | Keeps a record of who changed what, and when. `off` writes nothing. `lifecycle`, the default since 7.0.7, records state changes and deletes (deprioritise, archive, reinstate, forget, suppression, skill writes). `writes` adds every other write, such as new memories, tags, licences and restores, without their text. `full` also keeps the text of a memory before and after each change, so it is the one level that stores what your memories say: anyone who can read the database, or a backup made with the audit log, can read it too. See [the audit log](audit-log.md) |
| `AUDIT_RETENTION_DAYS` | `0` | How long audit rows are kept, in days. `0`, the default since 7.0.11, keeps them for ever. With a number set, the maintenance pass and starting OmniMem remove older rows |

## Session logs

A session log is where credentials turn up: a command that printed a token, a pasted `.env`, a URL with a password in it. So everything OmniMem reads from one goes through the scrub gate first, before it is stored, embedded, logged or sent to a model. The gate is a fixed set of rules with no model in it, so the same text always comes out the same way. From 7.2 it is what cleans the record a finished Claude Code session leaves (the SessionEnd hook), and it is the gate daydream's session logs will pass through.

A secret is replaced by a placeholder that names the rule which found it, such as `[redacted:github-token#3f2a]`. The four characters after the `#` are a keyed hash, so the same secret reads as the same placeholder throughout a session, and the value can't be worked back from it. The values of OmniMem's own secrets (`MCP_AUTH_TOKEN`, `OAUTH_ADMIN_PASSWORD`, `ANTHROPIC_API_KEY`, `HF_TOKEN`) are taken out wherever they appear, whatever they look like.

| Setting | Default | What it does |
|---|---|---|
| `DAYDREAM` | `manual` | When session logs are read. `manual` reads one only when you import it (`omnimem logs import`, the settings panel) or ask for a daydream. `hooks` also reads each session when its client says it has ended: Claude Code's SessionEnd hook, Cursor's `stop` hook and OpenCode's plugin put the log on a queue and return, and the running app reads it from there. `off` reads none, and the import commands refuse. Nothing runs on a timer in any mode. See [daydream](daydream.md) |
| `DAYDREAM_SOURCES` | *(unset)* | The clients whose logs are read, by id and separated by commas (`claude-code,codex`). Unset is every client OmniMem finds. `omnimem logs sources` lists the ids. It applies to `--all` and to the hooks; naming a client or a file yourself always reads it |
| `DAYDREAM_CURSOR_STORE` | `off` | `on` also reads Cursor's own chat store, `state.vscdb` in its `User/globalStorage` folder, which has what its transcript files leave out: a command's output, its exit code, whether it failed. Read-only, by key, only the 400 most recently changed conversations a pass, and never in a way that can make Cursor wait: in WAL mode through the log Cursor already has, otherwise without taking any lock and not while a write is under way. Off by default because it is Cursor's private file in a layout Cursor doesn't publish. OmniMem reads the layouts it knows (built from open-source readers of the file, not yet checked against a real install) and refuses any other. See [the Cursor guide](../guides/cursor.md#session-logs) |
| `DAYDREAM_MIN_SESSIONS` | `2` | How many distinct sessions a pattern has to turn up in before it is suggested, counted over everything ever read. A session an agent reported itself counts half |
| `DAYDREAM_LLM` | `off` | `on` lets the configured model reword a suggestion that has already been made. It is sent the suggestion's scrubbed text and nothing else, and what it writes goes through the gate before it is used. Off, a suggestion's words are put together by rule, the same every time |
| `DAYDREAM_CORRECTION_LEXICON` | *(unset)* | The path of a file with one phrase a line (`#` for a comment). A reply that starts with one is taken as you correcting the agent. Unset is a built-in English list |
| `MAX_UPLOAD_MB` | `100` | The largest log the **Upload** tab of the settings panel's **Daydream** page takes, in megabytes. A zip is also limited in what it may unpack to: 5,000 files, 128 MB for any one and 1 GB between them, counted as they unpack. Read at start |
| `SCRUB_RULES_FILE` | *(unset)* | The path of a rule file in [gitleaks' format](https://github.com/gitleaks/gitleaks#configuration), read as well as the built-in rules. An existing `gitleaks.toml` works as it is: `regex`, `secretGroup`, `entropy`, `keywords` and the allowlists mean what they mean to gitleaks. A rule with a built-in rule's id replaces it. Rules that match on a file path alone are skipped, since a session log has no paths, and a `gitleaks:allow` comment is ignored, since text in a log mustn't be able to switch the gate off. If the file can't be read, or a rule in it doesn't compile, nothing from a session is recorded until it is fixed |
| `SCRUB_PII` | `off` | Personal data to take out as well: any of `email`, `phone`, `ip` (private, link-local and Tailscale addresses) and `tailnet` (`*.ts.net` host names), separated by commas |
| `TRANSCRIPT_RETENTION` | `none` | What is kept of a session log's text. `none` keeps none of it, on every kind of install: OmniMem stores an index of what it read (client, project, times, the gate's counts) and the signals it found, never the conversation. `scrubbed:<days>` (`scrubbed:30`) also keeps each session's turns, after the gate has taken the secrets out, for that many days, so they can be read again when a rule or a detector improves. Kept turns are dropped when their time is up, travel in a backup only until then, and go with their session when you delete it |
| `SCRUB_QUARANTINE_BLOCKS` | `3` | A private key, or five or more secret-looking `KEY=value` lines in one output (a `.env` file printed whole), drops the turn or tool output it is in rather than redacting inside it. A session with this many dropped segments is held for a person to look at. `0` never holds one |

## RSS

[RSS feeds and the knowledge base](rss-knowledge.md) explains how feeds are read and what `feeds.yml` holds.

| Setting | Default | What it does |
|---|---|---|
| `FEEDS_CONFIG_PATH` | `feeds.yml` beside the database | The reading list. The settings panel's **RSS feeds** page edits the same file |
| `RSS_SCHEDULE_HOURS` | `6` | How often feeds are checked. Feeds are also checked at start and whenever `feeds.yml` changes. `0` means only those two |
| `FEEDS_WATCH_INTERVAL` | `10` | Seconds between checks for a changed `feeds.yml` |
| `RSS_MAX_ARTICLES_PER_FEED` | `20` | Articles per feed per check |
| `RSS_MAX_DIGEST_ENTRIES` | `2` | Entries per check for feeds set to `mode: digest` |
| `RSS_MAX_PAGE_BYTES` | `10485760` | Most bytes read when fetching a full article page (10 MB) |
| `RSS_ALLOW_PRIVATE_HOSTS` | off | Let feeds and article pages live on this machine or the local network (loopback, private and link-local addresses). Off, a feed entry can't point OmniMem at either, which matters on a server with internal services behind it |
| `RSS_REQUIRE_LICENCE` | off | Skip feeds whose `feeds.yml` entry doesn't declare a licence, before fetching anything, instead of ingesting their articles as `unknown` |
| `MAX_KNOWLEDGE_AGE_DAYS` | `30` | Days before an ingested article expires and is archived |

## Skills

| Setting | Default | What it does |
|---|---|---|
| `HUMAN_APPROVAL` | `human` | Who accepts a skill write, or an agent's resolution of a contradiction (`check_contradictions(mode='resolve')`). `human`: a person does, through the client (MCP elicitation) or the settings panel (**Pending proposals** on the Skills page, **Proposed by an agent** on the Contradictions page); the agent's `compile_skill(mode='write')` alone writes nothing. `agent`: the agent's call commits, as in 6.x. Anything else falls back to `human`. See [who accepts](skill-compiler.md#who-accepts) |
| `HUMAN_APPROVAL_SKILLS` | *(unset)* | The skill gate on its own: `human` or `agent`. Unset follows `HUMAN_APPROVAL`; anything else asks a person. Since 7.0.12 |
| `HUMAN_APPROVAL_CONTRADICTIONS` | *(unset)* | The contradiction gate on its own, the same way. Set `HUMAN_APPROVAL=agent` and `HUMAN_APPROVAL_CONTRADICTIONS=human`, say, to let agents write skills but still have you settle every contradiction |
| `OMNIMEM_USER` | `local` | The user part of generated skill names (`{domain}-{user}`) |
| `SKILL_MIN_SCORE` | `0.25` | Relevance floor for `find_skills()`. Exact domain matches are never held back |
| `SKILL_CLUSTER_THRESHOLD` | `0.80` | Similarity at which two lessons count as the same lesson for reinforcement |
| `SKILL_DOMAIN_SUGGEST_THRESHOLD` | `0.60` | Floor for the "did you mean" domain suggestion when a compile finds nothing |
| `SKILL_PROPOSAL_TTL_SECONDS` | `86400` | How long a proposed skill can still be accepted. A person answering a question from the client gets ten minutes, or this long if it's shorter |
| `SKILL_EXPORT_DIR` | `skills/` inside the backup folder | Where `compile_skill(export_path=...)` writes a copy |
| `SKILL_FEED_MAX_ARTICLES` | `25` | Cap on a skill's Feed watch section from influencing feeds. `0` leaves it out |
| `SKILL_KNOWLEDGE_WATCH_DAYS` | `14` | How far back the briefing's knowledge watch looks for articles relevant to a skill. `0` turns it off |
| `SKILL_KNOWLEDGE_WATCH_THRESHOLD` | `0.35` | Similarity an article needs to a skill before the watch mentions it |
| `SKILL_SUGGEST_MIN_SIMILARITY` | `0.30` | Floor for skill suggestions in the briefing |
| `SKILL_SCAN_INTERVAL_HOURS` | `24` | How often a briefing may run the automatic skill scan. `0` turns it off |
| `SKILL_SCAN_MIN_POOL` | `3` | Lesson-bearing memories a domain needs before the scan looks at it |
| `SKILL_SCAN_CROSS_PROJECT` | on | Only propose a new skill when a rule spans two or more projects. Set `false`, `0` or `no` to allow single-project patterns |
| `SKILL_SCAN_MAX_PROPOSALS` | `3` | Most proposals one scan may create |

## Embeddings

The default model is all-MiniLM-L6-v2 on ONNX Runtime, pinned to the same revision 6.7 used, so the vectors match a 6.x store exactly.

| Setting | Default | What it does |
|---|---|---|
| `EMBEDDING_MODEL` | `all-MiniLM-L6-v2` | A bare name is looked up under `sentence-transformers/`; give `owner/name` for anything else, or a path to a folder holding `onnx/model.onnx` and `tokenizer.json` to load with no network at all. The model must produce 384-dimensional vectors |
| `EMBEDDING_MODEL_REVISION` | pinned for the default model, `main` otherwise | Which commit of the model repo to fetch |
| `EMBEDDING_ONNX_FILE` | `onnx/model.onnx` | Which graph in the repo to run. Quantised graphs are faster but don't produce the same vectors, so re-embed (export and import) before switching |
| `EMBEDDING_MAX_SEQ_LENGTH` | from the model (256 for MiniLM) | Token cap per text. Clamped to what the model supports |
| `EMBEDDING_THREADS` | ONNX Runtime's choice | Threads per embedding call |
| `EMBEDDING_QUERY_PREFIX` | *(unset)* | Text put before every search query (recall, `find_skills`, `check_contradictions` with a query, `omnimem search`), joined with one space. Some models are trained to expect one: `Represent this sentence for searching relevant passages:` for bge-*-en-v1.5, `query:` for e5. Changing it needs no reindex |
| `EMBEDDING_PASSAGE_PREFIX` | *(unset)* | Text put before every memory, chunk, article and skill as it's embedded, such as e5's `passage:`. Stored vectors were made without it, so re-embed after changing it: export a backup, then import it into a fresh database |
| `HF_HOME`, `HF_HUB_CACHE` | `~/.cache/huggingface` | Where downloaded models are cached, as the Hugging Face tools use it. `XDG_CACHE_HOME` is honoured too |
| `HF_ENDPOINT` | `https://huggingface.co` | A mirror to download from |
| `HF_HUB_OFFLINE` | off | Never contact Hugging Face. The model must already be in the cache (or `EMBEDDING_MODEL` must be a folder) |
| `HF_TOKEN` | *(unset)* | Only needed for a private or gated model |

## Updates

| Setting | Default | What it does |
|---|---|---|
| `UPDATE_CHECK` | `true` | Look at code.squarecows.com for a newer release a little after start and every 12 hours, and say so in the tray, the settings panel's sidebar and `briefing()` (as `update_available`). The request sends nothing but itself. `false` stops every update check. A development build never shows a notice either way |

## OmniMem Cloud

For an instance enrolled with OmniMem Cloud. Nothing is sent to it until a person runs `omnimem cloud enrol`.

| Setting | Default | What it does |
|---|---|---|
| `CLOUD_URL` | `https://api.omnimem.cloud` | The OmniMem Cloud control plane an enrolled instance reports to. Nothing is sent to it until a person runs `omnimem cloud enrol`, and it only matters before that. Set it only to run a control plane of your own; it has to be `https://`. See [OmniMem Cloud](cloud.md) |
| `CLOUD_TUNNEL` | `true` | An enrolled instance asks OmniMem Cloud whether a tunnel has been switched on for it, runs the Cloudflare Tunnel it is offered with `cloudflared`, and stops it when the offer is withdrawn, with no restart. An offer has to be signed by the control plane and sealed to this instance, and nothing is asked before enrolment. `false` stops it asking and takes down a tunnel it had. Never without `MCP_AUTH_TOKEN` or OAuth. See [OmniMem Cloud](cloud.md#a-tunnel-from-the-dashboard) |
| `CLOUDFLARED_PATH` | *(unset)* | The `cloudflared` that runs OmniMem Cloud's tunnel. Unset, OmniMem looks on the `PATH` and in the usual bin folders, and failing that downloads the release it pins into the data folder the first time a tunnel is offered, checked against its SHA-256. See [cloudflared](cloud.md#cloudflared) |
| `CLOUD_BACKUP` | `true` | An enrolled instance whose owner pays for backups sends OmniMem Cloud one a day, at the time set in the dashboard, and whenever `omnimem cloud backup now` asks. Each is sealed on this machine with a key that is never sent, so OmniMem Cloud keeps two months of backups it can't read. Nothing is sent until `omnimem cloud backup setup` has made that key. `false` stops it asking. See [OmniMem Cloud](cloud.md#backups) |
| `CLOUD_RESTORE` | `true` | Lets the OmniMem Cloud dashboard ask this instance to restore one of its account's backups. Only a backup sealed with this instance's key opens, and what is here is backed up first, into the backups folder. `false` refuses, and `omnimem cloud backup restore` on the machine itself still works |
| `TELEPATHY_FEEDS` | `false` | Once this machine has joined [telepathy](telepathy.md), the reading list (`feeds.yml`) is shared by the group and only the machine with this set fetches it; the articles reach the others as knowledge memories. Set it on one machine that is usually running. If none in the group has it, `omnimem telepathy status` and the panel's Telepathy page say so. A machine that hasn't joined fetches feeds as it always has, whatever this says. Settings never travel, so this is each machine's own |

## Gone since 6.x

These did something in 6.x and are ignored now, mostly because the thing they configured no longer exists:

| Settings | Why |
|---|---|
| `VALKEY_HOST`, `VALKEY_PORT`, `VALKEY_PASSWORD`, `VALKEY_MAX_CONNECTIONS`, `VALKEY_RAW_MAX_CONNECTIONS`, `OAUTH_VALKEY_MAX_CONNECTIONS` | Valkey is gone; everything is in the SQLite file |
| `WEB_PORT`, `WEB_UI_AUTH_TOKEN`, `WEB_UI_LOGIN_ENABLED`, `WEB_UI_SESSION_HOURS` | The 6.x web UI is gone; its pages are in the settings panel at `/admin` on the MCP port, with `ADMIN_SESSION_HOURS` and `ADMIN_PANEL` |
| `METRICS_CACHE_TTL` | `/metrics` is gone with the 6.x web UI; the Telemetry page shows the same numbers |
| `MCP_TRANSPORT`, `FASTMCP_HTTP_ALLOWED_HOSTS`, `FASTMCP_HTTP_ALLOWED_ORIGINS` | Streamable HTTP is the only transport, and FastMCP isn't involved. Use `MCP_ALLOWED_HOSTS` and `MCP_ALLOWED_ORIGINS` |
| `EMBEDDING_BACKEND` | ONNX Runtime is the only backend; the PyTorch rollback is gone |
| `INDEX_DRIFT_CHECK` | There's no separate search index to drift from the data |
| `OMNIMEM_INSTRUCTIONS_CHARS`, `OMNIMEM_TOOL_SCHEMAS_CHARS` | The Token overhead page measures what the server actually sends |
