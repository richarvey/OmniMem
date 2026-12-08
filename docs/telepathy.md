# Telepathy

If you run OmniMem on a laptop, a desktop and a server, you have three memories. A dead end you hit on the laptop doesn't stop the same mistake on the desktop, because the desktop has never heard of it. Telepathy fixes that. Each machine keeps its own store, so the hooks still read a local file and still answer in milliseconds, and the machines send each other what changed through OmniMem Cloud.

The relay in the middle can't read any of it. Everything is sealed on your machine before it leaves, with a key that never leaves, and all the merging happens on your machines.

It's $2.50 a month for a group, and it's off until you switch it on.

## What you need

- Each machine enrolled in OmniMem Cloud (`omnimem cloud enrol <code>`, see [cloud.md](cloud.md)).
- The machines in one **group** in the dashboard, with telepathy switched on for that group. A group is how you keep work and home apart: telepathy only ever syncs within one.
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

Joining queues every memory already on the machine, so what each one knew before reaches the others. A running OmniMem notices within a minute; there's nothing to restart.

`omnimem telepathy status` says whether this machine has joined, its group, whether telepathy is on there, the other machines and when each last sent and read, how far this one has read, and how much is waiting to go. If something has stopped it, it says why in words. The most likely one is that a machine was joined with a different recovery code: the group belongs to the first key that sent anything into it, and a machine with another key is turned away.

`omnimem telepathy leave` stops it. Nothing more is recorded or sent, and every memory on the machine stays exactly as it is, including the ones that arrived from elsewhere. They're yours.

Nothing about telepathy runs on a machine that hasn't joined. Nothing is recorded for it and nothing is sent: it costs a look for one file a minute.

## What travels, and what doesn't

In this first version:

- **Memories** in the episodic, knowledge, preference and project namespaces: what they say, their tags, project, licence and provenance, when they're valid from and to, whether they're active, archived or deprioritised, and their experience, dead ends and lessons included. Extracted facts travel as memories, so only the machine that wrote a memory sends it off to Claude for facts.
- **Forgets.** Forgetting a memory forgets it everywhere, and each machine scrubs its own audit log as a forget always has. A forget wins: an edit made somewhere else at the same time is dropped.
- **Suppressed topics.** Suppress one on any machine and it's suppressed on all of them.

Not yet: trust, contradiction links and how they were settled, and compiled skills. Those need a person's say when two machines disagree, and they come in a later version. Until then each machine keeps its own. A memory that arrives new takes the trust a restore would give it, so a fact extracted on one machine, or something daydream suggested, is still a candidate on the next one until you confirm it there.

Settings never travel. Each machine keeps its own `omnimem.env` and secrets.

When two machines change the same memory, each field goes to whichever changed it last, by a clock that copes with a machine whose own clock is a bit out. Two machines that edit different fields of one memory both keep their change.

## What OmniMem Cloud can and can't see

It can see:

- your account and the group;
- which of your enrolled machines sent each batch of changes;
- when it was sent;
- how big it is, sealed;
- the IP address it came from.

It can't see what any memory says, its tags, its project, its key, which namespace it's in, or anything else inside a batch. It never has your recovery code or any key made from it. The key that seals batches is derived from your backup key, and it's a different key: one can't open what the other sealed.

A batch is sealed with ChaCha20-Poly1305 over the group, the machine that sent it and the batch's own id, so the relay can't move a batch to another group, pass it off as another machine's, or replay it as a new one. A machine applies each batch once and refuses one that doesn't open.

## When it stops

A machine stops reading at a batch it can't apply, rather than skip it, and keeps sending its own changes. That happens when another machine runs a newer OmniMem that sends something this one doesn't understand (update OmniMem to carry on), or embeds with a different model (set the same `EMBEDDING_MODEL` on both). `omnimem telepathy status` says which.

The store moves to schema version 8 for this, which OmniMem 7.2 can't open, so back up before you upgrade.
