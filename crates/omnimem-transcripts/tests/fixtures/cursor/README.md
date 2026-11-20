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
