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

- Syncing memories, experience and dead ends, contradiction links and resolutions, trust, accepted skills, suppressions, and forgets between the machines in one **group** on an OmniMem Cloud account.
- Groups in OmniMem Cloud: an account can hold several instances, hosted ones included, and gathers them into groups. Telepathy works within a group.
- An outbox written in the change's own transaction, hybrid logical clocks, sealing with a key derived from the backup recovery code, and a merge rule for each kind of data.
- Questions in the panel for the conflicts that are a person's call.
- The relay on the Workers control plane (`omnimem-cloud-workers`): one ordered log per group, with snapshots for new machines and compaction.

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
- **A telepathy-only plan** is the entry point, at $2.50 a month, for a group.
- **Groups** (decided with the build, 2026-12-08): OmniMem Cloud lets an account hold several instances, hosted ones included, in a group, and telepathy syncs the machines in one group. A person with a work group and a home group keeps the two apart.
- **Off until enrolled and joined.** A machine syncs only when it is enrolled in OmniMem Cloud, its group has telepathy switched on there, and `omnimem telepathy join` has been run on it. Nothing is recorded for syncing before that.

Interpretations taken here, to confirm:

- A hosted instance includes telepathy.
- It ships in 7.3, not 7.2, which is at its second release candidate. It's off until a machine joins (`TELEPATHY`, default `false`).
- The sync key comes from the backup recovery code, so one code recovers backups and joins machines. It is a separate key (HKDF with its own `info`), so a leaked sync key opens no backup and the other way round.
- How many machines the $2.50 plan allows (five is suggested here).

## What the relay sees, and what it doesn't

It never sees:

- the content of any memory, tag, project name or key;
- which namespace a change touches;
- the recovery code or any key derived from it.

It does see:

- the account and the group;
- which enrolled instance sent each change;
- when it was sent;
- its sealed size;
- the IP address it came from.

Batching changes and padding sealed sizes to fixed steps blurs the timing and size. This is phase 2.

The cloud doc's promise ("It never holds a memory … or anything that could read one") still holds for telepathy, and `docs/cloud.md` gains this list. A hosted instance is the one exception, and it is a separate product the user chooses.

## Architecture

```
machine A ─┐  outbox ─▶ seal ─▶ POST …/telepathy/batches      ┌─ one Durable Object per group
machine B ─┼──────────────────────────────────────────────────▶ ├─ log: seq, machine, time, size, ciphertext
hosted  H ─┘  ◀─ open ◀─ GET …/telepathy/batches/<after> ────── └─ snapshots in R2, sealed (phase 2)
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

As built, the outbox is lighter than that table: a set of dirty keys and topics, each with the clock of its latest change, and the record is built from the row as it is when it is sent (state, not operations: see "A sealed batch" below). The table is what a record carries between them.

The outbox only records writes made on this machine. Writes made by applying another machine's change run under `enter(Actor::Telepathy, …)`, are audited as that actor, and are never added to the outbox, so nothing echoes forever.

### Sealing

Changes are sent in batches of up to 64 or 256 KiB, whichever comes first. A batch is sealed as backups are: ChaCha20-Poly1305 (`aws-lc-rs`), with a fresh nonce for each batch. The key is `HKDF-SHA256(backup seed, info = "omnimem-telepathy-v1")`.

The additional data is the format version, the origin instance id and the batch's first change id. That stops the relay or anyone else moving a batch to another machine's name or reusing it as another batch.

### The relay

The relay lives in `omnimem-cloud-workers`, with one Durable Object per group. The wire format is below, under Wire protocol.

- `POST /v1/instances/<id>/telepathy/batches` is signed with the instance's Ed25519 key, as every instance request is. The relay checks that the instance belongs to the account, gives the batch the next `seq` and stores it. It refuses a batch over 1 MiB, and an instance pushing more than its plan's rate.
- `GET /v1/instances/<id>/telepathy/batches/<after>?wait=10` returns the batches after `after`, and waits when there are none (OmniMem asks for 10 seconds; the relay allows 25). The Worker does the waiting, looking at the group's head in D1 once a second, and wakes the Durable Object only when there is something to send, since a Durable Object is billed for every second a request holds it open. A change reaches the other machines in about ten seconds at worst: a machine's own push waits for its held pull to come back. It never returns a machine's own batches to it.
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

## Wire protocol

This is the contract between OmniMem and `omnimem-cloud-workers`. It extends `docs/protocol.md` there. Every instance request is signed as that document says (`omnimem-cloud-v1`, method, path, timestamp, body SHA-256). The path is signed and the query string isn't, so anything that matters goes in the path.

### Groups (the owner)

Until accounts and the dashboard exist, these take `Authorization: Bearer <ADMIN_TOKEN>`, like the other owner routes:

- `POST /v1/groups` with `{"account": "…", "name": "home"}` answers `201 {"group_id": "grp_…"}`. A name is 1 to 64 letters, digits, spaces and `. _ -`, and is unique in its account.
- `GET /v1/groups?account=…` lists the account's groups. Each comes with:
  - its instances (id, label, last push and pull);
  - telepathy (`on`, `paid_until`);
  - the log's size and head.
- `PUT /v1/instances/<id>/group` with `{"group_id": "grp_…"}` puts an instance in a group, or `null` takes it out. An instance is in at most one group, and only a group of its own account (`409` otherwise).
- `PUT /v1/groups/<group_id>/telepathy` with `{"on": true}`, and `"paid_until"`, works as a tunnel's switch does: switching on a group that isn't paid for answers `402`.
- `POST /v1/groups/<group_id>/telepathy/checkout` and `/billing` are Stripe's pages, as for backups, with `product: "telepathy"` and `group_id` on the subscription.
- `DELETE /v1/groups/<group_id>` deletes an empty group and its log (`409` while it holds an instance).

### Asking

```http
POST /v1/instances/<id>/telepathy/ask
{"key_id": "0123456789abcdef"}
```

`key_id` is the first 16 hex digits of `SHA-256("omnimem-telepathy-key-id\n" || sync key)`, or `null` before the machine has a key. The answer:

```http
200
{"on": true, "group_id": "grp_…", "key_id": "0123456789abcdef", "head": 42, "floor": 0,
 "machines": [{"instance_id": "inst_…", "label": "laptop", "pushed_at": 1796000000, "pulled_at": 1796000100}],
 "ask_again_seconds": 300}
