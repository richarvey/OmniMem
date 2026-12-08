# OmniMem spec: telepathy

Dec 8, 2026 · @Ric Harvey · Decisions recorded 2026-12-08 · Branch v7.3.x, branched from 7.2.0-rc2 (7a5dc8f)

## Summary and scope

Someone running OmniMem on three or four machines has three or four separate memories. A dead end recorded on the laptop doesn't stop the same mistake on the desktop. Today the only way round that is one OmniMem on a server that every agent reaches over the network, and hooks can't work that way: they need the store on the machine where the agent runs.

**Telepathy** keeps every machine's own store and syncs them with each other through OmniMem Cloud. Each machine:

- writes down what it changes;
- seals each change with the user's key;
- sends it to a relay;
- pulls and applies what the others sent.

Hooks keep reading a local SQLite file, which now holds what every machine has learnt.

The relay can't read what it carries. All merging happens on the user's machines.

In scope:

- Syncing memories, experience and dead ends, contradiction links and resolutions, trust, accepted skills, suppressions, and forgets between the machines on one OmniMem Cloud account.
- An outbox written in the change's own transaction, hybrid logical clocks, sealing with a key derived from the backup recovery code, and a merge rule for each kind of data.
- Questions in the panel for the conflicts that are a person's call.
- The relay on the Workers control plane (`omnimem-cloud-workers`): one ordered log per account, with snapshots for new machines and compaction.

Out of scope:

- Syncing settings.
- Sharing between different people's accounts (teams).
- Merging on the server.
- Syncing anything that belongs to one machine: OAuth, panel sessions, recall logs, context threads, daydream's index.

## Decisions

Ric decided (2026-12-08):

