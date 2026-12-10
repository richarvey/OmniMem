# Keeping Your Machines in Step with Telepathy

If you run OmniMem on a laptop, a desktop and a server, you've got three memories. The dead end you hit on the laptop on Tuesday doesn't stop your agent walking into it again on the desktop on Wednesday, because the desktop has never heard of it.

Telepathy fixes that. Every machine keeps its own OmniMem, so the hooks still read a file on the machine and still answer in milliseconds, and the machines send each other what changed through OmniMem Cloud. Everything is sealed on your machine before it leaves, with a key that never leaves, and all the merging happens on your machines. The relay in the middle carries the boxes; it can't open them.

At the end of this guide your machines share one memory: a dead end logged on one is stopped by the hook on the others, a project's state from each machine shows up in every briefing, and one reading list feeds them all.

It's €7, £6 or $8 a month for a group of up to five machines (a year costs eleven months), and it's off until you join.

## Before you start

You need:

- **OmniMem 7.3 or later on every machine.** Update them all together: a machine on an older build stops at the first change it can't read and says so, rather than drop part of it
- **An OmniMem Cloud account**, with telepathy paid for
- **The same `EMBEDDING_MODEL` everywhere.** Vectors never travel, each machine embeds what it receives, so they all have to agree. If you've never set it, they already do

The store moves to schema version 8, which 7.2 can't open, so [take a backup](../docs/upgrading.md) before you upgrade.

## Step 1: Enrol each machine

In the OmniMem Cloud dashboard, make an enrolment code for each machine, then run this on the machine:

```bash
omnimem cloud enrol <code>
```

Enrolling makes a key that stays on the machine, and from then on the machine signs everything it sends. Nothing about telepathy happens yet. [OmniMem Cloud](../docs/cloud.md) has the details, and exactly what an enrolled instance reports.

## Step 2: Put them in a group

In the dashboard, make a group (call it `home`, or `work`) and put the machines in it, then switch telepathy on for the group. A group is how you keep work and home apart: telepathy only ever syncs within one, and a group holds up to five machines.

**Switching it on in the dashboard doesn't start anything by itself.** It lets the group sync; each machine still has to join, in steps 3 and 4, because the key that seals your memories is made on your machines and OmniMem Cloud never has it. Until a machine joins, `omnimem telepathy status` on it says "Not joined".

## Step 3: Join the first machine

On whichever machine has the most in it:

```bash
omnimem telepathy join
```

Run every `omnimem telepathy` command the way that machine runs OmniMem: on a server installed from the `.deb` or `.rpm`, as its user (`sudo -u omnimem omnimem telepathy join`), and in the Flatpak through `flatpak run com.squarecows.OmniMem telepathy join`.

If it's never made a cloud backup key, joining makes one and prints a recovery code. **Write it down, somewhere that isn't this machine.** It's the same code that opens your cloud backups, and it's how the other machines join. If it already has one (you switched backups on before), joining uses it and prints nothing new: your existing recovery code is the one.

Joining queues everything already on the machine for the others. A running OmniMem notices within a minute; there's nothing to restart.

Rather click than type? The settings panel has a **Telepathy** page under **Cloud** (it appears once the machine is enrolled) that does everything in this guide.

## Step 4: Join the others

You've got two ways in. The first is the recovery code:

```bash
omnimem telepathy join --code-stdin
```

It asks for the code; paste it and press Enter. It's read from stdin so it never ends up in your shell history.

The second is pairing, which skips the code altogether. On a machine that has already joined (pairing from one that hasn't won't work, so do step 3 first):

```bash
omnimem telepathy pair
```

It shows a short code like `427-K7MQ-2XWD`, good for ten minutes and one machine. On the new one:

```bash
omnimem telepathy join --pair 427-K7MQ-2XWD
```

The two machines use the code to agree a key between themselves (it's SPAKE2, if you're curious) and the first one hands its key over, sealed. OmniMem Cloud carries their messages but can't test guesses at the code, and a wrong code is allowed twice more before the pairing closes. In the panel it's the **Add a machine** button on the joined machine and **Join by pairing** on the new one.

A new machine doesn't replay every change the group ever made. It starts from the group's latest snapshot and reads what came after.

**If this machine already has backups switched on**, it has a backup key of its own, and joining with another machine's key stops with "this instance already has a backup key, and it isn't that one". Every machine in a group shares one key, so this one has to give its own up first:

```bash
omnimem cloud backup forget-key
```

Then join again. The backups it made with its old key still open, but only with its old recovery code, so keep that if you might want one of them; from now on it backs up with the group's key, and the first machine's recovery code opens everything.

## Step 5: Check it's working

```bash
omnimem telepathy status
```

