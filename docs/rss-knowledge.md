# RSS Feeds and the Knowledge Base

OmniMem's passive knowledge comes from RSS feeds you choose. They're fetched on a schedule, summarised by Claude Haiku, embedded and stored in the `knowledge` namespace. So when you're wrestling with a Rust problem and a relevant article landed last week, it turns up in recall as a starting point worth reading.

This page covers the reading list, what happens to an article on its way in, how its licence is decided, and how articles reach a compiled skill. To add a feed, edit `feeds.yml` or use the **RSS feeds** page of the [settings panel](settings-panel.md).

There's no separate worker any more. The RSS scheduler is a thread inside OmniMem itself, sharing the same engine and the same embedder.

## Configuring feeds

The reading list is `feeds.yml`, which lives beside the database:

| Install | Where `feeds.yml` is |
|---|---|
| The desktop app | Its data folder |
| The Linux packages | `/var/lib/omnimem` |
| The Docker image | `/data` |

`FEEDS_CONFIG_PATH` points it somewhere else. The format hasn't changed since 6.x, so an old `feeds.yml` drops straight in:

```yaml
feeds:
  - url: https://blog.rust-lang.org/feed.xml
    name: Rust Official Blog
    topics: [rust, systems, language]

  - url: https://this-week-in-rust.org/rss.xml
    name: This Week in Rust
    topics: [rust, community, crates]
    mode: digest                   # one article per item in a roundup

  - url: https://blog.n8n.io/rss/
    name: n8n Blog
    topics: [automation, workflow, n8n]
    project: automation-research   # optional, defaults to "RSS"

  - url: https://realpython.com/atom.xml
    name: Real Python
    topics: [python]
    skills:                        # optional: influence compiled skills
      python: 8

  - url: https://www.gov.uk/government/publications.atom
    name: GOV.UK Publications
    topics: [regulation]
    licence: ogl-3.0               # optional: redistribution rights, see below
```

