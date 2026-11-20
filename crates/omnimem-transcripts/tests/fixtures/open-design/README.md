# Open Design fixture

Open Design is open source, and this fixture is built from its source
(`nexu-io/open-design` at `667f1946`, 0.27.2): the tables in
`apps/daemon/src/db.ts`, the events in `packages/contracts/src/api/chat.ts`
(`PersistedAgentEvent`) and the export in
`apps/daemon/src/transcript-export.ts`.

None of it came from a real session. It was built by a script from those
types, and nothing here has been compared with a file a real install wrote.

- `store/app.sql` makes `app.sqlite`, the daemon's store. The chat tables are
  as `migrate()` leaves them, with the columns its later `ALTER TABLE`s add.
  `app_settings` is there with a made-up value so a test can show that no
  table but the chat ones is read. The database is kept as SQL so it can be
  read and reviewed; the tests build it into the build's temporary folder.
- `transcript.jsonl` is what a "finalize" or "handoff" writes into a
  project's folder as `.transcript.jsonl` (schema version 2): the same
  conversations, as blocks.

One made-up project, "Ledger landing page", with four conversations:

- **Hero section**, answered by `qwen`: a prompt, `npm run build` failing, a
  file written, the build passing, a correction from the person, and an
  edit. The last assistant row is a run the daemon never finished folding:
  the row has its first events and the rest are still in
  `message_event_batches`, one of them of a kind this adapter has never
  heard of.
- **Headline**, answered by `codex`. Codex keeps its own rollout of this, so
  the adapter leaves the conversation to the Codex adapter and doesn't read
  it from the database. The export doesn't say who answered, so there it is
  read.
- **Fonts**, answered by `amr`, Open Design's bundled agent, which has no
  other log.
- A conversation with no messages, which is no session.

Two made-up credentials are planted in the first conversation, in the prompt
and in the failing command's output, for the tests to prove they never come
out the other side of the gate. Neither was ever live.

`expected.json` (from the database) and `expected-export.json` are what the
adapter and the gate make of them. To write them again after a deliberate
change:

```bash
UPDATE_GOLDEN=1 cargo test -p omnimem-transcripts --test open_design
```
