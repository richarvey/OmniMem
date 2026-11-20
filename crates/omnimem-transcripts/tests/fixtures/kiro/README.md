# Kiro fixture

Kiro is closed source, and the only schema for any of its session stores that
can be read is its ancestor's: Amazon Q Developer CLI
(`aws/amazon-q-developer-cli` at `15cc8f3c`), which became Kiro CLI. This
fixture is that format and no other. There is nothing here for the Kiro IDE,
its export, or Kiro CLI 2.x and 3.x, because no schema for them is published
and one made up for a fixture would only test the making up.

None of it came from a real session. It was built by hand from the types in
that source (`ConversationState`, `HistoryEntry`, `UserMessage`,
`AssistantMessage`, `ToolUseResult`, `RequestMetadata`), and nothing here has
been compared with a file a real install wrote, of Amazon Q CLI or of Kiro.

- `amazon-q/data.sql` makes `data.sqlite3`. The `conversations` table is the
  migration's own text; each row's key is a working folder and its value a
  conversation as JSON. Two rows: the conversation below, and a short older
  one in another folder with no request metadata. `state` and `auth_kv` are
  there because the real file has them. `auth_kv` holds a made-up token so a
  test can show the table is never read. The database is kept as SQL so it
  can be read and reviewed; the tests build it into the build's temporary
  folder.
- `saved-conversation.json` is the first conversation as `/save` writes it:
  the same object, pretty-printed.

The conversation: a made-up project (`pilot-book`), a prompt, `cargo test`
exiting 101 (with `status: "Success"`, as the tool reports any command that
ran), a read, an edit, a retry that passes, a correction from the person, a
file write they answer with a message of their own instead of allowing, an
insert, and a last passing run. Around it are the things that must not be
read as turns: a use of the `thinking` tool and its result, the `transcript`
list that says everything a second time, the tool specifications, and an
environment variable in a message's context.

Two made-up credentials are planted in it, in the prompt and in the failing
command's output, for the tests to prove they never come out the other side of
the gate. Neither was ever live.

`expected.json` (both conversations, from the database) and
`expected-saved.json` are what the adapter and the gate make of them. To write
them again after a deliberate change: `UPDATE_GOLDEN=1 cargo test -p
omnimem-transcripts --test kiro`, then read the diff.