- **Name**: telepathy.
- **Merging happens on the machines.** The relay holds ciphertext and the metadata it needs to route it, never anything that could read a memory. That makes it a deliberate choice to let us see your data, and the only way to make that choice is to buy a hosted instance.
- **Settings never sync.** Each machine keeps its own `omnimem.env` and secrets.
- **Suppressions sync.** Suppressing a topic on one machine suppresses it on all of them.
- **The hosted instance stays in the product**, as the endpoint for hosted agents (claude.ai, Mistral's) that can't reach a laptop. It joins as one more machine and so holds the key. The user accepts that when they buy one, and the product and the pricing page say so plainly. Running your own reachable instance avoids it.
- **A telepathy-only plan** is the entry point, at about £2.50.

Interpretations taken here, to confirm:

- £2.50 is a month. A hosted instance includes telepathy.
- It ships in 7.3, not 7.2, which is at its second release candidate. It's off until a machine joins (`TELEPATHY`, default `false`).
- The sync key comes from the backup recovery code, so one code recovers backups and joins machines. It is a separate key (HKDF with its own `info`), so a leaked sync key opens no backup and the other way round.
- How many machines the £2.50 plan allows (five is suggested here).

## What the relay sees, and what it doesn't

It never sees:

- the content of any memory, tag, project name or key;
- which namespace a change touches;
- the recovery code or any key derived from it.

It does see:

- the account;
- which enrolled instance sent each change;
- when it was sent;
- its sealed size;
- the IP address it came from.

Batching changes and padding sealed sizes to fixed steps blurs the timing and size. This is phase 2.

The cloud doc's promise ("It never holds a memory … or anything that could read one") still holds for telepathy, and `docs/cloud.md` gains this list. A hosted instance is the one exception, and it is a separate product the user chooses.

## Architecture

```
machine A ─┐  outbox ─▶ seal ─▶ POST /telepathy/push   ┌─ Durable Object per account
machine B ─┼─────────────────────────────────────────▶ ├─ ordered log: seq, machine, time, size, ciphertext
hosted  H ─┘  ◀─ open ◀─ GET /telepathy/pull?after=n ─ └─ snapshots in R2 (sealed)
              apply (merge rules) ─▶ local store, audited as Actor::Telepathy
```

### The outbox

Every write that the audit log records also adds a row to `telepathy_outbox`, in the same transaction. The calls are `upsert`, `set_fields`, `set_fields_multi`, `set_fields_each`, `delete_many`, suppression's `set_add` and `set_remove`, and a restore. The audit log itself can't be the outbox: below `AUDIT_LOG=full` it holds no memory text.

A change is:

| Field | Meaning |
|---|---|
| `id` | A ULID. The receiving machine applies each change once, by this id |
| `origin` | The enrolled instance id that made it |
| `hlc` | A hybrid logical clock: wall milliseconds, a counter and `origin`, so the order is total and survives a machine whose clock is a little wrong |
| `kind` | `memory`, `fields`, `forget`, `suppress`, `unsuppress`, `link`, `resolution`, `trust`, `skill`, `project_state` |
| `key` | The memory key, topic or project |
| `body` | What changed: the whole record for `memory`, the field names and values for `fields` |

The outbox only records writes made on this machine. Writes made by applying another machine's change run under `enter(Actor::Telepathy, …)`, are audited as that actor, and are never added to the outbox, so nothing echoes forever.

### Sealing

Changes are sent in batches of up to 64 or 256 KiB, whichever comes first. A batch is sealed as backups are: ChaCha20-Poly1305 (`aws-lc-rs`), with a fresh nonce for each batch. The key is `HKDF-SHA256(backup seed, info = "omnimem-telepathy-v1")`.

The additional data is the format version, the origin instance id and the batch's first change id. That stops the relay or anyone else moving a batch to another machine's name or reusing it as another batch.

### The relay

The relay lives in `omnimem-cloud-workers`, with one Durable Object per account:

- `POST /telepathy/push` is signed with the instance's Ed25519 key, as reports are (`Via::Report`). The relay checks that the instance belongs to the account, gives the batch the next `seq` and stores it. It refuses a batch over 1 MiB, and an instance pushing more than its plan's rate.
- `GET /telepathy/pull?after=<seq>` returns the batches after `seq`, and waits up to 25 seconds when there are none, so a change reaches the other machines within seconds. It never returns a machine's own batches to it.
- The relay keeps only the columns in the diagram. It can't check what a batch says, so every machine treats incoming changes with the same suspicion as a restore: validated, size-capped, and never trusted to raise trust (below).

### Joining, and pairing

A machine joins with `omnimem telepathy join`, which needs:

1. the instance enrolled (`omnimem cloud enrol`);
2. the key, from the recovery code (`--code-stdin`, as `cloud backup` takes it), or by **pairing**.

Pairing works like this:

- `omnimem telepathy pair` on a machine that already has the key shows a short code.
- The new machine runs `omnimem telepathy join --pair <code>`.
- The two machines agree a key through the relay (X25519, authenticated by the code), and the sync key passes over it sealed.
- The relay sees only ciphertext.

A new machine starts from the latest snapshot, then pulls the log from the snapshot's `seq`.

The embedding model must match: a machine refuses to join when its `EMBEDDING_MODEL` differs from the account's (recorded, sealed, in the snapshot), and the panel says why. Vectors never travel. Each machine embeds what it receives, as the 6.x import already does.

### Snapshots and compaction

A snapshot is a full sealed backup of the synced data, without settings, plus the tombstones and the field stamps, taken up to some `seq`. One machine at a time takes it, holding a lease from the Durable Object. Once it is in R2, the relay deletes the log up to that `seq`.

Compaction is also how a forget leaves the relay. A forgotten memory's earlier changes sit in the log, sealed, until a snapshot replaces them. So a forget asks for a snapshot within 24 hours, and the account's snapshot happens at least weekly anyway.

A machine that has been offline longer than the log keeps (30 days) starts again from the snapshot, keeping whatever it wrote while away in its outbox.

## Merge rules

| Data | Rule |
|---|---|
| A new memory (any namespace, extracted facts included) | No conflict. Keys are ULIDs, unique across machines. Applied as an upsert |
| The same text remembered on two machines | Same content hash. Folded by the same rule an exact duplicate follows today on one machine (checked in phase 1). Near-duplicates are left to `find_duplicates` and the maintenance pass |
| Experience, abandoned approaches, breakthroughs, lessons | Only added to, so they merge. A dead end from any machine warns on every machine's hook |
| Tags, `licence`, `provenance`, `valid_from`, `valid_to`, archive, deprioritise, reinstate | Latest change wins, per field, by `hlc`. Each field's stamp is kept in `telepathy_stamps` |
| Forget | A tombstone, and it wins: a later change to a forgotten key is dropped. Each machine runs `delete_many`, so `scrub_forgotten` cleans its audit log. Tombstones are kept until the next snapshot after the log's 30 days |
| Suppress, unsuppress | Latest change wins, per topic. The panel shows which machine did it |
| Contradiction links | Only added to (links are never deleted), so they merge |
| A resolution | If the other machine had already seen the earlier one (its `hlc` is later than the resolution it replaces), it applies. Two resolutions of one pair made without seeing each other become a pending proposal in the panel, through `propose_resolution`, showing both. Nothing is chosen automatically |
| Trust | A change made after seeing the last one applies. Two different trust changes made without seeing each other put the memory back in dispute and ask in the panel. Incoming changes never raise trust where a person on this machine hasn't (as `restore_from_file` already refuses), except a confirm made by a person on another machine, which is the same person |
| An accepted skill | The accepted body travels. Compilation is deterministic, so machines with the same memories propose the same body. Two different bodies accepted without seeing each other become a pending proposal |
| Project state (`update_project_state`) | The latest from each machine is kept, and the briefing shows them together, labelled by machine (phase 4). The other project context fields are latest change wins |
| Enrichment | Only the machine that wrote a memory enriches it. The facts travel as memories |

A change the receiving machine can't apply (a newer format, a field it doesn't know, a failed validation) stops the pull at that change. It doesn't skip it. The panel says "update OmniMem to keep in sync", and the machine keeps pushing its own changes.

