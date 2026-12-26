# Knowledge Memory Specification

Knowledge is reference material: RSS articles summarised when they're ingested, discrete facts pulled out of your conversation memories, and anything you store here directly. Three writers, three slightly different shapes, all on the [common fields](memory-types.md#common-fields).

This page lists the fields each shape carries, then what promotion adds. Field formats follow the [storage model](memory-types.md#storage-model).

| | |
|---|---|
| **Key formats** | `mem:knowledge:{16 hex characters of the URL hash}` (RSS articles) and `mem:knowledge:{ULID}` (extracted facts and manual writes) |
| **Created by** | the RSS scheduler, the enrichment worker, `remember(namespace="knowledge")` |
| **Default licence and provenance** | `unknown` and `retrieved` for a manual write; an article takes its feed's licence, an extracted fact its source's |

## Fields

### 1. RSS articles

Written by the RSS scheduler that runs inside `omnimem serve` and the desktop app (or by hand with `omnimem rss`). The key is the first 16 hex characters of `sha256(article_url)`, so the same URL is never ingested twice. Digest-mode feeds hash `url:index`, so one page can yield several items.

| Field | Format | Present | Description |
|---|---|---|---|
| `content` | string | always | The Claude Haiku summary, or an 800-character truncation when there's no API key or the summary fails. A digest item is `# title` plus Who/What/Why lines. This is what gets embedded. |
| `title` | string | always | Article title. |
| `source_url` | string | always | The article URL. |
| `rss_digest_count` | integer string | on the first item of a completed digest issue | The number of items committed together. Older issues are checked before this count is added. |
| `rss_digest_review` | string | on the first surviving item of an issue that can't be merged | Set when an old or partially restored issue cannot be merged safely. Gives the reason the reader kept the original items and stopped retrying this issue. |
| `feed_name` | string | always | Which feed it came from. Having a `feed_name` is what makes a record an RSS article (the **Articles** and **Learned knowledge** split in the settings panel, and expiry). |
| `project` | string | always | Project label: `RSS` unless the feed sets `project:` in `feeds.yml`. A label that isn't a valid project name falls back to `RSS`. |
| `published_at` | unix seconds string | always | From the feed entry; `""` when the feed gives no date. |
| `topics` | JSON array of strings | always | The feed's configured topics. |
| `state` | lifecycle state | always | `active`. |
| `surface_score` | float string | always | `"1.0"`. |
| `experience_weight` | float string | always | `"1.0"`. |
| `created_at` / `updated_at` | unix seconds strings | always | Ingest time. |
| `expires_at` | unix seconds string | always | Ingest time plus `MAX_KNOWLEDGE_AGE_DAYS` (default 30 days). Auto-maintenance archives active articles past it. Only records with both `feed_name` and a non-empty `expires_at` are ever expired, and promotion clears it. |
| `licence` | licence class | always | What the feed declares with `licence:` in `feeds.yml`, resolved through the alias table (`ogl-3.0` → `open`); `unknown` when it declares nothing. With `RSS_REQUIRE_LICENCE=true`, an undeclared feed is skipped instead. |
| `licence_note` | string | optional | The canonical identifier when the feed declared one (`OGL v3.0`), or the feed's own `licence_note:`. |
| `provenance` | `retrieved` | always | Always `retrieved`. |

Setting up feeds, digest mode and the licence gate are in [RSS and knowledge](rss-knowledge.md).

### 2. Extracted facts (enrichment)

With `INGEST_MODE=full` and a key for the fact extraction model (`ANTHROPIC_API_KEY` for the default Claude Haiku, or `MISTRAL_API_KEY` when `FACT_EXTRACTION_MODEL` is a `mistral:` model, see [configuration](configuration.md#language-models)), a `remember()` stores the memory as written and queues it. The enrichment worker (a background thread in the same process) asks the model for discrete facts and writes each one as its own knowledge memory under a ULID key. Facts that classify as preferences go to the [preference namespace](memory-preference.md) instead.

| Field | Format | Present | Description |
|---|---|---|---|
| `content` | string | always | The extracted fact. |
| `state` | lifecycle state | always | `active`. |
| `surface_score` | float string | always | **`"0.5"`**: deliberately half, so the verbatim source outranks its own facts. |
| `experience_weight` | float string | always | `"1.0"`. |
| `created_at` / `updated_at` | unix seconds strings | always | Extraction time. |
| `tags` | JSON array | always | The tags from the original write. |
| `source_doc_id` | string | always | The source's `doc_id` if it was a document chunk, otherwise the source key. |
| `enriched_from` | key string | always | The source memory's key. Recall drops a fact when its source already made the cut. |
| `project` | string | when the source had one | The source's project. |
| `event_date` | unix seconds string | always | The fact's own date if Claude found one, else the source's `event_date`, else the source's `created_at`, so date-shaped queries still find it. |
| `licence` / `licence_note` | licence class / string | inherited | From the source: a fact has exactly its source's rights. The live source record wins over what the queued job recorded; a source with no licence gives `own`. |
| `provenance` | provenance class | inherited | From the source: extraction is restating, not reasoning. A source with none gives `concluded`. |
| `as_of` | unix seconds string | on facts from 7.0.5 on | When the source was written. A fact reads as though it's true now ("the legacy server is at 10.0.0.9"), so recall shows `as_of` as a date (`YYYY-MM-DD`) on every derived result; facts extracted before 7.0.5 show their extraction day. |
| `retired_with` / `retired_state` / `retired_surface` | key / state / float string | while the source is out of recall | Set while the fact is out of recall because its source is: the source's key, and the state and surface score the fact had before. Cleared when the source is reinstated. |

**Facts follow their source.** Deprioritise, archive or forget a memory and the facts and preferences extracted from it are deprioritised, archived or deleted with it, and the result says how many (`derived_facts`). Reinstate the memory and the facts it took with it come back as they were; a fact you'd turned down yourself stays down. A fact can't outlive what it was drawn from, which matters most when the source was wrong or has gone out of date.

A new fact starts with `candidate` trust and waits on the **Unconfirmed** page of the settings panel until a person confirms it, unless you have set `TRUST_ENRICHMENT=accepted`. [Trust](features.md#trust) explains what that changes.

Every fact is dedup-checked (similarity 0.92, same project) against its target namespace before it's written. The queue lives in the database, so a job queued before a crash or a restart still runs.

### 3. Manual writes

`remember(namespace="knowledge")` stores the standard core fields (`content`, `state`, `surface_score`, `experience_weight`, timestamps, `tags`, optional `project`, `licence`, `provenance`) under a ULID key. No `feed_name` and no `expires_at`, so manual knowledge never expires. Knowledge writes are never queued for enrichment (facts extracting facts would go round in circles).

`licence` defaults to `unknown` here, because knowledge is where third-party material usually ends up, so pass `licence=` when you know where it came from. `provenance` defaults to `retrieved`.

### Promotion (added by `promote_knowledge()`)

Promotion marks an article as worth keeping and, with a domain, feeds it to the skill compiler. These fields can appear on any knowledge record:

| Field | Format | Present | Description |
|---|---|---|---|
| `expires_at` | `""` | once promoted | Cleared by any promotion, so the article survives maintenance. |
| `skill_domains` | JSON array of strings | once promoted to a domain | Domains it's promoted to, sorted. The next `compile_skill()` for one of them renders it in the skill's Reference section. Demoting removes the domain. |
| `promoted_at` | unix seconds string | once promoted to a domain | When it was first promoted to a domain. The briefing uses it to spot skills that need a recompile. |
| `skill_rules` | JSON array | when rules are given | Rules pulled out of the article at promotion time, each `{"kind": "do"\|"watch"\|"dont"\|"note", "text": "..."}`. At most 20 per article, 400 characters each. Each renders as its own Reference bullet instead of a single summary line. Extraction happens at promotion, under review, never at compile time, so compiling stays deterministic. Promote again with `rules=[]` to go back to the summary. |

A promoted article can't be archived first: promoting an archived item is refused. Promotion counts as vetting, the same reasoning as `bless()`, so promoted references skip the reinforcement gate but never count towards it, and they render in their own Reference section, never in Do or Don't. Reading something isn't the same as living through it.

## Calling the tools

RSS articles and extracted facts arrive on their own. What you can call is manual writes and promotion:

```python
# Store knowledge directly. Never expires, never enriched.
remember(
    content="SQLite WAL mode lets readers carry on while a write is in progress",
    namespace="knowledge",
    project="omnimem",              # default None
    tags=["sqlite"],                # default None
    licence="open",                 # default 'unknown' in this namespace
)

# Keep an article forever (clears expires_at). Only key is required.
promote_knowledge(key="mem:knowledge:a1b2c3d4e5f60718")

# Also make it skill-eligible: the next compile_skill("python") renders it
# as a summary rule in the Reference section.
promote_knowledge(
    key="mem:knowledge:a1b2c3d4e5f60718",
    domain="python",                # default None: promotion without skill eligibility
    demote=False,                   # default; True removes the domain again
)

# Articles with discrete guidance: pull the rules out at promotion, under review.
promote_knowledge(
    key="mem:knowledge:a1b2c3d4e5f60718",
    domain="python",
    rules=[                         # kind: 'do', 'dont', 'watch' or 'note'
        {"kind": "dont", "text": "Never mutate a list while iterating over it"},
        {"kind": "do", "text": "Prefer pathlib over os.path for new code"},
    ],
)

# The latest articles, for a quick look at what's arrived.
recent_knowledge()
```

Feeds can also influence a skill directly without promoting each article: a feed's `skills:` scores in `feeds.yml` pull its latest articles into the skill's Feed watch section. See [RSS and knowledge](rss-knowledge.md).
