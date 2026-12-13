# Telepathy

If you run OmniMem on a laptop, a desktop and a server, you have three memories. A dead end you hit on the laptop doesn't stop the same mistake on the desktop, because the desktop has never heard of it. Telepathy fixes that. Each machine keeps its own store, so the hooks still read a local file and still answer in milliseconds, and the machines send each other what changed through OmniMem Cloud.

The relay in the middle can't read any of it. Everything is sealed on your machine before it leaves, with a key that never leaves, and all the merging happens on your machines.

It's €7, £6 or $8 a month for a group of up to five machines (a year costs eleven months), and it's off until you switch it on.

## What you need

- Each machine enrolled in OmniMem Cloud (`omnimem cloud enrol <code>`, see [cloud.md](cloud.md)).
- The machines in one **group** in the dashboard, with telepathy switched on for that group. A group is how you keep work and home apart: telepathy only ever syncs within one. A group holds up to five machines.
- Each machine **joined** (below). Switching telepathy on for the group only lets it sync: the key that seals everything is made on your machines, so OmniMem Cloud can't join one for you.
- The same recovery code on every machine. It's the one `omnimem cloud backup setup` gave you, and if you haven't made one yet, joining makes it.
- The same `EMBEDDING_MODEL` everywhere. Vectors never travel: each machine embeds what it receives, so they have to agree on the model.

## Joining

On the first machine:

```bash
omnimem telepathy join
```

If it has no backup key yet, it makes one and prints the recovery code. Keep it somewhere that isn't this machine. On each of the others, give it that code:

```bash
omnimem telepathy join --code-stdin
```

Or skip the code altogether. On a machine that has already joined (`pair` on one that hasn't won't work), run:

```bash
omnimem telepathy pair
```

It shows a short code, something like `427-K7MQ-2XWD`, good for ten minutes and one machine. On the new one:

```bash
omnimem telepathy join --pair 427-K7MQ-2XWD
```

The first machine hands its key over, sealed, and the new one joins exactly as if you'd typed the recovery code: its backups open with the same code, and it can pair the next one. Both machines have to be enrolled and in the same group. The code never goes anywhere: the two machines use it to agree a key between themselves (SPAKE2, a PAKE), and OmniMem Cloud, which carries their messages, can't test guesses at it. A wrong code is allowed twice more, then the pairing closes and you start again. `--sync-key-only` sends only the key telepathy uses, so the other machine syncs but can't open your backups, which hold your settings and secrets.

A new machine doesn't have to work through every change the group ever made. It starts from the group's latest snapshot, then reads what came after. If the group's machines embed with a different `EMBEDDING_MODEL` from this one, joining says so and stops, since vectors don't travel and every machine has to agree.

Joining queues every memory already on the machine, so what each one knew before reaches the others. A running OmniMem notices within a minute; there's nothing to restart.

Every machine in a group shares one key. A machine whose backups were switched on before it joined already has a key of its own, and joining with another one stops with "this instance already has a backup key, and it isn't that one". `omnimem cloud backup forget-key` gives it up, then join again; its old backups open only with its old recovery code from then on. Joining the first machine reuses its key if it has one, and only makes (and prints) a new recovery code if it has none.

`omnimem telepathy status` says whether this machine has joined, its group, whether telepathy is on there, the other machines and when each last sent and read, how far this one has read, and how much is waiting to go. If something has stopped it, it says why in words. The most likely one is that a machine was joined with a different recovery code: the group belongs to the first key that sent anything into it, and a machine with another key is turned away.

`omnimem telepathy sync` syncs now. A running OmniMem keeps in step by itself: while telepathy is on it sends a change within about ten seconds and hears of one from elsewhere as it arrives. But after a problem it waits before trying again, up to five minutes, and with telepathy off for the group it only asks every so often whether that has changed. `sync` skips the wait: one push and one pull, straight away, and it prints how many changes went each way.

```bash
omnimem telepathy sync
```

```
Synced. Sent 3 changes and read 12 from your other machines.
This machine has read to 482 of 482. Waiting to go: 0.
```

