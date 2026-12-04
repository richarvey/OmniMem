# The Skill Compiler

Memories tell an agent what happened. A skill tells it how you work. This page covers how OmniMem compiles a skill from your experience, who has to accept one before it's written, and the settings that tune it. Read it if you want your agent to load a `SKILL.md` built from your own record, or if you need to know what stops an agent writing one by itself.

The whole thing is two calls and a yes from you:

```python
compile_skill("python")                 # propose: returns a draft, or a diff for a recompile
compile_skill("python", mode="write")   # commit that draft, once you have accepted it
```

A skill in OmniMem isn't a list of instructions somebody wrote once, and it's never finished. It's built the way you build a skill yourself: by doing the work, failing at some of it, getting the rest right, and noticing which lessons keep coming back. OmniMem compiles skills from exactly that record. As new experience and new dead ends land, the skill evolves with them (with your say-so), so the agent gets quicker and more precise at helping you get where you're going.

`compile_skill("python")` distils your accumulated experience in a domain (reinforced breakthroughs, recurring gotchas, the graveyard of dead ends) into a loadable `SKILL.md`: do this, watch out for that, never try X again because it cost you an afternoon on that other project. Every rule cites the memories it came from. Load it at the start of some Python work (or Rust, or blog writing) and the agent works your way from the first prompt. That matters most on a greenfield project, where there's no project context yet to lean on.

## The write gate

The premise is that a bad memory is noise: recall ranks it, dilutes it, and you move on. A bad skill is policy: the agent obeys it. So a bad lesson can't become policy quietly.

- **A pattern earns a rule, an episode doesn't.** A lesson has to recur across `min_reinforcement` memories (2 by default) before it compiles. One strong lesson can jump the queue if you `bless()` it.
- **Nothing writes silently, and the agent can't accept for you.** `compile_skill` proposes a diff with a change summary sorted by risk. A person accepts it (see below), and then it commits exactly what was shown. Recompiles that rewrite or remove a rule are flagged loudly; additions stay cheap.
- **Derived, never hand-edited.** The memories are the source of truth and the skill is build output. Want different guidance? Update the memories and recompile.
- **Suggested, never auto-loaded.** The briefing recommends skills. You and the agent decide what loads.
- **Reference material is promoted, never absorbed.** Articles only reach a skill through `promote_knowledge(key, domain=...)`, a deliberate act that stands in for the reinforcement an article can't earn. Promoted articles compile into their own Reference section, each citing its source. An article with discrete guidance (a "5 things to avoid" list, say) can be promoted with `rules=[{kind, text}, ...]`: the agent drafts the items, you approve them, and each becomes its own bullet rather than one summary line. That extraction happens at promotion, under review, never at compile, so compiling stays deterministic. Volatile facts like version numbers belong in the knowledge namespace, looked up with `recall()`.

## Who accepts

Early versions treated `mode="write"` as the accept, which meant an agent could propose a skill and then approve it itself. From 7.0.6 it can't. `compile_skill(mode="propose")` is still open to the agent, but `mode="write"` over MCP is a request: OmniMem asks you, and only your answer commits it. This is the `HUMAN_APPROVAL` setting, and its default is `human`.

| Your situation | What happens |
|---|---|
| **Your client asks you** | If the client supports MCP elicitation, you get a question with the domain, the line counts, the rule counts and the start of the diff (or the draft, for a new skill), with Accept and Decline. Accept writes exactly the stashed draft. Decline or dismiss writes nothing and the call returns `declined` or `cancelled`; the proposal stays stashed, so you can still accept it from the settings panel. You get ten minutes to answer, or the proposal's lifetime if that's shorter. |
| **Your client can't ask** | The call returns `awaiting_approval` and the proposal waits. Open OmniMem's settings panel, go to Skills, and accept it under **Pending proposals**, which lists every stashed proposal with its diff or draft. The Skills link in the sidebar shows how many are waiting. |
| **You'd rather not be asked** | `HUMAN_APPROVAL=agent` restores the 6.x behaviour, where the agent's `mode="write"` commits. |