It tells you the group, whether telepathy is on there, every machine with when it last sent and last read, how far this one has read, what's waiting to go, and who fetches the feeds. If something has stopped it, it says why in words. The most likely one is a machine joined with a different recovery code: the group belongs to the first key that sent anything into it.

If you've just changed something and want it across now, or it stopped and you've fixed why, ask for a sync instead of waiting for the next one:

```bash
omnimem telepathy sync
```

```
Synced. Sent 3 changes and read 12 from your other machines.
```

The Telepathy page in the settings panel has the same thing as a **Sync now** button. Both ask the running OmniMem to do it, so the desktop app or `omnimem serve` has to be running. If it can't sync, it tells you why.

Then try it for real. Log a dead end on one machine:

```
log_abandoned("mem:episodic:...", "left-pad", "library", "unmaintained")
```

and a few seconds later ask an agent on another machine to install it. The hook stops it there too.

## A hosted OmniMem

claude.ai and Mistral's agents can't reach a laptop, so they need an OmniMem somewhere public. That can be one you run yourself, or a hosted one from OmniMem Cloud, and either way it joins the group like any other machine.

A hosted instance holds your sync key, because it has to read your memories to serve them. That's the deal with a hosted instance, and it's why it's a separate thing you choose. What it doesn't need is your backup key, which opens your cloud backups and the settings and secrets inside them. So join it with only the sync key:

1. On a machine you already have in the group, open the panel's Telepathy page and press **Add a machine** with **Send only the sync key** ticked (or run `omnimem telepathy pair --sync-key-only`)
2. On the hosted instance's panel, open Telepathy and type the code into **Join by pairing**. **Keep only the sync key** is already ticked there, since the instance has a name under omnimem.cloud

You don't need a shell on it for any of this. You can also join with the recovery code and **Keep only the sync key** ticked: the instance works out the sync key from the code and forgets the code.

If you'd rather nobody but you held a key at all, run your own reachable OmniMem instead: the [Tailscale](omnimem-setup-linux-tailscale.md) and [Cloudflare](omnimem-setup-linux-cloudflare.md) guides both get you there.

## Feeds

Your reading list (`feeds.yml`) is shared by the group. Add a feed on the laptop, rename one on the desktop, take one off on the server, and every machine's list follows, whichever order they hear about it in.

Only one machine needs to fetch them, though, or you'd pay for every summary five times over. Pick the one that's usually running and set this in its settings:

```bash
TELEPATHY_FEEDS=true
```

That machine fetches for the group, and the articles reach the others as ordinary knowledge memories. The rest stop fetching while they're in a group with telepathy on. Settings never travel, so this is set on that one machine and nowhere else.

If no machine in the group has it, `omnimem telepathy status` and the Telepathy page say so ("No machine in this group fetches feeds"), so your reading list can't quietly stop. A machine that hasn't joined fetches feeds exactly as it always has, whatever the setting says.

## Project state

Two machines calling `update_project_state` on the same project don't overwrite each other. Each machine's latest is kept, and when more than one machine has given one, the briefing and `get_project_context` show them together under `machine_states`, newest first, each labelled with the machine's name from the dashboard. So the laptop's "halfway through the migration" and the desktop's "fixed the build" both reach you on Monday morning.

## When two machines disagree

Most things merge on their own: each field goes to whichever machine changed it last, and things that are only ever added to (dead ends, contradiction links) simply join up. Some changes are your call, though, and latest-wins would make it for you:

- **Trust**, when one machine rejected a memory while another, not having heard, confirmed it
- **How a contradiction was settled**, when you settled the same pair two ways on two machines
- **A skill**, when two machines accepted different versions of it

OmniMem keeps both sides and asks you. They wait on the panel's Contradictions and Skills pages, each side named by the machine that said it, and the Telepathy page tells you how many are waiting. Pick one there, or from a terminal with `omnimem telepathy status` (which numbers them) and `omnimem telepathy settle`. Your choice goes to every machine like any other change. No agent can make it for you.

## What we can and can't see

OmniMem Cloud can see your account and the group, which of your machines sent each batch and when, how big it is sealed (to within a power of two, since everything is padded first), the IP address it came from, when a snapshot was taken, and that two of your machines paired.

It can't see what any memory says, its tags, its project, its key, which kind of memory it is, your reading list, your recovery code, a pairing code, or any key made from them. Your settings never travel, and nor does anything that belongs to one machine: sign-ins, recall counts, the audit log.

The full story, down to the bytes, is in [telepathy.md](../docs/telepathy.md) and the [spec](../docs/telepathy-spec.md).

## Leaving

```bash
omnimem telepathy leave
```

or **Leave telepathy** on the panel's Telepathy page. Nothing more is recorded or sent, and every memory on the machine stays exactly as it is, including the ones that came from your other machines. They're yours. The other machines carry on without it, and to take it out of the group for good, remove it in the dashboard.
