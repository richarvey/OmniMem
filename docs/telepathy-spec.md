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
- **The hosted instance stays in the product**, as the endpoint for hosted agents (claude.ai, Mistral's) that can't reach a laptop. It joins as one more machine and so holds the sync key. The user accepts that when they buy one, and the product and the pricing page say so plainly. Running your own reachable instance avoids it. It joins by pairing with `--sync-key-only` (2026-12-08), so it never holds the backup key, and its owner, who usually has no shell on it, does it all from the panel's Telepathy page.
- **A telepathy-only plan** is the entry point, at $2.50 a month, for a group.
- **Groups** (decided with the build, 2026-12-08): OmniMem Cloud lets an account hold several instances, hosted ones included, in a group, and telepathy syncs the machines in one group. A person with a work group and a home group keeps the two apart.
- **Five machines to a group** (2026-12-08): the $2.50 plan covers a group of up to five machines.
- **The reading list syncs, and one machine fetches** (2026-12-08). `feeds.yml` entries travel as a set keyed by URL, each entry's settings latest change wins, removals kept as tombstones. Only a machine with `TELEPATHY_FEEDS=true` (default `false`) runs the RSS scheduler's fetching while it is joined to a group with telepathy on, and the articles travel as ordinary knowledge memories. A machine that isn't joined fetches as it always has. When no machine in the group fetches, status and the panel say so. `TELEPATHY_FEEDS` is per machine, like every setting.
- **Leaving keeps every memory** (2026-12-08), the ones that arrived from other machines included: they're the user's own.
- **Off until enrolled and joined.** A machine syncs only when it is enrolled in OmniMem Cloud, its group has telepathy switched on there, and `omnimem telepathy join` has been run on it. Nothing is recorded for syncing before that.

Interpretations taken here, to confirm:

- A hosted instance includes telepathy.
- It ships in 7.3, not 7.2, which is at its second release candidate. It's off until a machine joins (`TELEPATHY`, default `false`).
- The sync key comes from the backup recovery code, so one code recovers backups and joins machines. It is a separate key (HKDF with its own `info`), so a leaked sync key opens no backup and the other way round.
- Phase 3 (2026-12-08), to confirm:
  - What a machine held before it joined counts as nobody's call (`person: false`), since nothing records who made it. A skill accepted before joining arrives on the others to accept again there, rather than writing a skill on a guess. Trust doesn't wait (decided 2026-12-13, below).
  - A "person" is the panel, the CLI, or an agent's request a person accepted when asked (elicitation). A skill write under `HUMAN_APPROVAL=agent` is not one: its body waits for a person on the other machines.
- Trust, decided by Ric on 2026-12-13: a memory's trust travels as the machine that set it holds it, and the others take it, raised or lowered, whoever set it there (a person, `TRUST_ENRICHMENT=accepted`, an agent's resolution under `HUMAN_APPROVAL=agent`, or a trust held before joining). Holding raises back made every memory confirmed on one machine a candidate on the rest, to be confirmed again on each: an overhead that grows with every machine. For compliance, every machine logs which machine set each trust it takes: the audit row of the change (actor `telepathy`) carries `trusted_on` (that machine's instance id), `trusted_on_label`, `trusted_at` and `trusted_by_person`, kept after a forget, and the memory's page in the panel names the machine. A store an earlier 7.3 build held trust back on takes what its registers hold on its first turn (`Store::telepathy_take_held_trust`, once, `meta:telepathy:trust-taken`), audited the same way and sent nowhere.
  - While two skill bodies wait, every machine holds the one accepted last, so they agree; both were a person's acceptance.
  - Two trust changes that disagree put the memory in dispute with no `trust_prior`, so a later "both stand" returns it to its default trust.
  - The record format moved to 2, and the registers table joined schema version 8 rather than making a 9, since 7.3 is unreleased.
- Phase 4 (2026-12-08), to confirm:
  - Only `update_project_state` keeps a state per machine. `set_project_context` and `compile_project_context` write `current_state` as an ordinary field (latest change wins) and leave the per-machine states as they are.
  - `machine_states` is shown only once two or more machines have given a state, so one machine's state alone, and an unjoined store, return exactly what 6.x did.
  - A removed feed is latest change wins against a later re-add or edit (a person adding a feed back is a real change), unlike a forgotten memory, whose tombstone always wins. Feed tombstones are a URL and a clock, so a snapshot carries all of them, not only those under 30 days old.
  - Each machine says whether it fetches as a record of its own (`fetcher`), and "nobody fetches" counts only machines the relay currently lists in the group, since a machine that left can't take its record back. Two machines with `TELEPATHY_FEEDS=true` both fetch: it works, and pays twice, and status says so.
  - Whether the group is on comes from the relay's last answer: a joined machine that hasn't heard yet leaves fetching to the group, and one whose group is off, or that is in none, fetches.
  - A feed from elsewhere must pass the checks an uploaded reading list gets, unchanged, or it stops the pull (as any change a machine can't apply does). A feed this machine's checks refuse stays in its own `feeds.yml` and never travels.
  - The panel's **Keep only the sync key** is a joiner's choice too: given the recovery code, the machine keeps only the derived sync key; given the backup key by a pairing, it keeps only the sync key derived from it. It's ticked by default where the enrolment has a name under omnimem.cloud (Marketplace or hosted), which is the only sign this build can read.
  - The tray has no Cloud items, so it gains none for telepathy; the Settings item opens the panel, where the page is.
  - The record format moved to 3 (feeds, fetchers, and project states per machine, which a phase 3 machine would merge as one field), and `telepathy_entries` joined schema version 8.

## What the relay sees, and what it doesn't

It never sees:

- the content of any memory, tag, project name or key;
- which namespace a change touches;
- the recovery code or any key derived from it.

It does see:

- the account and the group;
- which enrolled instance sent each change;
- when it was sent;
- its sealed size, padded (below);
- the IP address it came from;
- when a snapshot was taken, by which machine, up to which `seq`, and its padded size;
- that two of the group's machines paired, and when.

Batching blurs the timing, and padding blurs the size. Every batch's plaintext is padded to a power of two, 1 KiB at the least, before it is sealed, and so is every snapshot's (after compression), so the relay learns a size to within a factor of two and no finer. A batch holding one short memory and one holding several look the same.

The cloud doc's promise ("It never holds a memory … or anything that could read one") still holds for telepathy, and `docs/cloud.md` gains this list. A hosted instance is the one exception, and it is a separate product the user chooses.

## Architecture

```
machine A ─┐  outbox ─▶ seal ─▶ POST …/telepathy/batches      ┌─ one Durable Object per group
machine B ─┼──────────────────────────────────────────────────▶ ├─ log: seq, machine, time, size, ciphertext
hosted  H ─┘  ◀─ open ◀─ GET …/telepathy/batches/<after> ────── └─ snapshots in R2, sealed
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
| `kind` | `memory`, `fields`, `forget`, `suppress`, `unsuppress`, `link`, `resolution`, `trust`, `skill`, `project_state`, `feed`, `fetcher` |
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

- `omnimem telepathy pair` on a machine that already has the key shows a short code, such as `427-K7MQ-2XWD`, good for ten minutes.
- The new machine runs `omnimem telepathy join --pair 427-K7MQ-2XWD`.
- The two machines run SPAKE2 through the relay, with the code as the password, and the key passes over what they agree, sealed.
- The relay sees two SPAKE2 messages, a confirmation and ciphertext. It can't test guesses at the code offline, which is the point of a PAKE: each guess costs it a live attempt, and a pairing takes three wrong ones before it is gone.

Both machines are already enrolled and in the same group, so the relay is only a mailbox between two instances it already knows. Wire protocol, "Pairing", has the messages.

What passes is the **backup key** unless the person pairing asks for less. Telepathy's key is derived from it, so a machine given the backup key is exactly a machine joined with the recovery code: its backups open with the same code, and it can pair the next one. That is what someone pairing their own laptop wants, and it means one recovery code still covers everything. `omnimem telepathy pair --sync-key-only` sends the derived sync key instead, kept in `cloud/telepathy.key`: a machine given only that syncs memories and can open no backup (which carry settings and secrets). Phase 4's hosted instance joins that way.

A new machine starts from the latest snapshot, then pulls the log from the snapshot's `seq`.

The embedding model must match: a machine refuses to join when its `EMBEDDING_MODEL` differs from the group's, which is the one the latest snapshot was taken with (recorded inside it, sealed). `omnimem telepathy join` fetches the snapshot and checks before it writes anything, and a running OmniMem checks again before it applies a snapshot or sends a batch, so a machine set up with another model never feeds the group. Vectors never travel. Each machine embeds what it receives, as the 6.x import already does.

### Snapshots and compaction

A snapshot is the group's synced state up to some `seq`: every synced memory with its stamps, the tombstones and the suppressed topics, in the same records a batch carries. One machine at a time takes it, holding a lease the relay grants through the ask. It is sealed with the sync key, sent to R2 in parts as a backup is, and once it is complete the relay deletes the log up to that `seq` and keeps only this snapshot.

The machine holding the lease takes the snapshot only once it has pulled to the head and pushed its whole outbox, so its store covers every batch up to the `seq` it names. Anything newer that slips in while it reads is harmless: records are state, so a machine that applies a snapshot and then a batch it already reflects ends up the same.

Snapshots are taken once a day when the log has anything past the last one, and sooner when the log passes 64 MiB. That daily one is also how a forget leaves the relay: a forgotten memory's earlier changes sit in the log, sealed, until a snapshot replaces them, so they are gone within about a day of the forget. Nothing tells the relay a forget happened.

A machine whose position is below the floor (it was away while the log was compacted) starts again from the snapshot. It applies it with the ordinary merge, so its own newer changes win field by field and its outbox stays to be sent, and then pulls on from the snapshot's `seq`.

Tombstones older than 30 days are left out of snapshots, so they don't pile up for ever. That would let a machine away for longer bring a forgotten memory back, so catching up from a snapshot does one more thing: a memory the snapshot doesn't mention, that this machine already had the last time it was fully in step, was forgotten while it was away, and is forgotten here too (an edit made to it while away loses, as it would to a tombstone). "Fully in step" is a clock reading kept with the pull position, taken when a pull reaches the head with nothing waiting in the outbox: every memory this machine held then had been sent or received, so it is in the log at or below the snapshot's `seq` and only a forget can have taken it out. A memory made while away is newer than that reading and is kept and sent, and so is one the relay refused as too large, which never left this machine and is listed in kv as staying. Each machine also keeps its own tombstones for good (they are a key and a clock each), so an old copy pushed by anyone is dropped by every machine that saw the forget. The one case left open is a machine that went away before it was ever fully in step (it joined, didn't finish its first pull, and stayed away more than 30 days): a memory it had received keeps its copy there, and if it edited that memory while away the edit goes back to the group, where machines that saw the forget drop it and machines that joined since don't.

## Wire protocol

This is the contract between OmniMem and `omnimem-cloud-workers`. It extends `docs/protocol.md` there. Every instance request is signed as that document says (`omnimem-cloud-v1`, method, path, timestamp, body SHA-256). The path is signed and the query string isn't, so anything that matters goes in the path.

### Groups (the owner)

Until accounts and the dashboard exist, these take `Authorization: Bearer <ADMIN_TOKEN>`, like the other owner routes:

- `POST /v1/groups` with `{"account": "…", "name": "home"}` answers `201 {"group_id": "grp_…"}`. A name is 1 to 64 letters, digits, spaces and `. _ -`, and is unique in its account.
- `GET /v1/groups?account=…` lists the account's groups. Each comes with:
  - its instances (id, label, last push and pull);
  - telepathy (`on`, `paid_until`);
  - the log's size and head.
- `PUT /v1/instances/<id>/group` with `{"group_id": "grp_…"}` puts an instance in a group, or `null` takes it out. An instance is in at most one group, and only a group of its own account (`409` otherwise). A group holds at most five machines (`TELEPATHY_MACHINES` in the Worker, five unless it says otherwise): a sixth answers `409` with `{"error": "this group has 5 machines, as many as it may hold"}`.
- `PUT /v1/groups/<group_id>/telepathy` with `{"on": true}`, and `"paid_until"`, works as a tunnel's switch does: switching on a group that isn't paid for answers `402`.
- `POST /v1/groups/<group_id>/telepathy/checkout` and `/billing` are Stripe's pages, as for backups, with `product: "telepathy"` and `group_id` on the subscription.
- `DELETE /v1/groups/<group_id>` deletes an empty group and its log (`409` while it holds an instance).

### Asking

```http
POST /v1/instances/<id>/telepathy/ask
{"key_id": "0123456789abcdef", "snapshot": true}
```

`key_id` is the first 16 hex digits of `SHA-256("omnimem-telepathy-key-id\n" || sync key)`, or `null` before the machine has a key. `snapshot` says the machine could take a snapshot (it has the key and nothing has stopped it); left out, it is false. The answer:

```http
200
{"on": true, "group_id": "grp_…", "key_id": "0123456789abcdef", "head": 42, "floor": 30,
 "machines": [{"instance_id": "inst_…", "label": "laptop", "pushed_at": 1796000000, "pulled_at": 1796000100}],
 "snapshot": {"snapshot_id": "snp_…", "seq": 30, "from": "inst_…", "at": 1796000050, "size": 8192, "parts": 1},
 "snapshot_due": {"lease": "lse_…", "until": 1796000900, "part_bytes": 16777216},
 "ask_again_seconds": 300}
```

- `snapshot` is the latest complete snapshot, or `null` before there is one.
- `snapshot_due` is there only when a snapshot is due and this machine, having said it could, now holds the lease (below, under Snapshots). `part_bytes` is the size of the parts the snapshot is to be sent in.

- `on` is false when the instance is in no group, or its group has telepathy off or unpaid. The answer still carries `on`, `group_id` (`null` when the machine is in no group) and `ask_again_seconds`, and leaves the others out, and the machine neither pushes nor pulls.
- `ask_again_seconds` is 300 normally, and 15 for ten minutes after the owner changes something in the dashboard.
- A machine keeps the `group_id` beside its pull position (in kv). When an ask returns a different `group_id` from the one stored, it sets its position back to 0 itself: the old group's batches can't open in the new one anyway, since `group_id` is in the additional data.
- `key_id` is the group's key: the first one any machine pushed with, kept until the log is empty again. A machine whose key differs is told so here and refused at push (`409`). That way two machines set up with different recovery codes never feed one log. `omnimem telepathy status` says plainly that the group was started with another recovery code, rather than show a bare 409.
- `head` is the newest `seq`, and `floor` is the `seq` the latest snapshot covers: the log keeps every batch after it and none before, and a pull may start from `floor` or anywhere above it. It is 0 before the first snapshot, which is phase 1's meaning too (a pull from 0 was always allowed). A machine whose position is below `floor` starts again from the snapshot.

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
- `410` when `after` is below `floor`: the batches it needs were compacted into the snapshot. The machine asks again, catches up from the snapshot the answer names, and pulls on from its `seq`.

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
{"v": 2, "model": "sentence-transformers/all-MiniLM-L6-v2", "records": [ … ]}
```

`v` is the record format. Phase 3 made it 2, for the registers and the fields phase 1 kept back (below), and phase 4 made it 3, for the reading list and a project's state per machine. A machine reads 1 to 3 and stops at anything else; an older machine stops at the first batch from an updated one and says to update, rather than drop or wrongly merge what it can't. A snapshot's JSON carries the same `v`.

padded with spaces (which JSON ignores, so a phase 1 machine reads a padded batch as it is) to the next power of two of at least 1 KiB, and never past what fits in the relay's 1 MiB once sealed.

`model` is the sender's `EMBEDDING_MODEL`. A batch from another model stops the pull, and the panel says why. Each record carries what one key looks like now, and when each part last changed:

```json
{"kind": "memory", "key": "mem:episodic:01M…", "stamps": {"content": "<hlc>", "tags": "<hlc>", …}, "fields": {"content": "…", "tags": [ … ], …},
 "registers": {"trust": [{"value": {"trust": "accepted"}, "vv": {"inst_a": "<hlc>", "inst_b": "<hlc>"}, "machine": "inst_a", "at": "<hlc>", "person": true}]}}
{"kind": "forget", "key": "mem:episodic:01M…", "hlc": "<hlc>"}
{"kind": "suppress", "topic": "…", "on": true, "hlc": "<hlc>"}
{"kind": "feed", "url": "https://…", "feed": {"url": "https://…", "name": "…", …} | null, "hlc": "<hlc>"}
{"kind": "fetcher", "machine": "inst_…", "on": true, "hlc": "<hlc>"}
```

A hybrid logical clock is written `<wall ms, 13 digits>-<counter, 4 digits>-<instance id>`, so comparing two as strings compares them as clocks. A machine takes in every clock it receives, so whatever its own wall clock says, its next change is later than anything it has seen.

What the records hold, exactly:

- `memory`: `stamps` names every synced field with the clock of its last change; `fields` holds the value of each one the memory has. A stamped field missing from `fields` was removed. Values are the stored strings, except `tags`, sent as the JSON array its text spells (and stored back as that text). The fields that never travel are one list in `omnimem-store/src/telepathy.rs` (`NOT_SYNCED`): the recall counts, `content_hash` (each machine works it out from the content), the vector, and a skill's pending `proposal`. Phase 3 took `trust`, `trust_prior`, `retired_at`, `contradictions`, `superseded_by` and `supersedes` off it.
- `registers` (format 2, optional): what latest-change-wins can't merge, as a multi-value register. `trust` holds a memory's `trust`, `trust_prior` and `retired_at`, which travel nowhere else. `skill` holds every field of a skill that travels; a skill (`mem:skill:`) record has empty `stamps` and `fields`, since it travels whole. Each side is one change: what it set (`value`), the clock of the latest change it had seen from each machine, its own included (`vv`), the machine that made it and when (`at`, which is `vv[machine]`), and whether a person made it (`person`). A side whose `vv` is at or past another's for every machine had seen that one and replaces it; two sides neither of which had seen the other are both kept. A machine that changes a register itself writes one side, after every side it held. The table `telepathy_registers` keeps them.
- `forget`: a tombstone wins outright. A `memory` record for a forgotten key is dropped, whenever it was made.
- `suppress`: `on` is whether the topic is suppressed after the change, and `hlc` when it changed.
- `feed` (format 3): one feed of the reading list, by URL, as the list keeps it after the checks an upload gets, or `null` once it was taken off. Latest change wins per feed.
- `fetcher` (format 3): whether a machine fetches the reading list (`TELEPATHY_FEEDS` there). Only that machine writes it, and a machine that never fetched sends none.
- A project context's `machine_states` field (format 3) is a JSON object from instance id to that machine's latest `{current_state, notes, updated_at, at}`, `at` its clock. It merges entry by entry, the later `at` winning, and is stored with its keys sorted so every machine holds the same bytes.

A batch that doesn't open (a flipped bit, the wrong group or sender, another key) is refused and passed over, since only the relay could have put it there, and the relay can drop batches anyway. One that opens but can't be applied stops the pull, as below.

Records are state, not operations. A machine that edits one memory five times between pushes sends it once, as it is now, with a stamp on each field. The receiver keeps, per field, whichever side has the later stamp.

That is the "latest change wins, per field" rule in the table below. It makes applying a record twice, or two records in either order, come out the same.

In phases 1 and 2 a memory's trust, its contradiction links and resolutions, and skills stayed out of the record. Phase 3 brought them in (format 2), with the merge rules below. Counts and recall bookkeeping never travel.

### Snapshots

A snapshot is due when the log holds anything past `floor` and either a day has passed since the last snapshot (or since the group's first batch, before there is one), or the log holds 64 MiB. The Worker decides that from D1 at each ask, and grants the lease to the first machine that says `"snapshot": true` while it is due. The lease is good for 15 minutes; while it is good nobody else is given it, and once it has run out the next machine to ask takes it over. A machine that still holds it is given the same one again. No snapshot work touches the Durable Object except the compaction at the end, which is one short call.

With the lease, the machine pushes its outbox, pulls until the answer says `"more": false`, and checks its outbox is still empty. Then `N` is its pull position, and it reads every synced record from its store in one transaction, seals the snapshot and sends it:

```http
POST /v1/instances/<id>/telepathy/snapshots
{"lease": "lse_…", "seq": 42, "key_id": "0123456789abcdef", "size": 8192, "parts": 1}

201
{"snapshot_id": "snp_…", "part_bytes": 16777216}
```

- `409` when the lease isn't this machine's or has run out, `key_id` isn't the group's, or `seq` is not above `floor` or is above `head`.
- `413` when `size` is over 256 MiB, or `parts` isn't `size` cut into `part_bytes`.

Then each part, signed over its digest as a backup's part is, and the end:

```http
PUT /v1/instances/<id>/telepathy/snapshots/<snapshot_id>/parts/<n>
X-OmniMem-Content-SHA256: <hex>
<bytes>

POST /v1/instances/<id>/telepathy/snapshots/<snapshot_id>/complete
{}

200
{"floor": 42}
```

Completing checks the parts in R2 add up, and that the lease is still this snapshot's (it may have run out, as long as nobody took it over). Then, in this order: the snapshot is the group's latest and `floor` is `N` in D1, the Durable Object deletes every batch up to `N`, and the previous snapshot is deleted from R2 and D1. Only the latest complete snapshot is kept. An upload never completed is deleted a day after it began.

Any machine in the group fetches the latest snapshot's parts in order:

```http
GET /v1/instances/<id>/telepathy/snapshots/<snapshot_id>/parts/<n>
```

Signed, with an empty body; `402` as for a pull, `404` for anything but the group's latest snapshot.

A snapshot is sealed in chunks, as a backup is, under its own key:

```
header    "OMNISNP1" || salt (32 random bytes)
file key  HKDF-SHA256(salt = salt, ikm = sync key, info "omnimem-telepathy-snapshot-v1")
chunks    ChaCha20-Poly1305(file key, nonce, aad, 64 KiB of the padded plaintext each, the last shorter or empty)
nonce     chunk number (8 bytes, big-endian) || 0 0 0 || 1 if last else 0
aad       header || group_id || "\n" || origin instance id || "\n" || seq (decimal)
```

So a snapshot moved to another group, passed off as another machine's, or put forward at another `seq` doesn't open, and one cut short or spliced doesn't either. The padded plaintext is `"OMNIMEM-SNAPSHOT-1\n"`, the length of what follows (8 bytes, big-endian), gzip of the JSON below, then zeros to the next power of two of at least 1 KiB:

```json
{"v": 1, "model": "sentence-transformers/all-MiniLM-L6-v2", "group_id": "grp_…", "seq": 42, "records": [ … ]}
```

The records are a batch's: a `memory` for every synced memory, with every stamp; a `forget` for every tombstone less than 30 days old; a `suppress` for every topic that has a stamp, on or off. Applying one is applying a batch of them, so it is idempotent, and the snapshot's id is kept with the batch ids applied.

Catching up: a machine that finds its position below `floor` (from an ask, or a `410`) fetches the latest snapshot, opens it, checks `model` and that `group_id` and `seq` match what the relay said, applies it, forgets locally what the snapshot drops (Snapshots and compaction, above), sets its position to `seq` if that is further on, and pulls on. It goes on pushing its outbox throughout. A snapshot from another model stops it before it applies or pushes anything.

### Pairing

The relay is a mailbox between two instances of one group, kept in D1, with small bodies (4 KiB at most) and no Durable Object. A pairing lasts ten minutes from when it was opened, then the relay deletes it.

The machine with the key (the holder) makes a secret of 8 Crockford base32 characters (40 bits) and opens a pairing with its first SPAKE2 message:

```http
POST /v1/instances/<id>/telepathy/pairings
{"msg": "<base64url>"}

201
{"pairing_id": "pai_…", "slot": 427, "expires_at": 1796000600}
```

`slot` is a number from 100 to 999 that no other open pairing in the group has. The code shown is the slot and the secret, `427-K7MQ-2XWD`. `409` when the instance is in no group, and `429` when the group has three pairings open.

The new machine (the joiner), in the same group, looks the slot up and answers:

```http
GET /v1/instances/<id>/telepathy/pairing-slots/427

200
{"pairing_id": "pai_…", "holder": "inst_…", "msg": "<base64url>"}

POST /v1/instances/<id>/telepathy/pairings/<pairing_id>/answer
{"msg": "<base64url>", "confirm": "<base64url>"}
```

`404` for a slot that isn't open in the joiner's group, or is the joiner's own; `409` when the pairing already has an answer waiting.

The holder looks at its pairing (`GET /v1/instances/<id>/telepathy/pairings/<pairing_id>`, every two seconds), which answers `{"state": "waiting"}` or `{"state": "answered", "joiner": "inst_…", "msg": "…", "confirm": "…"}`. It finishes SPAKE2 and checks the confirmation. If it is right it sends the key:

```http
PUT /v1/instances/<id>/telepathy/pairings/<pairing_id>
{"sealed": "<base64url>"}
```

and if it is wrong it opens the pairing again with a fresh first message, `{"wrong": true, "msg": "…"}`. The third wrong answer closes the pairing for good (`410` from then on, to both sides).

The joiner looks at the same pairing, and is answered `{"state": "answered"}` while it waits, `{"state": "refused", "tries_left": 2}` once its answer was wrong, or `{"state": "done", "sealed": "…"}` once, after which the pairing is deleted. So a code works once.

The cryptography, with `transcript = group_id "\n" pairing_id "\n" holder "\n" joiner`:

- SPAKE2 on Ed25519 (`spake2`, RustCrypto), the holder as A and the joiner as B, identities `omnimem-telepathy-holder` and `omnimem-telepathy-joiner`, password `"omnimem-telepathy-pair-v1\n" || secret`. The slot only finds the pairing (the relay gives it once the first message is made), and the transcript binds the pairing itself.
- From SPAKE2's key `K`: `HKDF-SHA256(salt "omnimem-telepathy-pair-v1", ikm = K, info = label "\n" transcript)`, with label `confirm` for the joiner's 32-byte confirmation and `seal` for the key that seals what passes.
- The joiner confirms first, and the holder sends nothing keyed by `K` until that checks out. An attacker (the relay included) who plays either side gets one guess at the code per session, and can't test guesses offline.
- What passes is `nonce (12 bytes) || ChaCha20-Poly1305(seal key, nonce, aad = transcript, plaintext)`, the plaintext `{"v": 1, "kind": "backup_key" | "sync_key", "key": "<base64url of 32 bytes>"}`.

The joiner keeps a backup key as `cloud/backup.key` (refusing, as `cloud backup setup` does, when it already has a different one) and a sync key as `cloud/telepathy.key`, which telepathy uses in preference to deriving one. Then it joins as with a recovery code.

## Merge rules

| Data | Rule |
|---|---|
| A new memory (any namespace, extracted facts included) | No conflict. Keys are ULIDs, unique across machines. Applied as an upsert |
| The same text remembered on two machines | Left to housekeeping, which is the rule an exact duplicate follows on one machine: `remember` refuses a near-duplicate where it can see one, and the maintenance pass (the briefing's housekeeping) archives the older copies of a duplicate cluster and keeps the newest by `created_at`. Both copies travel with their `created_at`, so every machine's pass keeps the same one; phase 3 made a tie go by key, so two copies made in the same instant fold the same way everywhere too. The archive is an ordinary change and travels. Folding when a record arrives isn't done: it would be a write nobody made, and the pass already converges |
| Abandoned approaches (`abandoned_approaches`) | Only added to, so a union: every item from both sides, the same item once, in one order (as the side that holds the union wrote it, else sorted). Two machines logging a dead end against one memory at once both keep both. A dead end from any machine warns on every machine's hook |
| Experience scores, breakthroughs, lessons, gotchas | Each is one value, so latest change wins, per field |
| Tags, `licence`, `provenance`, `valid_from`, `valid_to`, archive, deprioritise, reinstate | Latest change wins, per field, by `hlc`. Each field's stamp is kept in `telepathy_stamps` |
| Forget | A tombstone, and it wins: a later change to a forgotten key is dropped. Each machine runs `delete_many`, so `scrub_forgotten` cleans its audit log. Each machine keeps its tombstones for good; a snapshot carries those less than 30 days old, and a machine catching up from one forgets what it held that the snapshot no longer has (Snapshots and compaction) |
| Suppress, unsuppress | Latest change wins, per topic. The panel shows which machine did it |
| Contradiction links (`contradictions`) | Only added to (links are never deleted), so a union by the memory each link points at. One pair linked on two machines at once is one link: the one a model confirmed, else the one that sorts first, with their resolutions merged |
| A resolution (on a link) | One that holds the other in its history (`put_resolution` keeps what a resolution replaced there) was made after seeing it, and replaces it. Two made without seeing each other are both kept on the link: the one that settles the pair and was made last is its `resolution`, so a settled pair stays settled everywhere (`link_is_resolved`), and the other goes in `resolution.concurrent`. Every machine then lists one pending proposal for the pair, with the pending resolutions an agent left, showing both, each named by the machine that made it (a resolution carries `machine` once its machine has joined). Nothing is chosen automatically. A person's choice is an ordinary resolution made after both, so it replaces both everywhere, and taking it first takes back what the side not chosen did (its supersession's trust and end of validity, a both-wrong's rejection) |
| Supersession (`superseded_by`, `supersedes`) | What a resolution writes; latest change wins, per field |
| Trust (`trust`, `trust_prior`, `retired_at`) | A register. A change made after seeing the last one applies. Two that differ, made without seeing each other, put the memory back in dispute (`disputed`) and ask in the panel, each side named by its machine; a person's choice there (or `omnimem telepathy settle`) is a change made after both. An incoming change applies whether it raises or lowers trust, and whoever made it on its machine, so what one machine confirmed is confirmed on all of them (2026-12-13). The audit row of the change names the machine that set it (`trusted_on`, `trusted_on_label`, `trusted_at`, `trusted_by_person`). A memory that arrives new from a phase 1 or 2 machine carries no trust and takes what a restore gives it |
| An accepted skill | A register over the whole skill. The accepted body travels. Two different bodies accepted without seeing each other: every machine holds the one made last meanwhile and lists both in the panel's Skills page, each named by its machine, for a person to pick. A body is written on a machine only if a person accepted it (or it is the body there already): one written with nobody asked (`HUMAN_APPROVAL=agent` on its machine, or held before joining) waits for this machine's person in the same list, and a compile here proposes as it always has, behind the same gate |
| Project state (`update_project_state`) | The latest from each machine is kept in `machine_states`, merged entry by entry (each machine writes only its own). Once more than one machine has given one, the briefing and `get_project_context` add `machine_states`, newest first, labelled by machine. `current_state` and the other project context fields are latest change wins |
| The reading list (`feeds.yml`) | A set keyed by URL; each feed's settings latest change wins, and a removal is a tombstone with its clock (latest change wins against a re-add). Each machine notices what changed in its file since it last read or wrote it, and writes the group's list back into it, keeping its order |
| Who fetches the reading list | Each machine's own record, latest change wins. Only a machine with `TELEPATHY_FEEDS=true` fetches while in a group with telepathy on |
| Enrichment | Only the machine that wrote a memory enriches it. The facts travel as memories |

A change the receiving machine can't apply (a newer format, a field it doesn't know, a failed validation) stops the pull at that change. It doesn't skip it. The panel says "update OmniMem to keep in sync", and the machine keeps pushing its own changes.

Phase 3's conflicts land in the panel next to the pending skills and contradictions: resolutions with the pending resolutions and trust on the Contradictions page, skills on the Skills page. `omnimem telepathy status` lists them, each side numbered and named by its machine (the labels the relay gives the group's machines), and `omnimem telepathy settle <kind> <key> <side>` takes one side (trust and resolutions; a skill's body is chosen in the panel, which shows both). Settling is a person's act: no MCP tool reaches it, it is audited, and it travels as an ordinary later change.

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
| `TELEPATHY_FEEDS` | `false` | Whether this machine fetches the reading list for its group. Only read while it has joined a group with telepathy on: a machine that hasn't joined fetches as always |

`.env.example`, `packaging/linux/omnimem.env`, `docs/configuration.md` and the panel's catalogue move together.

## Commands and panel

- `omnimem telepathy join`, `pair`, `status` (machines, last push and pull, waiting changes, conflicts) and `leave` (stops syncing and keeps the local store as it is).
- The panel's Cloud section gains Telepathy (`/admin/cloud/telepathy`, phase 4), which does everything the commands do for an owner with no shell:
  - status: the group and whether it's on, the machines with when each last sent and read, the position against the head, the outbox, why it stopped, the conflicts waiting (linked to the Contradictions and Skills pages, where they're listed with the pending skills and contradictions), and who fetches the feeds;
  - join with the recovery code or by pairing, each with **Keep only the sync key**; show a pairing code (once, not cached, the holder's side running on in the background); leave;
  - the metadata the relay sees, spelt out.
  Every action is a POST behind the panel session and its same-origin check, and joining, pairing and leaving are audited (`telepathy_join`, `telepathy_pair`, `telepathy_leave`, under the key `telepathy`, with switches and counts only). A code typed in is answered in fixed words that never repeat it.

## Schema

Version 8 adds `telepathy_outbox` (the keys, topics, feeds and fetchers changed since they were last pushed), `telepathy_stamps`, `telepathy_tombstones`, `telepathy_batches` (the batch ids applied), from phase 3 `telepathy_registers` (each memory's trust register and each skill's), and from phase 4 `telepathy_entries` (the reading list and who fetches it). 7.3 is unreleased, so phases 3 and 4 added to version 8 rather than make a version 9; a development store already at 8 gains the tables when it opens, and its outbox is made again to take the new kinds. What `feeds.yml` held when last read or written is kv (`meta:telepathy:feeds-seen`). The pull position is kv (`meta:telepathy:`, which backups leave out). 7.2 refuses a version 8 store, so the 7.3 release notes say to back up first, as 7.1's did.

## Tests

- **Convergence**: three in-memory stores make random changes. A fake relay delivers them late, out of order, twice, and with machines going offline. When it settles, the synced data in all three is equal (property test).
- **Forget wins**: a forget racing an edit, a tag and a trust change leaves the memory gone everywhere, its audit text scrubbed everywhere, and its changes gone from the relay after the next snapshot.
- **Conflicts** (phase 3, `cloud_telepathy/tests.rs`): concurrent trust, resolution and skill changes become exactly one question on every machine, each side named by its machine; a change made after seeing the other applies with no question; a person's answer on any machine settles it everywhere, audited. Trust arrives as the machine that set it holds it, raised or lowered, and each machine's audit row names that machine, as does one for trust held before joining (`trust_travels_as_the_machine_that_set_it_holds_it_and_the_log_names_that_machine`, `trust_set_before_joining_arrives_as_it_was`, `trust_an_earlier_build_held_back_is_taken_once`). Links stay a union over random interleavings (24 seeds). A skill nobody accepted is written nowhere else until a person there accepts it, and a compile there writes nothing. Two dead ends logged at once on two machines are both kept, in one order. A version 1 batch from a phase 2 machine still applies. The randomised convergence test and the compaction one also change trust, add links, resolve them (as `put_resolution` does), log dead ends and write skills; they were run over 119 and 59 seeds before settling on the usual five.
- **No MCP path to trust** (`omnimem-mcp/tests/person_only.rs`): nothing in the crate that serves agents names `set_trust`, `confirm_from_source` or the conflict settling.
- **No echo**: applying a change adds nothing to the outbox.
- **Never plaintext**: every byte the fake relay stores is searched for each memory's content, key, tags and project name, and none is found.
- **Tampering**: a batch with a flipped bit, a batch replayed under another machine's id, and a batch moved to another `seq` are all refused.
- **Versions**: a newer format stops the pull at that change and nothing after it is applied.
- **Model mismatch**: joining with another `EMBEDDING_MODEL` is refused, from the snapshot's model, and a running machine on another model stops before it sends anything.
- **Compaction** (phase 2, `cloud_telepathy/tests.rs`): three machines make random changes over five seeds; one goes away, still changing things, while another takes a snapshot and the log is compacted; it comes back below the floor, catches up and sends what it did, and all three end equal. A fourth, new, starts from the snapshot and the log and ends equal too.
- **A forget through compaction**: a memory forgotten while a machine was away and editing it, then a snapshot old enough to drop the tombstone. It never comes back on any machine, nor on one that joins later, and nothing the relay holds (every batch and the snapshot, opened) mentions it. With the catch-up rule switched off, this test fails.
- **Leases**: two machines can't both take a snapshot, a lapsed lease is taken over by the next machine to ask, and the late holder's snapshot is refused. A snapshot waits until its machine has an empty outbox and something past the floor. On the relay: lease, due, compaction, the previous snapshot deleted, refusals, expiry (vitest).
- **Pairing**: success with either kind of key, a wrong code refused twice and the third closing it with nothing ever sealed, single use, expiry, and the key in no byte the fake mailbox saw, raw or in base64url. On the relay: the mailbox's states, groups and limits (vitest).
- **Padding**: sizes go to the next power of two from 1 KiB, two batches of different lengths seal to the same size, and a padded batch still applies.
- **Real run** (phase 2, 2026-12-08, one Linux arm64 host): the Worker under `wrangler dev --local` in Docker (Node 22), with a day shortened to 60 seconds and a 120-second lease in `.dev.vars`, and four OmniMem servers (debug build of `v7.3.x`), each its own data folder, `HOME` and `MCP_PORT`, `RSS_ENABLED=false UPDATE_CHECK=false`, driven over MCP. Three machines enrolled, were put in a group with telepathy on, joined (one with `join`, two with `join --code-stdin`) and converged on each other's memory 27 seconds after they started, 20 of them the loop's settle delay. A `remember` on one reached the other two in 5.5 seconds. One machine was stopped at position 5 after the others held a memory it had too; that memory was forgotten, two more were made, and 30 seconds later a machine took the snapshot (seq 7, 7 records, 2104 bytes sealed: 2048 padded, plus header and tag) and the log went to nothing. The stopped machine, restarted below the floor, caught up from the snapshot (two memories, one forget) and agreed with the others 26 seconds after it started. A fourth machine paired with one of the three: `telepathy pair` showed `171-D8MG-8YM2`, `telepathy join --pair` with it got the backup key (byte for byte the first machine's) 2.5 seconds later, checked the snapshot's model while joining, and all four agreed 27 seconds after it started. The Worker's whole local state (D1, the Durable Object, R2: 38 files, 6.7 MB) held none of the memories' words, keys or project, the recovery code, the pairing code, or the backup key in bytes or base64.
- **Phase 4** (`cloud_telepathy/tests.rs`, `omnimem-settings/tests/edges/telepathy.rs`, `tests/access.rs`, `omnimem-rss/tests/ingest.rs`): two machines' `update_project_state` both kept and shown together, newest first and labelled, on every machine, and in the briefing; one machine's alone adds nothing; an unjoined store's `update_project_state`, `get_project_context` and briefing byte for byte against their pinned output. The reading list converging over three machines with a rename and a removal made apart, a feed this version won't send staying put, and a fourth machine joining with a list of its own; the relay holding no URL or name. The fetch gate as a table, an unjoined folder fetching, and the scheduler fetching nothing while its gate is shut and fetching once it opens. "No machine fetches" on every machine until one does. The panel: sign-in and the same-origin check on every action, a wrong recovery or pairing code answered without repeating it, a new recovery code and a pairing code each shown once and not cached, joining and leaving audited as the panel's with no code in the log, leaving keeping every memory, and joining with only the sync key keeping no backup key. The randomised convergence and compaction tests now give project states, change the reading list and say who fetches.
- **Real run across operating systems** (still to do): three machines (Linux, macOS, Windows) on a staging relay. A dead end logged on one is stopped by the PreToolUse hook on another, and the time taken is recorded here.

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
2. **Snapshots and pairing**, done (2026-12-08):
   - snapshots, leases and compaction, with `floor` and `410`, and catching up from a snapshot, forgets included;
   - `telepathy pair` and `join --pair`, by SPAKE2;
   - padding;
   - five machines to a group;
   - the real run, on one host (the run across operating systems is still to do).
3. **Fields and conflicts**, done (2026-12-08):
   - record format 2, with registers for trust and skills, and `NOT_SYNCED` down to what belongs to one machine;
   - links and abandoned approaches as unions, resolutions merged by their history, supersession as ordinary fields;
   - skills only written elsewhere by a person; trust taken as its machine holds it (from 2026-12-13), with that machine logged;
   - the conflicts in the panel (Contradictions and Skills pages) and in `omnimem telepathy status`, settled with `omnimem telepathy settle` or in the panel;
   - the same text on two machines left to the maintenance pass, with its tie broken by key.
4. **Project state, feeds, and the hosted instance**, done (2026-12-08):
   - per-machine project state in the briefing and `get_project_context`;
   - the reading list, and one machine fetching it (`TELEPATHY_FEEDS`), with a warning when none does;
   - a hosted instance joining by pairing with only the sync key, from the panel;
   - the panel's Telepathy page;
   - the guide (`guides/telepathy.md`), linked from the README, the docs index and `docs/cloud.md`.

## Open questions

- **Telling a hosted instance apart.** The panel ticks **Keep only the sync key** where the enrolment has a name under omnimem.cloud, which Marketplace instances have; whether a hosted instance from OmniMem Cloud always has one too is for the control plane to settle. A flag in the enrolment answer would make it certain.

- **Teams**: several people sharing one memory needs per-person keys and a say over who sees what. That is a different product, kept out of this design on purpose.
