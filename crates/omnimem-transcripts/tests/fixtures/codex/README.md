# Codex fixture

`sessions/` is laid out as `$CODEX_HOME/sessions/` is: a folder per year,
month and day, and in it a `rollout-<local time>-<thread id>.jsonl`.

Neither file came from a real session. Both were built by hand from the types
in Codex's source (`openai/codex` at `bb5b9c62`, tree `codex-rs/`): the
`RolloutLine` envelope, `SessionMeta`, `TurnContextItem`, `ResponseItem`,
`EventMsg` and `TurnItem`, with the fields each one serialises. Nothing here
has been compared with a rollout a real install wrote, so the order of fields
in a line, and the order of an `item_completed` and the result it describes,
are what the source suggests and no more.

- `2026/11/20/…` is a paginated rollout as 0.171 writes one: every line has
  an `ordinal`, and each thing said or done has an `item_completed`. A made-up
  project (`harbour-log`), a prompt, a test run that fails with exit code 101,
  a patch, a retry that passes, a correction from the person, a file added
  with its test, and a command the person turns down. Around them are the
  lines that must not be read as turns: a `developer` message, the
  `<environment_context>` Codex injects as a `user` message, `reasoning`, and
  the `AgentMessage` and `task_complete` copies of what the model said.
- `2026/02/14/…` is a legacy rollout as 0.100 writes one: no `ordinal`, a
  `user_message` event for the prompt, `shell_command` with the exit code in
  the result's text only, and `apply_patch` as a function with a
  `patch_apply_end` event.

Two made-up credentials are planted in the paginated one, in the prompt and
in the failing command's output, for the tests to prove they never come out
the other side of the gate. Neither was ever live.

`expected.json` and `expected-legacy.json` are what the adapter and the gate
make of them. To write them again after a deliberate change: `UPDATE_GOLDEN=1
cargo test -p omnimem-transcripts --test codex`, then read the diff.