## What stays on each machine

- Settings and secrets.
- OAuth clients and tokens, panel sessions, sign-in codes, the instance lock.
- Recall logs, access counts and tool metrics.
- Caches, and the enrichment queue.
- Context threads (`meta:thread:`) and daydream's transcript index. What daydream writes into memory syncs.
- The audit log. Each machine audits what it applied, as `Actor::Telepathy` with the origin machine's label.

## Settings

| Name | Default | Meaning |
|---|---|---|
| `TELEPATHY` | `false` | Push and pull. `telepathy join` sets it |
| `TELEPATHY_FEEDS` | `false` | Whether this machine fetches the reading list (see open questions) |

`.env.example`, `packaging/linux/omnimem.env`, `docs/configuration.md` and the panel's catalogue move together.

## Commands and panel

- `omnimem telepathy join`, `pair`, `status` (machines, last push and pull, waiting changes, conflicts) and `leave` (stops syncing and keeps the local store as it is).
- The panel's Cloud section gains Telepathy:
  - the machines;
  - when each was last heard from;
  - the conflicts waiting, listed with the pending skills and contradictions;
  - the metadata the relay sees, spelt out.

## Schema

Version 8 adds `telepathy_outbox`, `telepathy_stamps`, `telepathy_tombstones` and `telepathy_state` (the pull position and lease). 7.2 refuses a version 8 store, so the 7.3 release notes say to back up first, as 7.1's did.

## Tests

- **Convergence**: three in-memory stores make random changes. A fake relay delivers them late, out of order, twice, and with machines going offline. When it settles, the synced data in all three is equal (property test).
- **Forget wins**: a forget racing an edit, a tag and a trust change leaves the memory gone everywhere, its audit text scrubbed everywhere, and its changes gone from the relay after the next snapshot.
- **Conflicts**: concurrent trust, resolution and skill changes become exactly one pending proposal on every machine. A change made after seeing the other applies with no proposal.
- **No echo**: applying a change adds nothing to the outbox.
- **Never plaintext**: every byte the fake relay stores is searched for each memory's content, key, tags and project name, and none is found.
- **Tampering**: a batch with a flipped bit, a batch replayed under another machine's id, and a batch moved to another `seq` are all refused.
- **Versions**: a newer format stops the pull at that change and nothing after it is applied.
- **Model mismatch**: joining with another `EMBEDDING_MODEL` is refused.
- **Real run**: three machines (Linux, macOS, Windows) on a staging relay. A dead end logged on one is stopped by the PreToolUse hook on another, and the time taken is recorded here.

## Phases

1. **Foundations** (this repo):
   - schema version 8, the outbox, clocks and stamps;
   - sealing, and a fake relay;
   - applying memories, experience, forgets and suppressions;
   - the convergence, forget, echo and plaintext tests.

   Nothing in this phase can conflict, and it already shares dead ends.
2. **The relay** (`omnimem-cloud-workers`):
   - push, pull and long-poll;
   - snapshots, leases and compaction;
   - `telepathy join`, `pair`, `status` and `leave`;
   - padding and batching;
   - the real run.
3. **Fields and conflicts**: latest-change-wins for the remaining fields; trust, resolutions and skills, with their panel questions.
4. **Project state, feeds, and the hosted instance**:
   - per-machine project state in the briefing;
   - the reading list;
   - a hosted instance joining by pairing;
   - the panel's Telepathy page;
   - the guides.

## Open questions

- **The reading list.** `feeds.yml` isn't a setting, so it could sync, with one machine fetching (`TELEPATHY_FEEDS`) and the articles travelling as knowledge. Or each machine could keep its own list.
- **Machines per plan**, and what a machine that has left does with memories it only got through telepathy (kept, is the suggestion, since they're the user's own).
- **Teams**: several people sharing one memory needs per-person keys and a say over who sees what. That is a different product, kept out of this design on purpose.