On a server with no desktop app the panel is still there, at `/admin` on the MCP port. Run `omnimem admin-link` on the server for a link that signs you in:

```console
$ omnimem admin-link
http://127.0.0.1:8765/admin/sign-in?code=Jq7…
Open it within 5 minutes; it works once.
```

[The settings panel](settings-panel.md#on-a-server) has the other ways in. Only an install with the panel turned off (`ADMIN_PANEL=false`) has nowhere to accept a proposal by hand, so there you need a client that supports elicitation.

Either way the stale check still applies: if the stored skill changed after the proposal, nothing is written. And if the agent replaces the proposal while you're reading the old one, your yes doesn't carry over to the new one.

`HUMAN_APPROVAL` is deliberately not skill-specific. Resolving contradictions goes through the same switch and the same question (see [contradiction detection](features.md#contradiction-detection)), and everything below applies to both. Since 7.0.12 each gate can also be set on its own, with `HUMAN_APPROVAL_SKILLS` and `HUMAN_APPROVAL_CONTRADICTIONS`. Each follows `HUMAN_APPROVAL` when unset, so one flag still turns both off, but you no longer have to open both to open one.

### Which clients can ask

This is what each client's own documentation says, checked in November 2026. Elicitation support changes quickly, so check yours.

| Client | Elicitation | Source |
|---|---|---|
| Claude Code | Yes. Shows a dialog in the terminal. Per its docs, requests from MCP tasks are cancelled in non-interactive sessions; the page doesn't say what happens to an ordinary tool call there, so don't count on `claude -p` | [Claude Code MCP docs](https://code.claude.com/docs/en/mcp#respond-to-mcp-elicitation-requests) |
| Cursor | Yes. Its MCP page lists Elicitation as supported | [Cursor MCP docs](https://cursor.com/docs/context/mcp) |
| VS Code (GitHub Copilot) | Yes. Listed among the MCP features VS Code supports | [VS Code MCP developer guide](https://code.visualstudio.com/api/extension-guides/ai/mcp) |
| Codex | Handles form requests, but with open bugs: users report forms with only Deny and Cancel on Android Remote, a required form auto-declined, and a cancelled request left on screen. I found no official statement of support, so treat it as unreliable and expect `declined` or `awaiting_approval` | [openai/codex #44899](https://github.com/openai/codex/issues/44899), [#30978](https://github.com/openai/codex/issues/30978), [#40390](https://github.com/openai/codex/issues/40390) |
| Claude Desktop | Not sure. Anthropic's connector documentation says what Claude doesn't support (resource subscriptions, sampling, draft capabilities) and doesn't mention elicitation either way | [Build an MCP server for Claude](https://claude.com/docs/connectors/building) |
| claude.ai | Not sure, for the same reason. Claude Code's docs mention connecting to claude.ai connectors, but that's Claude Code as the client, not claude.ai | [Build an MCP server for Claude](https://claude.com/docs/connectors/building) |

If a client says nothing, OmniMem sees no `elicitation` capability at connect and answers `awaiting_approval`, so the worst case is a trip to the settings panel, never a silent write.

### What the gate rests on

Over MCP the approval is an elicitation, and an elicitation is a question **the client** shows. OmniMem sends it and trusts the client to put it in front of a person. It can't see whether one did, so be clear about what that does and doesn't guarantee:

- **It stops an agent approving its own write.** The agent's `mode="write"` is a request. The answer comes back on a separate channel the agent doesn't speak for, so a model that wants a skill committed can't say yes on your behalf.
- **It doesn't stop a client that answers for you.** A harness set to accept elicitations automatically, or a client that hands the question to the model instead of showing it to you, turns the gate back into self-approval. OmniMem has no way to tell an automatic yes from yours.
- **The settings panel is the hard boundary.** Pending proposals on the Skills and Contradictions pages are answered in the panel at `/admin`, which only a signed-in browser session opens: the MCP token and OAuth access tokens never get in, so an agent can't accept its own proposal there. If you need to be certain a person decided, set `HUMAN_APPROVAL=human` and use a client that can't be asked (it gets `awaiting_approval`), or check proposals there.
- **The audit log says who answered.** An accepted write is recorded as `mcp`, with the name the client gave when it connected (and the OAuth client id, if it signed in), and the reason "approved by the user via elicitation". A panel click is recorded as `panel`. So afterwards you can see which channel each approval came through, even though you can't see who pressed the button.

## The flywheel

Every skill carries a fixed operating contract telling the agent to keep recording experience and dead ends while it works under that skill. That closes the loop: the pool compiles into a skill, the skill keeps feeding the pool, and a richer pool compiles a better skill next time.

Your RSS feeds double as an early warning system. The briefing's knowledge watch compares recent articles (the last `SKILL_KNOWLEDGE_WATCH_DAYS`, 14) against each skill and surfaces the relevant ones, flagging a possible contradiction when an article's language opposes one of the skill's rules. Nothing changes by itself. You review it, promote the article if it belongs, or ignore it and let it age out.

The settings panel shows the same suggestions, on the dashboard under **Requires your attention** and on the Skills page under **Suggested for your skills**. **Add to skill** promotes the article to that skill's domain and drafts the skill with it, and the draft waits in **Pending proposals** until you accept it, so the skill only changes when you say so. **Dismiss** stops that article being suggested for that skill, in the panel and in the briefing alike.

## Feed influence

Promotion is vetting one article at a time. Feed influence is the standing version of the same decision. In `feeds.yml` (or the settings panel's feed editor) you can tie a feed to one or more skill domains with a score from 1 to 10. When that skill is recompiled, the latest articles from its influencing feeds are pulled into a **Feed watch** section automatically, and the score is literally how many of the feed's most recent articles appear. A 10 dominates the section, a 1 adds a single headline, and the whole section is capped at `SKILL_FEED_MAX_ARTICLES` (25, and 0 leaves it out).

The write gate still applies. Feed watch items only arrive through a proposed, reviewed compile, the section is labelled as unvetted current signal rather than procedure, and its natural churn (articles arrive, articles expire) counts as low risk in the change summary, so rotations don't drown out real rule changes. Feeds don't bootstrap a skill either: a domain with no experience and no promoted references still won't compile from a feed alone.

Exported skill bundles carry the influencing feeds (name, URL, topics, mode and score), so a skill stays fed wherever you import it. Feeds missing from the receiving reading list are added; feeds already there at most gain the influence entry they lacked. Nothing existing is rewritten.

## The auto skill scan

You don't have to notice that a skill is waiting to exist. At most once every `SKILL_SCAN_INTERVAL_HOURS` (24), a `briefing()` runs a scan that does two things:

- **New skills.** It looks for domains with no skill whose experience already carries rules that would clear the gate. By default (`SKILL_SCAN_CROSS_PROJECT`) a rule has to span two or more projects, because a lesson that recurs across projects is the strongest sign it deserves to be policy. A domain needs at least `SKILL_SCAN_MIN_POOL` (3) memories to be considered, and at most `SKILL_SCAN_MAX_PROPOSALS` (3) drafts are proposed per scan.
- **Changed skills.** Where a skill's sources have moved on, it compiles a fresh draft so the diff is ready to review.

Everything it produces is a proposal, exactly what `compile_skill(mode="propose")` makes, so the gate is untouched and a human still accepts every draft. Results show in the briefing's `auto_proposed_skills` section and as pending proposals on the settings panel's Skills page.

Ignoring a draft declines it. The proposal expires after `SKILL_PROPOSAL_TTL_SECONDS` (a day), and OmniMem remembers what it proposed so the identical draft isn't raised again. Only when the underlying lessons change does that domain come back round.

The Skills page's **Could become skills** section shows the scan's working. It lists the domains with no skill yet (up to ten, biggest first) that have at least one lesson, with how many of their memories carry one, how many rules clear the gate, and what each still needs before the scan would draft it. From there you can:

- **Look for new skills**, which runs the scan now rather than waiting for an agent's next briefing. It restarts the 24-hour clock.
- **Draft it anyway**, for a domain short of the scan's bar (fewer than three memories, say, or a rule from one project only). That's the same propose a **New skill** makes, so it still needs a rule that clears the gate.
- **Bless** a memory whose lesson has only been seen once, which carries that lesson over the gate on its own, as `bless()` does over MCP.

Whatever you draft waits in **Pending proposals** like any other.

## Tools

| Tool | What it does |
|---|---|
| `compile_skill(domain, mode?, min_reinforcement?, include_graveyard?, export_path?, description?)` | Compile a domain's experience and graveyard into a `SKILL.md`. `propose` (default) returns a reviewable diff; `write` commits only a previously proposed and accepted draft. The description is yours: set it with `description`, and recompiles keep it |
| `find_skills(query_or_domain)` | Ranked skills above `SKILL_MIN_SCORE` (0.25), each with a `high` or `low` confidence. An empty list is a real answer |
| `get_skill(skill_id)` | The whole body, by key (`mem:skill:gen:python-ric`), name (`python-ric`) or bare domain (`python`) |
| `bless(memory_key)` | Let one strong lesson past the reinforcement gate at the next compile |
| `promote_knowledge(key, domain?, demote?, rules?)` | Feed an article into a domain's skill as reference material (see [RSS and knowledge](rss-knowledge.md)) |

The settings panel's Skills page can also create a skill through the same propose-and-accept gate, delete one, and export or import bundles. See [the settings panel](settings-panel.md#skill-export-and-import).

## Storage

A skill is stored whole under `mem:skill:gen:{domain}-{user}`, where the user part is `OMNIMEM_USER` (`local` by default). Its discovery metadata (name, description, domain) is embedded for search; the body is kept intact and returned intact. `export_path` mirrors a copy to disk under `SKILL_EXPORT_DIR` (a `skills` folder in the backup folder by default).

Domains are free-form, with a "did you mean" guard, so `py` resolves to `python` instead of scattering your lessons across tags that never reach the threshold.

Compiling is deterministic: the same source memories render a byte-identical body apart from the `compiled_at` line. The Rust compiler is checked against a golden fixture the 6.7.1 Python wrote, so skills imported from 6.x recompile with no diff. (Until cut-over the banner in a compiled skill still says Valkey, because changing it would turn every recompile into a diff.)

The field-by-field spec is in [memory-skill.md](memory-skill.md).

## Tuning

All of these are in the [configuration reference](configuration.md):

| Variable | Default | What it does |
|---|---|---|
| `OMNIMEM_USER` | `local` | The user part of generated skill names |
| `HUMAN_APPROVAL` | `human` | Who accepts a write: `human` asks a person, `agent` lets the agent's `mode="write"` commit. `HUMAN_APPROVAL_SKILLS` sets it for skills alone |
| `SKILL_CLUSTER_THRESHOLD` | 0.80 | Similarity that makes two lessons the same rule |
| `SKILL_DOMAIN_SUGGEST_THRESHOLD` | 0.60 | The "did you mean" guard for domains |
| `SKILL_PROPOSAL_TTL_SECONDS` | 86400 | How long a proposal stays committable |
| `SKILL_MIN_SCORE` | 0.25 | Relevance floor for `find_skills` |
| `SKILL_SUGGEST_MIN_SIMILARITY` | 0.30 | Floor for briefing skill suggestions |
| `SKILL_EXPORT_DIR` | `BACKUP_DIR/skills` | Where `export_path` mirrors write |
| `SKILL_KNOWLEDGE_WATCH_DAYS` | 14 | The knowledge watch window; 0 turns it off |
| `SKILL_KNOWLEDGE_WATCH_THRESHOLD` | 0.35 | How close an article has to be to a skill to be watched |
| `SKILL_FEED_MAX_ARTICLES` | 25 | Cap on the Feed watch section; 0 leaves it out |
| `SKILL_SCAN_INTERVAL_HOURS` | 24 | How often the auto scan runs; 0 turns it off |
| `SKILL_SCAN_CROSS_PROJECT` | on | Only propose rules that span projects |
| `SKILL_SCAN_MIN_POOL` | 3 | Smallest pool the scan considers |
| `SKILL_SCAN_MAX_PROPOSALS` | 3 | Most drafts per scan |