| Field | What it's for |
|---|---|
| `url` | The feed's address |
| `name` | What the feed is called, which is what `feed_name` matches in `set_licence()` and `recent_knowledge()` |
| `topics` | What the feed is about. Stored on each article, and `recent_knowledge()` can filter on them |
| `mode` | Optional. `digest` for a roundup: one article is stored per item in an issue. Leave it out for an ordinary feed. See [digest feeds](#digest-feeds) |
| `project` | Optional. The project its articles are labelled with, `RSS` by default |
| `skills` | Optional. The skill domains the feed influences, each with a score from 1 to 10. See [influencing skills](#influencing-skills) |
| `licence` | Optional. Redistribution rights for its articles. See [licence and redistribution rights](#licence-and-redistribution-rights) |

You can do all of this from the settings panel's **RSS feeds** page instead, including uploading or downloading the whole file.

## How ingestion works

### When a cycle runs

- When OmniMem starts.
- Every `RSS_SCHEDULE_HOURS` (6) after that.
- Whenever `feeds.yml` changes. It's checked every `FEEDS_WATCH_INTERVAL` seconds (10).

Set `RSS_SCHEDULE_HOURS=0` and it only runs at start and on changes.

To run one yourself:

```bash
omnimem rss --dry-run   # fetch and parse, print what would be ingested
omnimem rss             # run one real cycle now
```

### What happens to an article

For each feed, up to `RSS_MAX_ARTICLES_PER_FEED` (20) new articles are fetched, stripped of HTML, summarised to a couple of sentences, embedded and stored with an expiry `MAX_KNOWLEDGE_AGE_DAYS` (30) after ingest. Articles are deduplicated by URL, and expired ones are archived during maintenance.

Articles are labelled with the project `RSS` (or the feed's own `project:`) so they stay separate from knowledge you captured in conversation. Pass `project_filter="RSS"` to `recall()` to search only articles.

No `ANTHROPIC_API_KEY`? It still works. Summaries fall back to a truncated excerpt instead of Haiku. Or point `RSS_SUMMARY_MODEL` at Mistral (`mistral:mistral-small-latest`) and set `MISTRAL_API_KEY`.

### Digest feeds

A feed in `digest` mode is a roundup. OmniMem reads up to `RSS_MAX_DIGEST_ENTRIES` (2) issues per cycle and stores a separate article for each item in an issue. When the feed gives only a teaser, OmniMem fetches the page behind it. No page or feed read goes past `RSS_MAX_PAGE_BYTES` (10 MB).

The articles from one issue are saved together. If an embedding or write fails, the next cycle retries that issue.

Older issues have no recorded item count, so the reader extracts them again once. What it does next depends on what it finds:

| What the reader finds | What it does |
|---|---|
| All the slots are present | Records the count and keeps the originals, even if the model reworded the titles |
| There are gaps | Fills them only when the surviving items line up by URL, position and title. Their content, licences and promotions stay as they were |
| The new extraction ends before a stored item, or the surviving items don't line up | Leaves the issue as it was |

In that last case the report lists the issue's URL, reason and a memory key under `needs_review`. The first surviving item keeps that reason in `rss_digest_review`: future checks skip the issue without another model call. It's safe to leave it that way. This is a skipped issue, not a failed feed.

### When a feed fails

If a feed can't be fetched or parsed, the reader reports the feed and cause and carries on with the rest of the list. Both `omnimem rss` commands above print the report and exit nonzero on an error. A valid empty feed or an unchanged feed is a successful check.

## Licence and redistribution rights

Every article gets a `licence` the moment it's stored: may this content be redistributed outside your instance? The answer comes from the feed's `licence:` declaration. It's set at ingest rather than audited later, because the scheduler piles up articles every night and picking out the ones you can't share after the fact is miserable. ("It's only a summary" isn't much of a defence once something's been sold.)

The value is one of four classes, and a recognised licence identifier resolves to a class and keeps the identifier as a note:

| Class | Meaning | Identifiers that resolve to it |
|---|---|---|
| `open` | Third-party content you may redistribute | `ogl-3.0`, `cc-by-4.0`, `cc-by-sa-4.0`, `cc0`, `public-domain`, `mit`, `apache-2.0` |
| `restricted` | Third-party content you may not redistribute | `all-rights-reserved`, `proprietary`, `paywalled`, `cc-by-nc`, `cc-by-nd`, `crown-copyright` |
| `own` | Written here: your own decisions, fixes and preferences | (the default for conversation memories) |
| `unknown` | Nobody has said yet | (the default for a feed that declares nothing) |

Non-commercial and no-derivatives Creative Commons licences count as restricted on purpose: a summary is a derivative, and a sold bundle is commercial use. An unrecognised identifier is logged and treated as `unknown` rather than guessed at.

This field answers one question: redistribution rights. It says nothing about who may see a memory. A summary of a paywalled standard can be visible to everyone on your instance and still not be yours to share.

### Classifying what came in as unknown

A feed that declares nothing ingests as `unknown`, and `recall()` points those articles out in a `licence_notice` so you can classify them while they're in front of you:

```python
set_licence(keys=[...], licence="open")                 # the articles you name
set_licence(feed_name="...", licence="ogl-3.0")         # everything already stored from one feed
```

Then set `licence:` on the feed so future articles arrive classified. In the settings panel, the Memories page filters on `licence=unknown` and each memory's detail page has a form for it.

### Refusing feeds with no licence

If your store must never pick up unvetted records, set `RSS_REQUIRE_LICENCE=true`. A feed with no usable licence is then skipped before anything is fetched, and counted as refused, instead of ingesting as `unknown`.

## Keeping articles

When an article turns out to be properly useful, `promote_knowledge(key)` clears its expiry and keeps it for good. `promote_knowledge(key, domain="python")` also feeds it into that domain's compiled skill as reference material. [The skill compiler](skill-compiler.md) explains how promoted articles become Reference rules.

## Influencing skills

Promotion vets one article at a time. When a whole feed reliably matters to a skill, give it a standing association instead: a `skills:` mapping ties the feed to one or more skill domains with a score from 1 to 10. Every recompile of that skill then pulls the feed's latest articles into a Feed watch section, and the score is how many of them the feed contributes, so a 10 dominates and a 1 adds a single headline. Feeds without a mapping never touch a skill unless you promote an article by hand. Details are in [the skill compiler](skill-compiler.md#feed-influence).

## Settings

| Setting | Default | What it does |
|---|---|---|
| `FEEDS_CONFIG_PATH` | `feeds.yml` beside the database | Where the reading list is |
| `RSS_SCHEDULE_HOURS` | `6` | How often feeds are checked |
| `FEEDS_WATCH_INTERVAL` | `10` | Seconds between checks for a changed `feeds.yml` |
| `RSS_MAX_ARTICLES_PER_FEED` | `20` | New articles per feed per cycle |
| `RSS_MAX_DIGEST_ENTRIES` | `2` | Issues per cycle for a `digest` feed |
| `RSS_MAX_PAGE_BYTES` | 10 MB | The most read from any one page or feed |
| `RSS_REQUIRE_LICENCE` | off | Skip feeds that declare no licence |
| `MAX_KNOWLEDGE_AGE_DAYS` | `30` | Days before an article expires |

The [configuration reference](configuration.md#rss) has the full description of each.

## See also

- [Knowledge memory spec](memory-knowledge.md): every stored field
- [The skill compiler](skill-compiler.md): how promoted articles and feed influence reach a skill