The command doesn't do the syncing itself. It asks the running OmniMem (the desktop app or `omnimem serve`) and waits for its answer, because two processes syncing one store at once would trip over each other, and only the running one can make what it reads searchable. So OmniMem has to be running: if nothing takes the request up within 30 seconds, the command says so. When the sync can't be done it says why and exits with an error: the machine isn't enrolled or hasn't joined, it is in no group, telepathy is off for the group (not switched on, or not paid for), OmniMem Cloud can't be reached, or one of the reasons under [When it stops](#when-it-stops).

Everything here can be done from the settings panel too, on the **Telepathy** page in its Cloud section: joining with the recovery code or by pairing, showing a pairing code for another machine, where it stands, **Sync now**, and leaving. That's how you'd set up an instance you have no shell on, such as a hosted one. [The guide](../guides/telepathy.md) walks through it.

`omnimem telepathy leave` stops it. Nothing more is recorded or sent, and every memory on the machine stays exactly as it is, including the ones that arrived from elsewhere. They're yours.

Nothing about telepathy runs on a machine that hasn't joined. Nothing is recorded for it and nothing is sent: it costs a look for one file a minute.

## What travels, and what doesn't

- **Memories** in every namespace: what they say, their tags, project, licence and provenance, when they're valid from and to, whether they're active, archived or deprioritised, and their experience, dead ends and lessons included. Extracted facts travel as memories, so only the machine that wrote a memory sends it off to Claude for facts.
- **Trust**: whether OmniMem believes a memory, and what you confirmed or rejected.
- **Contradictions**: the links between memories that disagree, and how you settled each pair.
- **Skills** you accepted, body and all.
- **Forgets.** Forgetting a memory forgets it everywhere, and each machine scrubs its own audit log as a forget always has. A forget wins: an edit made somewhere else at the same time is dropped.
- **Suppressed topics.** Suppress one on any machine and it's suppressed on all of them.
- **Your reading list** (`feeds.yml`): a feed added, changed or taken off on any machine is added, changed or taken off on all of them. See [Feeds](#feeds).
- **Each machine's project state.** `update_project_state` on two machines keeps both: see [Project state](#project-state).

Settings never travel. Each machine keeps its own `omnimem.env` and secrets. Nor do the counts of how often a memory was recalled, or a skill draft you haven't accepted yet.

When two machines change the same memory, each field goes to whichever changed it last, by a clock that copes with a machine whose own clock is a bit out. Two machines that edit different fields of one memory both keep their change. Some things are only ever added to, and those simply join up: a dead end logged against the same memory on two machines at once is kept twice over, once each, and so is a contradiction link.

## Feeds

The reading list is the group's. Each feed is matched by its URL, its settings go to whichever machine changed them last, and one taken off stays taken off, rather than come back from a machine that hadn't heard. `feeds.yml` is still the file each machine reads and the panel's RSS feeds page edits: OmniMem notices what changed in it before it sends, and writes it when the group's list changes, keeping its order. A feed this version wouldn't send (one that fails the checks an uploaded list gets) stays in that machine's file and goes nowhere.

One machine fetches for everyone: the one with `TELEPATHY_FEEDS=true`. Its articles reach the others as ordinary knowledge memories, so a summary is paid for once. The others don't fetch while they're in a group with telepathy on; a machine that hasn't joined, or whose group is off, fetches as it always has. Settings never travel, so set it on one machine that is usually running. If none in the group has it, `omnimem telepathy status` and the Telepathy page say "No machine in this group fetches feeds", so it can't stop without anyone noticing. Two with it both fetch, which works and pays twice.

## Project state

`update_project_state` on two machines that hadn't heard from each other would lose one of them if it were an ordinary field. So each machine's latest is kept beside the others', and when more than one machine has given one, `get_project_context` and the briefing's `project_context` add `machine_states`: each machine's state, notes and time, newest first, labelled with the machine's name in OmniMem Cloud (`this_machine` marks this one). `current_state` is still the latest of them. A store that hasn't joined never has `machine_states`, so its results are what 6.x's were.

## When two machines disagree

Some changes are your call, and latest-wins would quietly make it for you. So when two machines change one of these without either having seen the other's change, OmniMem keeps both and asks you:

- **Trust.** Say you rejected a memory on the laptop while the desktop, not having heard, marked it superseded. Both machines put it back in dispute, and the settings panel's Contradictions page lists it with each side and the machine that said it.
- **How a contradiction was settled.** Settle the same pair two different ways on two machines and the pair stays settled (it won't start warning again), but both resolutions sit side by side with the others waiting for you on the Contradictions page.
- **A skill.** Accept two different versions of one skill on two machines and the Skills page shows both bodies.

A change made after seeing the other one isn't a disagreement: it just applies. And nothing here is ever chosen for you. Pick a side in the panel, or from a terminal with `omnimem telepathy status` (which lists what's waiting, numbered) and `omnimem telepathy settle`, and your choice goes to every machine like any other change.

Trust travels as it is. A memory you confirmed on the laptop is confirmed on the desktop too, and so is one you rejected, so you never confirm the same memory twice. That includes what you confirmed before a machine joined, and a fact a machine accepted on its own because its `TRUST_ENRICHMENT` says so. Each machine keeps a record of where the trust came from: its audit log names the machine that set it, when, and whether a person did it there, and a memory's page in the settings panel says "Telepathy brought this trust from" and the machine. That record stays even after the memory is forgotten, since it names a machine, not what the memory said.

Skills are the one thing that still waits for you. A skill body nobody accepted (written by an agent with `HUMAN_APPROVAL=agent` on its machine, or accepted before that machine joined) isn't written on the others: it waits on their Skills page until you accept it there.

The same memory remembered on two machines (the same words, typed twice) is tidied up the way a duplicate on one machine is: the maintenance pass keeps the newest copy and archives the rest, and every machine picks the same one.

## Snapshots

Once a day, if anything has changed, one of your machines takes a snapshot: everything that travels, as it stands, sealed with the same key as everything else. OmniMem Cloud keeps that one snapshot and the changes after it, and deletes the rest. That keeps the log small, and it's how a forgotten memory leaves the cloud: its old changes are gone within about a day of the forget. Nothing tells OmniMem Cloud a forget happened.

A machine that was switched off while that happened (a laptop in a drawer for a month) starts again from the snapshot when it comes back, and then sends whatever it did while it was away. The snapshot keeps forgets for 30 days; a machine away for longer still drops what was forgotten in the meantime, because it remembers which memories it had already shared and treats one the snapshot no longer has as forgotten. Anything it made while away is kept and sent.

## What OmniMem Cloud can and can't see

It can see:

- your account and the group;
- which of your enrolled machines sent each batch of changes;
- when it was sent;
- how big it is, sealed, to within a power of two: every batch and snapshot is padded before it's sealed, 1 KiB at the least;
- the IP address it came from;
- when a snapshot was taken, by which machine and how big it is;
- that two of your machines paired, and when.

It can't see what any memory says, its tags, its project, its key, which namespace it's in, your reading list, or anything else inside a batch. It never has your recovery code or any key made from it. The key that seals batches is derived from your backup key, and it's a different key: one can't open what the other sealed.

A batch is sealed with ChaCha20-Poly1305 over the group, the machine that sent it and the batch's own id, so the relay can't move a batch to another group, pass it off as another machine's, or replay it as a new one. A machine applies each batch once and refuses one that doesn't open.

## When it stops

A machine stops reading at a batch it can't apply, rather than skip it, and keeps sending its own changes. That happens when another machine runs a newer OmniMem that sends something this one doesn't understand (update OmniMem to carry on), or embeds with a different model (set the same `EMBEDDING_MODEL` on both). `omnimem telepathy status` says which. Trust, contradictions and skills came in a newer format than the first 7.3 development builds read, and the reading list and project states in a newer one again (format 3), so update every machine together.

The store moves to schema version 8 for this, which OmniMem 7.2 can't open, so back up before you upgrade.
