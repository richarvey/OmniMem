# GitHub Copilot (VS Code chat sessions) fixture

`user-data/` is laid out as a portable VS Code's user data folder is:
`User/workspaceStorage/<workspace id>/` with its `workspace.json` and
`chatSessions/`, and `User/globalStorage/emptyWindowChatSessions/`.

None of it came from a real session. It was built by hand from the types in
VS Code's source (`microsoft/vscode` at `464464d0`, 1.148, with the Copilot
extension in the same tree at 0.76.0), and nothing here has been compared with
a file a real install wrote. Values VS Code or Copilot would fill in for
themselves (ids, token counts, an agent's metadata, a terminal's theme) are
plausible and no more.

- `chatSessions/a7d4e2b9-….jsonl` is a mutation log, as VS Code has written
  sessions since 1.109: the session as its first line, then 28 lines that set
  a property, delete one, or push onto an array, some of them cutting the
  array short first (a terminal call saved while it ran, then rewritten as it
  ended). One line is a set with no value, which is how a property that became
  undefined is written.
- `chatSessions/a7d4e2b9-….json` is the flat file VS Code leaves beside a log
  once a session has one. It is stale, says so, and must not be read.
- `chatSessions/5b1f0c3e-….json` is a flat session in older shapes: a response
  part that is a bare string, a terminal call as `{kind, command, language}`
  with `isConfirmed: true`.
- `emptyWindowChatSessions/e2c8f4a6-….jsonl` is a session from a window with
  no folder open: one line, and no `workspace.json` to say where it was.
- `chat-export.json` is what "Chat: Export Chat…" writes for the first
  session: the requests alone, pretty-printed, with no session id.
- `replay-test/mutation-ops.jsonl` and `mutation-ops.expected.json` are a test
  vector for the log's replay: one line for each shape of entry the writer
  can emit, and the object they build. `a7d4e2b9-….replayed.json` is what the
  fixture's own log builds. None of the three is something VS Code writes.

The conversation: a made-up project (`chart-room`), a prompt, `npm test`
exiting 127, an install and a run exiting 1, a read, an edit, a run that
passes, a correction from the person, a second edit, a passing run and a
publish the person turns down. Around it are the things that must not be read
as turns: `thinking`, an edit shown as it was made (`textEditGroup`), an undo
stop, a request VS Code made on its own, and the Copilot extension's record
of its rounds, which says everything a second time.

Two made-up credentials are planted in the log and the export, in the prompt
and in the failing command's output, for the tests to prove they never come
out the other side of the gate. Neither was ever live.

`expected.json`, `expected-flat.json` and `expected-export.json` are what the
adapter and the gate make of them. To write them again after a deliberate
change: `UPDATE_GOLDEN=1 cargo test -p omnimem-transcripts --test copilot`,
then read the diff.
