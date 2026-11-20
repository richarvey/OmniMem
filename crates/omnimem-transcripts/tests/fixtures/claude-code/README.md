# Claude Code fixture

`projects/` is laid out as `~/.claude/projects/` is: one folder per working
directory, a `<session>.jsonl` in it, and a subagent's log under
`<session>/subagents/`.

The session file has the shape of a real one and none of its content. It was
made from a stretch of a session Claude Code 2.1.x wrote, like this:

1. Every event in the stretch was kept with all its keys, plus one event of
   each bookkeeping type the file held (`attachment`, `system`, `mode`,
   `cost-state` and so on).
2. Every string was replaced. Ids became made-up ids, the same one each time
   so the links between events survive. Only enumerated values were kept as
   they were: event types, roles, stop reasons and the names of Claude Code's
   own tools. Every number became 0.
3. The conversation was then written by hand: a made-up project
   (`tide-tables`), a prompt, a command that works, a file written, a build
   that fails with exit code 101, a fix, a retry that passes, a correction
   from the person, an edit and a last passing run.
4. Three events were added that must not be read as turns: an `isMeta` user
   event, a compaction summary, and an `api-request-blob` that repeats a
   message. The context line before the prompt was `isMeta` in the real
   session and still is, so it isn't a turn either.

Two made-up credentials are planted in it, one in the prompt and one in the
failing command's output, for the tests to prove they never come out the
other side of the gate. Neither was ever live.

`expected.json` is what the adapter and the gate make of the session. To
write it again after a deliberate change: `UPDATE_GOLDEN=1 cargo test -p
omnimem-transcripts --test claude_code`, then read the diff.
