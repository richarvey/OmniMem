# Cursor fixture

`projects/` is laid out as `~/.cursor/projects/` is reported to be: a folder
named after the working folder's path, and in it `agent-transcripts/` with a
folder for each conversation, a subagent's transcript under `subagents/`, and
the older flat `.txt` files beside them.

Nothing here came from a real session, and unlike the other fixtures it isn't
built from source either. Cursor is closed source and publishes no schema for
these files. The shape is the one in the format notes, which rest on a user's
description of a real 87-row transcript from July 2026 (every line is `role`
and `message`, every block is `text` or `tool_use`, there are no ids, results
or times), posts by people answering as Cursor staff (tool results are left
out on purpose), and what one third-party parser expects. Treat every detail
as reported, not known.

- `7c2e9b14-…/7c2e9b14-….jsonl` is a transcript in that shape, with the
  `turn_ended` rows older files are said to have. A made-up project
  (`ledger`), a prompt, a test run, a file read, an edit, the test run
  again, a correction from the person, the edit undone, a file written.
  There is nothing in it to say the first test run failed and the second
  passed: the transcript has no results, and that is the point of the test.
- `7c2e9b14-…/subagents/explore-1.jsonl` is a subagent's transcript. The
  file's name is a guess: only the folder is reported.
- `earlier-session.txt` is the older text form, known only from the markers
  the third-party parser looks for (`user:`, `A:`, `[Thinking]`, `[Tool
  call]`, `[Tool result]`). How arguments and results are laid out under the
  markers is not known, and the layout here is made up. It is a fixture for
  the markers and nothing else.

Two made-up credentials are planted in the transcript: one in the prompt, and
one in what the model says the failing command printed, since a tool's own
output is never there. Neither was ever live.

`expected.json` and `expected-text.json` are what the adapter and the gate
make of them. To write them again after a deliberate change: `UPDATE_GOLDEN=1
cargo test -p omnimem-transcripts --test cursor`, then read the diff.

## Cursor's own store (`store/state.sql`)

`store/state.sql` makes `state.vscdb`, the SQLite file Cursor keeps its chats
in, which OmniMem reads only when `DAYDREAM_CURSOR_STORE=on`. Cursor is closed
source and publishes no schema for it. This fixture, and the reader it tests
(`src/cursor_store.rs`), are built from the source of open-source tools that
read the file on real installs: what their parsing code expects is evidence of
what real stores hold, and only what several agree on is used. Nothing here
came from a real store, and neither the fixture nor the reader has been
compared with one.

The sources read, with the commit and date of each: specstoryai/getspecstory
(2c76031, 2026-11-20), kenn-io/agentsview (2d65b29, 2026-11-20),
NotYaz/agent-trail (480bed0, 2026-11-10), Pythia-Software/pharos (ab2524c,
2026-11-19), nikolaylosev/sessionlens (cf33705, 2026-11-08), knodemd/knode
(bff7314, 2026-11-18), kkrlstrm/cursor-logger (ec814de, 2026-09-28),
S2thend/cursor-history (b40612e, 2026-10-26), SherinBloemendaal/chatkeep
(c6230d8, 2026-11-12), getagentseal/codeburn (c08d761, 2026-11-20),
chaybits/ectype (e7ff2bd, 2026-10-11), mikhailsal/cursor-chronicle (66f8f17,
2026-07-20) and sixteen more, from 2024 to November 2026, together with ten
of their issues that quote real rows. Microsoft's VS Code source, which
Cursor is built on, gives the `ItemTable` definition.

What the fixture holds, each as those sources describe it:

- a current conversation (`_v` 18) whose message order is in
  `composerConvHeaders:` pages, not in its own row, as stores written since
  mid 2026 have it. Its messages have ids with `/s:` and `/t:` suffixes and a
  tool call id with a newline in it. In it: a prompt, a terminal command that
  the tool reports as `completed` and whose exit code says failed, a file
  read, an edit, the command passing, a correction, and a command the person
  declined
- a sub-agent's conversation, with its parent's id
- an older conversation (`_v` 3): headers in its own row, times in
  `timingInfo`, arguments as objects, and an exit code written only because
  it isn't 0
- the oldest form: no version, and the messages in the conversation's row
- two that must not be read: one in a version no source describes (`_v` 99),
  and one whose second page of headers is missing
- everything else the table holds and the reader must leave alone, each
  marked `never-read-…` so a test can show it: file contents
  (`composer.content.`), what was sent to the model (`agentKv:blob:`),
  checkpoints and diffs, a message's attached context, a file read's
  contents, an edit's new text, thinking, an unsent draft, a conversation's
  encryption key, and in `ItemTable` Cursor's sign-in token

The same two made-up credentials are planted, in the prompt and in the
failing command's output.

`expected-store.json` is what the reader and the gate make of it:
`UPDATE_GOLDEN=1 cargo test -p omnimem-transcripts --test cursor_store`.