```

- `on` is false when the instance is in no group, or its group has telepathy off or unpaid. The answer still carries `on`, `group_id` (`null` when the machine is in no group) and `ask_again_seconds`, and leaves the others out, and the machine neither pushes nor pulls.
- `ask_again_seconds` is 300 normally, and 15 for ten minutes after the owner changes something in the dashboard.
- A machine keeps the `group_id` beside its pull position (in kv). When an ask returns a different `group_id` from the one stored, it sets its position back to 0 itself: the old group's batches can't open in the new one anyway, since `group_id` is in the additional data.
- `key_id` is the group's key: the first one any machine pushed with, kept until the log is empty again. A machine whose key differs is told so here and refused at push (`409`). That way two machines set up with different recovery codes never feed one log. `omnimem telepathy status` says plainly that the group was started with another recovery code, rather than show a bare 409.
- `head` is the newest `seq`, and `floor` the oldest still kept. A machine whose position is below `floor` has to start again from a snapshot. Snapshots are phase 2; until then the log isn't compacted and `floor` is 0.

### Pushing

```http
POST /v1/instances/<id>/telepathy/batches
X-OmniMem-Key-Id: 0123456789abcdef
X-OmniMem-Content-SHA256: <hex>
<the sealed batch, bytes>
```

Signed over the digest in the header, as a backup part is. At most 1 MiB. The answer is `201 {"seq": 43}`. The refusals:

- `400` when the body doesn't match `X-OmniMem-Content-SHA256`;
- `402` when the instance is in no group, or its group has telepathy off or unpaid;
- `409` for another key;
- `413` over the size;
- `429` past 120 batches a minute from one instance;
- `507` once the group's log holds 512 MiB.

### Pulling

```http
GET /v1/instances/<id>/telepathy/batches/<after>?wait=25
```

Signed, with an empty body. `after` is in the path so it is signed. It answers the batches with `seq > after`, oldest first, up to 4 MiB:

```http
200
{"batches": [{"seq": 43, "from": "inst_…", "at": 1796000200, "data": "<base64url>"}], "head": 43, "more": false}
```

- `head` is how far this answer reaches, and the next pull uses it as `after`. When `more` is false it is the log's newest `seq`, past the machine's own batches that were left out, so it never asks for them again. When `more` is true it is the last `seq` in the answer, and the machine never takes a newer head from an ask in its place. An answer carries at least one batch whenever there is one.
- With none waiting, the relay holds the request for up to `wait` seconds. Left out, there is no wait; over 25 is taken as 25; anything that isn't a whole number answers `400`. It answers as soon as a batch arrives, or with an empty list.
- `402`, as for a push, when the instance is in no group or its group is off or unpaid.
- An `after` beyond the log's head answers with the real, smaller `head`. The machine takes that as its position being wrong, sets it to that head and logs it.
- `410` when `after` is below `floor`.

Every signed request needs a timestamp newer than the last, to the second, so one machine sends at most one a second across everything it asks the cloud. A held pull is one of those, which is why a machine waits for it to come back before pushing again.

### A sealed batch

```
version   1 byte, 1
batch_id  26 bytes, a ULID in ASCII
nonce     12 bytes
sealed    ChaCha20-Poly1305(sync key, nonce, aad, plaintext)
aad       "omnimem-telepathy-v1\n" + group_id + "\n" + origin instance id + "\n" + batch_id
```

The sync key is `HKDF-SHA256(salt "omnimem-telepathy-v1", ikm = the backup key, info "sync")`.

The receiver builds the additional data from the group it is in, the relay's `from` and the batch's own id. So a batch moved to another group, or under another machine's name, doesn't open. A machine applies each `batch_id` once, so a batch sent twice, or replayed at another `seq`, changes nothing.

The plaintext is JSON:

```json
{"v": 1, "model": "sentence-transformers/all-MiniLM-L6-v2", "records": [ … ]}
```

`model` is the sender's `EMBEDDING_MODEL`. A batch from another model stops the pull, and the panel says why. Each record carries what one key looks like now, and when each part last changed:

```json
{"kind": "memory", "key": "mem:episodic:01M…", "stamps": {"content": "<hlc>", "tags": "<hlc>", …}, "fields": {"content": "…", "tags": [ … ], …}}
{"kind": "forget", "key": "mem:episodic:01M…", "hlc": "<hlc>"}
{"kind": "suppress", "topic": "…", "on": true, "hlc": "<hlc>"}
```

A hybrid logical clock is written `<wall ms, 13 digits>-<counter, 4 digits>-<instance id>`, so comparing two as strings compares them as clocks. A machine takes in every clock it receives, so whatever its own wall clock says, its next change is later than anything it has seen.

What the records hold, exactly:

- `memory`: `stamps` names every synced field with the clock of its last change; `fields` holds the value of each one the memory has. A stamped field missing from `fields` was removed. Values are the stored strings, except `tags`, sent as the JSON array its text spells (and stored back as that text). The fields that never travel in phase 1 are one list in `omnimem-store/src/telepathy.rs` (`NOT_SYNCED`): `trust`, `trust_prior`, `retired_at`, `contradictions`, `superseded_by`, `supersedes`, the recall counts, `content_hash` (each machine works it out from the content) and the vector. Skills (`mem:skill:`) don't travel until phase 3.
- `forget`: a tombstone wins outright. A `memory` record for a forgotten key is dropped, whenever it was made.
- `suppress`: `on` is whether the topic is suppressed after the change, and `hlc` when it changed.

A batch that doesn't open (a flipped bit, the wrong group or sender, another key) is refused and passed over, since only the relay could have put it there, and the relay can drop batches anyway. One that opens but can't be applied stops the pull, as below.

Records are state, not operations. A machine that edits one memory five times between pushes sends it once, as it is now, with a stamp on each field. The receiver keeps, per field, whichever side has the later stamp.

That is the "latest change wins, per field" rule in the table below. It makes applying a record twice, or two records in either order, come out the same.

In phase 1 a memory's trust, its contradiction links and resolutions, and its counts and recall bookkeeping stay out of the record. A memory that arrives new takes the trust a restore would give it. Phase 3 brings those fields in, with the conflict rules below.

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

## Switching it on

There is no setting that switches telepathy on. A machine syncs when, and only when:

1. it is enrolled (`cloud/instance.json`);
2. it has joined (`cloud/telepathy.json`, written by `omnimem telepathy join` and deleted by `leave`);
3. the cloud says its group has telepathy on, at each ask.

Before it joins, nothing is written to the outbox, so a machine that never joins pays nothing for the feature. When the group is switched off in the cloud, the machine stops pushing and pulling and keeps what it has.

## Settings

| Name | Default | Meaning |
|---|---|---|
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

Version 8 adds `telepathy_outbox` (the keys and topics changed since they were last pushed), `telepathy_stamps`, `telepathy_tombstones` and `telepathy_batches` (the batch ids applied). The pull position is kv (`meta:telepathy:`, which backups leave out). 7.2 refuses a version 8 store, so the 7.3 release notes say to back up first, as 7.1's did.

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

1. **Foundations, in both repositories.**
   - In OmniMem:
     - schema version 8, the outbox, clocks and stamps;
     - sealing;
     - applying memories, experience, forgets and suppressions as state records;
     - the client loop (ask, push, pull, apply), and `telepathy join`, `status` and `leave`;
     - the convergence, forget, echo, tamper and plaintext tests against an in-process fake relay.
   - In `omnimem-cloud-workers`:
     - groups (D1, the owner routes);
     - the relay as a Durable Object per group (ask, push, pull with a held wait);
     - Stripe for telepathy;
     - the protocol doc and tests.

   Nothing in this phase can conflict, and it already shares dead ends.
2. **Snapshots and pairing**:
   - snapshots, leases and compaction, with `floor` and `410`;
   - `telepathy pair`;
   - padding;
   - the real run across three machines.
3. **Fields and conflicts**: trust, contradiction links, resolutions and skills in the record, with their panel questions.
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
