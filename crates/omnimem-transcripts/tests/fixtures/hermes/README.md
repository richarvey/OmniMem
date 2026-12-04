# Hermes Agent fixture

Two conversations in the `state.db` Hermes Agent keeps in its home folder.
None of it came from a real session: it was built by hand from the schema in
Hermes's source (`NousResearch/hermes-agent` at `d43602a`, 4 December 2026,
`persistence/sqlite/_schema_ddl.py`), and nothing here has been compared with
what a real install wrote. Values Hermes would work out for itself (ids,
`message_uid`s, a tool's own success message) are plausible and no more.

`state.sql` makes the database: `sessions` and `messages` with the columns
Hermes gives them (every column of `messages`; `sessions` without its billing
and housekeeping columns, which aren't read). It is kept as SQL so it can be
read and reviewed; the tests build it into the build's temporary folder.

The first conversation: a made-up project (`signal-box`), a prompt, `npm
test` exiting 1, a read of a file that isn't there, a `patch`, a retry that
passes, a correction from the person, a `write_file` and a background
command that never reports. Around it are the things that must not be read
as turns: the `system` prompt, a compaction's summary row, the prompt a
second time as compaction carried it forward (one `message_uid`, read once),
and an `observed` message from somebody else in a shared chat. One tool
result names a call that isn't there.

The second is a session still open (no `ended_at`, no `cwd`, no model),
with an assistant row whose `tool_calls` isn't JSON and an empty message. A
third session has no messages at all.

The two planted credentials are the ones every fixture carries
(`tests/common/mod.rs`): made up, never live.
