# Upgrading

Most 7 releases need nothing from you: install the new one over the old and start it. This page is for the ones that move the database to a new schema, which an older OmniMem then can't open, or that change a default. The [CHANGELOG](../CHANGELOG.md) has everything else.

Coming from 6.x is a different job, covered in the [quick start](quick-start.md).

## To 7.2

Take a backup first if you might go back. The first start moves the database to schema version 7, which adds the tables daydream keeps (where session logs are, how far each was read, what it found, and your own scrub rules). No memory changes, but 7.1 and older can't open the store afterwards.

Daydream reads nothing until you ask it to: **Daydream now** in the settings panel, `omnimem logs daydream`, or `DAYDREAM=hooks` to read each session as it ends. By default it stores no session text (`TRANSCRIPT_RETENTION=none`), only an index of what it read and what it found. See [daydream](daydream.md).

## To 7.1

Coming from 7.0.10 or older, take a backup first: the first start moves the database to schema version 6, and an older build can't open it afterwards. 7.0.12 had already made that move, so from there there's nothing to do.

The settings panel is no longer a window of the desktop app. It's served at `/admin` on the same port as MCP, behind its own sign-in, and it's on by default. If your OmniMem can be reached from other machines, read the note under 7.1.0 in the [CHANGELOG](../CHANGELOG.md) before you upgrade; `ADMIN_PANEL=false` turns the panel off.

## To 7.0.9

There's no schema change in 7.0.9, so you can go back to 7.0.8 without a backup. One default moves: `RECALL_WEAK_SCORE` is now 0.40, up from 0.35, so a few more hits come back marked `weak_match`. Nothing is dropped or reordered by it. Set `RECALL_WEAK_SCORE=0.35` if you want the old band back.

## To 7.0.8

7.0.8 adds [trust](features.md#trust). The first start moves the database to schema version 5, and 7.0.7 can't open it afterwards, so take a backup first if you might go back.

After the upgrade, every fact and preference OmniMem has extracted from your notes is a `candidate`: still recalled, ranked at 0.9 until you confirm it, and left out of the briefing and skill compiles. Your own notes, agents' memories and RSS articles are all `accepted` and don't move. On a real store with thousands of candidates, 58 of 60 top-five results stayed exactly where they were.

You can leave them as they are, confirm them on the settings panel's **Unconfirmed** page (one at a time, or everything extracted from one note), or confirm them all from a terminal:

```bash
omnimem trust list --limit 100000 --json | python3 -c 'import sys,json; print("\n".join(sorted({json.loads(l)["enriched_from"] for l in sys.stdin if json.loads(l).get("enriched_from")})))' > sources.txt
while read -r s <&3; do omnimem trust confirm-source "$s" --reason "confirmed in bulk"; done 3< sources.txt
```

Since 7.0.12 each `confirm-source` asks you to type the last six characters of the source's key, so this is for a handful of sources; for hundreds, the Unconfirmed page's Confirm all is quicker.

On a server install, run each `omnimem` as the service's user with its database: `sudo -u omnimem omnimem --db /var/lib/omnimem/omnimem.db trust ...`. To have new extractions believed from the start instead, set `TRUST_ENRICHMENT=accepted` on the Configuration page or in `omnimem.env`. It only affects what's extracted from then on.
