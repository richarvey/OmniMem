# OpenCode fixture

One conversation, kept the three ways OpenCode has kept sessions. None of it
came from a real session: it was built by hand from the schemas in OpenCode's
source (`anomalyco/opencode` at `8e1c6a43`, with the tags `v1.1.65`, `v1.2.0`
and `v1.19.6` for the older shapes), and nothing here has been compared with
what a real install wrote. Values the client would work out for itself (ids,
token counts, costs, `seq` gaps, a tool's own success message) are plausible
and no more.

- `legacy-json/storage/` is the tree a 1.1.x install keeps under its data
  folder: `session/<project>/<session>.json`, `message/<session>/<id>.json`
  and `part/<message>/<id>.json`.
- `sqlite-v1/opencode.sql` makes the `opencode.db` of 1.2 to 1.19: the table
  definitions are the ones in OpenCode's migrations, and each `data` column
  holds the tree's JSON without the ids the row's columns carry.
- `sqlite-v2/opencode.sql` makes the `opencode.db` of 2.x: `session_v2`,
  `session_message` and `session_part`. One assistant row keeps its content
  inline, as a row written before part rows existed does. The 1.x tables are
  there too, as they are after an upgrade, holding a stale copy of the same
  session (which must be read once, from the new tables) and one session the
  importer hasn't reached (which must still be read).

The databases are kept as SQL so they can be read and reviewed; the tests
build each one into the build's temporary folder.

The conversation: a made-up project (`signal-box`), a prompt, `npm test`
exiting 1, a read of a file that isn't there, an edit, a retry that passes, a
correction from the person, a second edit and a last passing run. Around it
are the things that must not be read as turns: a `synthetic` text part,
reasoning, a compaction's summary, and in 2.x a `synthetic` message, a command
the person ran themselves (`shell`), a `compaction` and the `idle` markers.

Two made-up credentials are planted in each, in the prompt and in the failing
command's output, for the tests to prove they never come out the other side of
the gate. Neither was ever live.

`expected-json.json`, `expected-v1.json` and `expected-v2.json` are what the
adapter and the gate make of them. To write them again after a deliberate
change: `UPDATE_GOLDEN=1 cargo test -p omnimem-transcripts --test opencode`,
then read the diff.
