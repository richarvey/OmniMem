# Mistral Vibe fixture

`logs/session/` is laid out as `$VIBE_HOME/logs/session/` is after an install
has been through all three major versions: one conversation, kept the three
ways Vibe has kept sessions.

None of it came from a real session. It was built by hand from the models in
Vibe's source (`mistralai/mistral-vibe` at `63dab302`, with the tags `v1.3.5`
and `v2.26.1` for the older shapes), and nothing here has been compared with
what a real install wrote. Values Vibe would work out for itself (ids, token
counts, a tool's own result fields beyond the ones the source names) are
plausible and no more.

- `session_20260110_101502_8c1e5b2a.json` is a 1.x session: one document,
  `{"metadata", "messages"}`, the system prompt as its first message, local
  times with no zone.
- `session_20261005_101502_3f9c2a7e/` is a 2.x session: `meta.json` and
  `messages.jsonl`, one message a line. Among the lines are a command the
  person ran themselves (`manual_shell`) and an `injected` message, neither
  of which is a turn.
- `unified/d41f7a06-…/` is a 3.x session in the Unified store. `CURRENT`
  names generation 21, whose manifest pools the transcript's first nine
  entries in two files under `chunks/`. The second exchange happened after
  that generation was written and is only in the journal: entries appended,
  one replaced (a file write recorded as running, then as done), an answer
  the harness discarded, a notice and a change of model. `checkpoint.json`
  and `runtime-state.json` are stubs holding only the keys the adapter reads;
  Vibe itself would not load them. The hashes are worked out the way the
  source describes, over JSON with sorted keys, and are not checked by the
  adapter.

The conversation: a made-up project (`lock-keeper`), a prompt, `pytest -q`
exiting 1, an edit, a retry that passes, a correction from the person, a test
file written and a last passing run. In 1.x and 2.x the failed run is a
`<tool_error>` with `Return code: 1` in its text; in 3.x it is a `completed`
effect whose `returncode` is 1.

Two made-up credentials are planted in each, in the prompt and in the failing
command's output, for the tests to prove they never come out the other side of
the gate. Neither was ever live.

`expected-v1.json`, `expected-v2.json` and `expected-unified.json` are what
the adapter and the gate make of them. To write them again after a deliberate
change: `UPDATE_GOLDEN=1 cargo test -p omnimem-transcripts --test vibe`, then
read the diff.
