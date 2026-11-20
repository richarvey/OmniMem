# Daydream

Daydream is OmniMem learning from the sessions you actually had, not only from what an agent chose to `remember()`. It reads your agents' session logs, takes the secrets out, and looks for the things worth keeping: what failed, what put it right, and where you had to correct the agent.

The name is deliberate. Other memory tools "dream": they rewrite memory unattended, in the background, while you're away. OmniMem daydreams, which is different in three ways:

- **It happens while you're there.** A log is read when you import it, when a client's hook says a session has ended (if you've asked for that), or when you ask for a daydream. Nothing runs on a timer.
- **Secrets come out first.** Every log goes through the scrub gate before it is stored, embedded, logged or shown to a model. The gate is a fixed set of rules with no model in it.
- **Nothing is believed without you.** What daydream finds is only a suggestion until a person accepts it.

This page covers what 7.2 has so far. The parts still being built are listed at the end.

## What is kept, and what isn't

By default OmniMem keeps **no text from a session log**. It keeps an index of what it read and what it found:

- which sessions it has read: the client, the project, the times, how many turns
- what the scrub gate took out, as a count for each rule. Never the value, and never the text around it
- a digest of each turn with no words in it: who spoke, which tools were called, how each call ended, and hashes of the things that have to be compared (a command, an error, a file's content)
- the signals it found, each with a short scrubbed excerpt: the command and the error line, or the words you corrected the agent with

The digest is what lets OmniMem notice that the same command failed three times, or that a file was put back the way it was, without holding on to the conversation.

If you'd rather keep the scrubbed turns for a while, so they can be read again when a rule or a detector improves, set `TRANSCRIPT_RETENTION=scrubbed:30` (any number of days). They are dropped when the time is up.

## Reading logs in

```bash
omnimem logs sources                      # where each client keeps its sessions, and what's been read
omnimem logs scan ~/.claude/projects      # a dry run: what the gate would take out, per rule
omnimem logs import ~/.claude/projects    # read a file, or a folder of them
omnimem logs import --client claude-code  # read that client's own folders
omnimem logs import --all                 # every client OmniMem can read
```

`scan` imports nothing and opens no database. It shows a count for each rule and never what it found, so it is safe to run over real logs and paste the result somewhere. It uses the built-in rules and your settings; rules added in the settings panel apply when a log is imported.

`import` is safe to run as often as you like. A log that hasn't grown isn't opened. One that has is carried on from where it was left, so re-reading a busy folder costs only the new lines. A session still being written is read as far as a point it can be carried on from, and the rest is picked up next time.

Sessions are filed under the name of the folder they were run in. `--project <name>` (or `OMNIMEM_PROJECT`) files them under a name you choose.

Add `--json` to any of the three for one JSON object.

## After each session, if you want that

Set `DAYDREAM=hooks` and each session is read when its client says it has ended. The hook itself does no reading: it puts the log on a queue and returns, and the running app reads it from there, so a hook is never slowed down.

| Client | How | Set up with |
|---|---|---|
| Claude Code | The SessionEnd hook hands over the transcript's path | `omnimem install-hooks` (see [the Claude Code hooks](claude-code-hook.md)) |
| Cursor | A `stop` hook hands over `transcript_path`. Cursor can fire it before the file is finished, so OmniMem waits for the file to stop growing. Cursor's transcripts must be on | `omnimem install-hooks --cursor` |
| OpenCode | The plugin tells OmniMem when a session goes idle | `omnimem install-hooks --opencode` |

With the default, `DAYDREAM=manual`, those hooks hand nothing over. `DAYDREAM_SOURCES` narrows the clients (`claude-code,cursor`).

## The scrub gate

A session log is where credentials turn up: a command that printed a token, a pasted `.env`, a URL with a password in it. So every log passes through the gate before anything else sees it.

- **Known token formats**: Anthropic, OpenAI, AWS, GitHub, GitLab, Slack, Stripe, Google, Tailscale, Cloudflare, Hugging Face, npm, PyPI, private keys and JWTs.
- **Credentials in structure**: a password in a URL, `Authorization` and `Cookie` headers, `.env` lines whose name says they hold a secret, and `--password` style flags.
- **A random-looking value beside a secret's name**: `api_key`, `token`, `client_secret` and the like.
- **Your own secrets**: OmniMem's token and API key are taken out wherever they appear, and you can register others. Only a salted hash and the length are kept, never the value.
- **Personal data, if you ask**: `SCRUB_PII` takes out email addresses, phone numbers, private IP addresses and tailnet host names.

A secret becomes a placeholder that names the rule which found it: `[redacted:github-token#3f2a]`. The same secret reads as the same placeholder all through a session, so "the key that failed" still makes sense, and the value can't be worked back from it. A private key, or a `.env` file printed whole, drops the turn it is in. A session with several of those is held for you to look at before anything is learned from it.

The rules are in [gitleaks' format](https://github.com/gitleaks/gitleaks#configuration), so `SCRUB_RULES_FILE` can point at a `gitleaks.toml` you already have. If the gate can't be built (a rule file that doesn't parse), nothing is read: it never falls back to fewer rules.

The settings are in [the configuration reference](configuration.md#session-logs).

## What it looks for

Seven detectors run over a session's digest. They are deterministic: the same sessions always give the same signals.

| Signal | What it means |
|---|---|
| `tool_error` | A tool call failed: a non-zero exit code, a compile error, a failing test, a 4xx or 5xx, permission denied |
| `retry_loop` | The same call, near enough, three or more times within eight turns, and mostly failing |
| `user_correction` | You replied by putting the agent right ("no, that's wrong", "not what I asked", "undo") |
| `revert` | A file put back the way it was, by an edit or by `git restore` and friends |
| `recovery` | A failure followed later by the same thing working |
| `abandoned` | A session that ended within two turns of a failure nothing put right |
| `guard_hit` | OmniMem's own dead-end guard stopped a call. Evidence the graveyard is working |

The phrases that count as a correction are a built-in English list. `DAYDREAM_CORRECTION_LEXICON` points at a file of your own, one phrase a line.

## Which clients

| Client | In 7.2 |
|---|---|
| Claude Code | Read from `~/.claude/projects`, subagents included |
| Codex, Cursor, GitHub Copilot, Kiro, Mistral Vibe, OpenCode | Adapters are being built from each client's own source and documents, and still need checking against real installs |
| claude.ai, Claude Desktop, Mistral Le Chat | By uploading the account's export. Not built yet |
| GitLab Duo, Lumo, Open Design | From the agent itself, through an MCP tool. Not built yet |

## Still to come in 7.2

- Turning signals that recur across sessions into suggestions you can accept: an experience with its dead end and its fix, or a preference in your own words
- The Logs page in the settings panel, with upload and an in-browser scan
- Session logs in the tray menu
