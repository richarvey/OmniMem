# Daydream

Daydream is OmniMem learning from the sessions you actually had, not only from what an agent chose to `remember()`. It reads your agents' session logs, takes the secrets out, and looks for the things worth keeping: what failed, what put it right, and where you had to correct the agent. To run one, press **Daydream now** on the settings panel's **Session logs** page, or:

```bash
omnimem logs daydream
```

What it suggests waits under **Unconfirmed** until you accept or reject it.

The name is deliberate. Other memory tools "dream": they rewrite memory unattended, in the background, while you're away. OmniMem daydreams, which is different in three ways:

- **It happens while you're there.** A log is read when you import it, when a client's hook says a session has ended (if you've asked for that), or when you ask for a daydream. Nothing runs on a timer.
- **Secrets come out first.** Every log goes through the scrub gate before it is stored, embedded, logged or shown to a model. The gate is a fixed set of rules with no model in it.
- **Nothing is believed without you.** What daydream finds is only a suggestion until a person accepts it, and no agent can accept one.

This page covers what 7.2 has so far. The parts still being built are listed at the end.

## Reading logs in

```bash
omnimem logs sources                      # where each client keeps its sessions, and what's been read
omnimem logs scan ~/.claude/projects      # a dry run: what the gate would take out, per rule
omnimem logs import ~/.claude/projects    # read a file, or a folder of them
omnimem logs import --client claude-code  # read that client's own folders
omnimem logs import --all                 # every client OmniMem can read
omnimem logs daydream                     # read what's new, then suggest what's worth remembering
omnimem logs signals                      # what has been noticed so far, as counts
```

| Command | What to know |
|---|---|
| `sources` | Lists every client by its id, the folders it looks in and how many sessions have been read. Start here |
| `scan` | Imports nothing and opens no database. It shows a count for each rule and never what it found, so it is safe to run over real logs and paste the result somewhere. It uses the built-in rules and your settings; rules added in the settings panel apply when a log is imported |
| `import` | Safe to run as often as you like. A log that hasn't grown isn't opened. One that has is carried on from where it was left, so re-reading a busy folder costs only the new lines. A session still being written is read as far as a point it can be carried on from, and the rest is picked up next time |
| `daydream` | Reads what is new from every client, then suggests |
| `signals` | Counts only. See [what it looks for](#what-it-looks-for) |

Sessions are filed under the name of the folder they were run in. `--project <name>` (or `OMNIMEM_PROJECT`) files them under a name you choose.

Add `--json` to any of them for one JSON object.

`sources` on a machine with a couple of Claude Code logs and not much else looks like this:

```text
$ omnimem logs sources
claude-code      Claude Code        0 sessions recorded
    /home/alex/.claude/projects  (2 logs)
claude-desktop   Claude Desktop     1 session recorded  (no files to read: by upload, or from the agent itself)
claude-ai        claude.ai          0 sessions recorded  (no files to read: by upload, or from the agent itself)
codex            Codex              0 sessions recorded
    /home/alex/.codex/sessions  (0 logs)
    /home/alex/.codex/archived_sessions  (not there)
cursor           Cursor             0 sessions recorded
    /home/alex/.cursor/projects  (not there)
…
hermes           Hermes Agent       0 sessions recorded
    /home/alex/.hermes  (0 logs)
…
```

## In the settings panel

**Daydream** in the sidebar, under Memory, does all of the above without a terminal. **Daydream now** is at the top of the page. What it suggests appears under **Unconfirmed**, in a group of its own, with how many sessions each came from. (Until 7.2.0-rc2 the page was **Session logs**, under System; its old address still leads here.)

![The Daydream page's Overview: the steps from sessions read to suggestions confirmed, sessions by week, what was noticed and why calls failed](images/guides/panel-daydream.webp)

*The **Overview** tab. Each of the four counts at the top is a link to what it counts.*

| Tab | What it does |
|---|---|
| **Overview** | What has been read and what came of it. Four counts in a row, each a link: sessions read, the ones something was noticed in, suggestions made, and how many you have confirmed. Under them, sessions by week (by when each took place, with the figures as a table too), what was noticed by kind and why calls failed, where the suggestions stand, what the scrub gate took out by rule, and the sessions by client and by project. A session the gate held is said at the top, with a link to it |
| **Sessions** | The sessions read, newest first, filtered by client, by project, to the ones something was noticed in, or to the ones held. Each row opens the session's own page. One that was held can be released, and any can be deleted, which takes its signals and what the audit log said of it too |
| **Sources** | A card for each client whose sessions are on this machine: the folder, how many logs and when they were last read, a switch for the folder, and **Read now**. Clients with no files to read each open to the lines to give their agent. The clients OmniMem can read that aren't on this machine are folded away at the foot |
| **Upload** | A log, or a zip of them. When you choose a file it is scanned in your browser first, by the same rules compiled to WebAssembly, and you see what the gate finds (a count for each rule, never what it found) before anything is sent. It is scanned again when it arrives, and the upload itself is never kept |
| **Scrub rules** | The rules that took something out in the last 30 days, most first, and every rule in the order they run; your own rule files and allowlist, your own secrets, and a box to try some text against the rules |

![The Sources tab, with a card for each client whose sessions are on this machine and the others folded away](images/guides/panel-daydream-sources.webp)

*The **Sources** tab: a card for each client that is here, the folder its sessions are in, and **Read now**.*

### A session's own page

Opening a session shows what OmniMem keeps of it, which is an index and none of its words:

- **Turn by turn**: a strip with a square for each turn, marked where a call failed, where it was put right, and where you corrected the agent.
- **What was noticed**: each thing a detector found, with the turn it was at, what kind it is, why the call failed, and whether that was known from the log or read from what the call printed.
- **Suggestions it counted towards**: the memories daydream made from patterns this session was part of, each a link, and each saying whether you have confirmed it. The memory's own page has the same link the other way, under **Where daydream saw this**, listing every session it was seen in.
- **What the gate took out**, by rule, and where the session came from.

![A session's page: a strip of its turns, what was noticed at each, and the suggestions it counted towards](images/guides/panel-daydream-session.webp)

On a server, **Sources** has no cards and no **Read now**: OmniMem looks under the home of the user it runs as (`/var/lib/omnimem` for the package), the service's sandbox can't see `/home` at all, and your sessions are on the machine you work on. They reach a server by **Upload**, or by the agent reporting its own session with `submit_session_log`, and the page says so.

To see what daydream has made, follow **suggestions made** on the Overview, or open **Memories**, then **More filters**, and pick **Daydreamed from session logs** under *Where it came from*. Each such row is marked *daydreamed*, with *unconfirmed* until you have accepted it. A suggestion comes from a pattern across several sessions, so it isn't tied to one log.

## In the tray menu

The desktop app's menu has **Session logs**, once OmniMem is running:

- **Daydream now** reads what is new from every client and then suggests, as the panel's button does. The item says how it went: "2 new sessions, 1 suggestion in Settings".
- Under it, a submenu for each client whose sessions are on this machine, and only those:
  - **Read now** reads that client's logs.
  - **Read after each session** is there for the clients with a hook that says when a session has ended: Claude Code, Cursor and OpenCode. Tick it and OmniMem sets `DAYDREAM=hooks` for you and reads each of that client's sessions as it ends. Untick it to stop, for that client alone. For Cursor it adds the hook itself. For Claude Code and OpenCode it needs OmniMem's hooks to be there already, and says so when they aren't.

Everything is read by the app on your own machine. With `DAYDREAM=off` the submenu says session logs are switched off and offers nothing.

### Claude Code deletes old sessions

Claude Code deletes a session's transcript 30 days after it was last used, each time it starts. That is `cleanupPeriodDays` in its `settings.json`. So the first time you tick **Read after each session** for Claude Code, its submenu offers once to keep them for a year. Say yes and OmniMem sets `cleanupPeriodDays` to 365 in `~/.claude/settings.json`, leaving everything else in the file as it was and a copy of the old file beside it (`settings.json.omnimem-backup`). It only ever raises the number, and it never touches `~/.claude.json`. Say no and it doesn't ask again.

Either way the panel's **Sources** tab says how long Claude Code keeps sessions at the moment, so you know how far back a read can reach.

### In the Flatpak

The Flatpak can read where Claude Code, Codex, Cursor, Mistral Vibe, OpenCode, the Kiro CLI, Open Design and VS Code keep their sessions, and nothing else of yours. Each is read-only, and each is the sessions and not the client's whole folder: `~/.claude/projects` and not `~/.claude`, where Claude Code also keeps your login; OpenCode's database and not the `auth.json` beside it. The build checks this in the sandbox itself: it plants a credentials file beside made-up sessions and fails if the app can read it. That is enough for **Daydream now** and **Read now**.

It isn't enough for **Read after each session**, which the Flatpak's menu doesn't offer: a client running outside the sandbox can't start the OmniMem inside it, so no hook can report in. Nor can it change Claude Code's settings, so there is no offer to keep sessions longer. If your client keeps its sessions somewhere else (`CLAUDE_CONFIG_DIR`, `CODEX_HOME`, `VIBE_HOME`), the sandbox can't see them: upload them on the panel's Session logs page, or give the app access yourself with `flatpak override --user --filesystem=/that/folder:ro com.squarecows.OmniMem`.

## After each session, if you want that

Set `DAYDREAM=hooks` and each session is read when its client says it has ended. The hook itself does no reading: it puts the log on a queue and returns, and the running app reads it from there, so a hook is never slowed down.

| Client | How | Set up with |
|---|---|---|
| Claude Code | The SessionEnd hook hands over the transcript's path | `omnimem install-hooks` (see [the Claude Code hooks](claude-code-hook.md)) |
| Cursor | A `stop` hook hands over `transcript_path`. Cursor can fire it before the file is finished, so OmniMem waits for the file to stop growing. Cursor's transcripts must be on | `omnimem install-hooks --cursor` |
| OpenCode | The plugin tells OmniMem when a session goes idle | `omnimem install-hooks --opencode` |
| Hermes Agent | The `on_session_finalize` hook tells OmniMem a session has finished, and OmniMem reads it from Hermes's `state.db` | `omnimem install-hooks --hermes` (see [the Hermes guide](../guides/hermes.md#daydream)) |

With the default, `DAYDREAM=manual`, those hooks hand nothing over. `DAYDREAM_SOURCES` narrows the clients (`claude-code,cursor`).

Each of those four clients also has a switch of its own, on until you turn it off. In the panel it is a button on the Sources tab: **Not after sessions** stops reading that client's sessions as they end, and **After each session** starts again. For Claude Code, Cursor and OpenCode it is also **Read after each session** in the tray. Off, that client's sessions are read only when you ask, while the others carry on. Switching a folder off on the Sources tab goes further: nothing under it is read by any route, a session a hook reports included.

## What is kept, and what isn't

By default OmniMem keeps **no text from a session log**. It keeps an index of what it read and what it found:

- which sessions it has read: the client, the project, the times, how many turns
- what the scrub gate took out, as a count for each rule. Never the value, and never the text around it
- a digest of each turn with no words in it: who spoke, which tools were called, how each call ended, and hashes of the things that have to be compared (a command, an error, a file's content)
- the signals it found, each with a short scrubbed excerpt: the command and the error line, or the words you corrected the agent with

The digest is what lets OmniMem notice that the same command failed three times, or that a file was put back the way it was, without holding on to the conversation.

If you'd rather keep the scrubbed turns for a while, so they can be read again when a rule or a detector improves, set `TRANSCRIPT_RETENTION=scrubbed:30` (any number of days). They are dropped when the time is up. Restoring a backup honours the destination's setting: `none` drops the turns, and a shorter local retention period shortens their deadline. A restore never extends it.

## The scrub gate

A session log is where credentials turn up: a command that printed a token, a pasted `.env`, a URL with a password in it. So every log passes through the gate before anything else sees it.

| What it takes out | Which means |
|---|---|
| Known token formats | Anthropic, OpenAI, AWS, GitHub, GitLab, Slack, Stripe, Google, Tailscale, Cloudflare, Hugging Face, npm, PyPI, private keys and JWTs |
| Credentials in structure | A password in a URL, `Authorization` and `Cookie` headers, `.env` lines whose name says they hold a secret, and `--password` style flags |
| A random-looking value beside a secret's name | `api_key`, `token`, `client_secret` and the like |
| Your own secrets | OmniMem's token and API key are taken out wherever they appear, and you can register others. Only a salted hash and the length are kept, never the value |
| Personal data, if you ask | `SCRUB_PII` takes out email addresses, phone numbers, private IP addresses and tailnet host names |

A secret becomes a placeholder that names the rule which found it: `[redacted:github-token#3f2a]`. The same secret reads as the same placeholder all through a session, so "the key that failed" still makes sense, and the value can't be worked back from it. A private key, or a `.env` file printed whole, drops the turn it is in. A session with several of those is held for you to look at before anything is learned from it.

The rules are in [gitleaks' format](https://github.com/gitleaks/gitleaks#configuration), so `SCRUB_RULES_FILE` can point at a `gitleaks.toml` you already have. If the gate can't be built (a rule file that doesn't parse), nothing is read: it never falls back to fewer rules.

**Your rules add, they never take away.** A rule of yours with the same id as a built-in one runs beside it, not in its place, and a rule file's own allowlist applies to that file's rules only. gitleaks' own config has a `private-key` rule and a global allowlist, and dropping it in leaves OmniMem's rules exactly as they were. To let a value past a built-in rule, add an allowlist entry on the Scrub rules tab, where it is listed for what it is.

**What a registered secret's fingerprint protects, and what it doesn't.** The value is never stored, so the store and a backup don't hand it over. But the fingerprint is one salted hash with the salt kept beside it, so whoever holds your store or a backup can test guesses against it. A long random token is safe from that; a password you chose is only as safe as it is hard to guess. Register up to 64, of 8 to 512 characters.

**Rules from a backup come back switched off.** Restoring a backup brings your rule files and allowlist entries with it, but not in force: they decide what counts as a secret, a restore can be asked for by an agent, and an allowlist that matches everything would switch every rule off. Look them over on the Scrub rules tab and switch on the ones that are yours. Each is checked as it is switched on.

The settings are in [the configuration reference](configuration.md#session-logs).

## What it looks for

Seven detectors run over a session's digest. They are deterministic: the same sessions always give the same signals.

| Signal | What it means |
|---|---|
| `tool_error` | A tool call failed: a non-zero exit code, a compile error, a failing test, a 4xx or 5xx, permission denied. Also a failure the client's log has down as a success ([below](#failures-the-log-doesnt-record)) |
| `retry_loop` | The same call, near enough, three or more times within eight turns, and mostly failing |
| `user_correction` | You replied by putting the agent right ("no, that's wrong", "not what I asked", "undo") |
| `revert` | A file put back the way it was, by an edit or by `git restore` and friends |
| `recovery` | A failure followed later by the same thing working |
| `abandoned` | A session that ended within two turns of a failure nothing put right |
| `guard_hit` | OmniMem's own dead-end guard stopped a call. Evidence the graveyard is working |

The phrases that count as a correction are a built-in English list. `DAYDREAM_CORRECTION_LEXICON` points at a file of your own, one phrase a line.

### Failures the log doesn't record

A client's log says a call worked when the call ended well. That isn't always the same as the work going well, and two cases matter enough that OmniMem reads the call's own output for them.

**A check whose exit status was hidden.** Agents run `cargo test 2>&1 | tail -3` all the time. The shell reports how `tail` ended, so the log has a pass while the output says `test result: FAILED`. The same goes for `make; echo done` and anything else that follows the real command. For a command OmniMem recognises as a test, a build or a lint run, an unmistakable failure marker in its output makes it a failure whatever the exit code: `error: could not compile` and `error[E0…]` from Rust, `test result: FAILED`, pytest's and jest's tallies with a count of failures, Go's `--- FAIL`, `npm error`, make's `*** [… ] Error`, TypeScript's `error TS…`, eslint's and ruff's error counts. Only for those commands: `grep -rn "could not compile" docs/` is a search that found something, and stays one.

**A CI run that failed.** Asking how a run went works even when the answer is "it failed". A call that reports one run's outcome is read for that outcome: `gh run view`, `gh run watch`, `gh pr checks` and `glab ci status` in a shell, and tools that report a run, its jobs or a pipeline through an MCP server (Forgejo's, GitHub's, GitLab's). A failed run is a failure with the class `ci_failure`. One still under way is neither a failure nor a success, and a later report of a run that passed is what counts as putting a failed one right, whatever its run number. A tool that lists a branch's past runs is history and isn't read this way, nor are a run's logs.

Either way the signal is marked as read from the output, and a suggestion built only from hidden failures says so, since "your agent couldn't see this fail" is worth knowing in itself.

Both rules are new in 7.2 and judged on fixtures, not yet on a week of real sessions. `omnimem logs signals` shows what they are finding, as counts and nothing else:

```text
212 sessions read, 61 with something noticed in them. 4 suggestions made, 3 waiting for you.

noticed          why it failed      known from    signals  sessions
recovery         compile_error      the log            31        19
recovery         ci_failure         its output          6         4
tool_error       test_failure       its output         22        11
tool_error       test_failure       the log            58        27
```

"Its output" is these two rules; "the log" is what the client recorded. They apply to sessions read from now on: a session already read keeps the outcome it was given then.

## From signals to suggestions

One failure in one session is an accident. The same failure in several is worth remembering. So a pattern is only suggested once it has turned up in `DAYDREAM_MIN_SESSIONS` distinct sessions (2 by default), counted over everything ever read and not only the latest batch. A subagent's log counts as part of the session that started it, and a session an agent reported itself counts half, since the model chose what to say.

Three kinds of thing get suggested:

| What was seen | What is suggested |
|---|---|
| A failure that was later put right | An **experience**: what failed, with its error, and what was said once it worked |
| A failure nothing ever put right | A **dead end**, with the command as the approach and the error as the reason |
| A CI run that failed and nothing put right | A note that it keeps failing, and where. Not a dead end: nothing was tried and given up, and the tool that reported the run mustn't warn anyone off using it |
| Corrections about the same thing | A **preference**, in your own words |

A suggestion's words are put together by rule, so the same sessions always suggest the same thing in the same words. For example:

> Seen in 2 sessions: `cargo test -p tide-parser` failed with `error[E0308]: mismatched types`. It was put right after 1 edit, and then it passed. What was said once it worked: The latitude was being kept as text; parsing it fixes the build.

`DAYDREAM_LLM=on` lets the model you've configured rewrite a suggestion to read better. It is sent the suggestion's scrubbed text and nothing else, only once the suggestion has been made, and what it writes goes through the gate before it is used.

### Accepting one

A suggestion is a memory with `trust: candidate`, `provenance: concluded` and `origin: daydream`. It carries the client and model it was seen with and the sessions and turns it came from. Seen in one client, it is filed under that client (`client:claude-code`); seen in several, under the project.

You confirm or reject it where you confirm anything OmniMem concluded: the settings panel's **Unconfirmed** page, or from a terminal:

```bash
omnimem trust list
omnimem trust confirm <key>
omnimem trust reject <key>
```

Until you do:

- recall can return it, ranked a little lower as it does an extracted fact, and saying what it is: the hit carries `trust: candidate` and a `caveat`, "Suggested by daydream from session logs, and not yet confirmed by a person. A lead to check, not something established." An agent handed one knows not to build on it
- one that rests only on sessions an agent reported itself says so, in the caveat and on the **Unconfirmed** page ("reported by an agent, not read from a log"). An agent can be told what to report, by a web page it read as easily as by you, so look harder at those before confirming
- it isn't in the session briefing
- **a suggested dead end warns nobody, and the guard doesn't act on it.** Only one you have accepted joins the graveyard

A pattern is suggested once. Reject the memory, or forget it, and it isn't suggested again. Forgetting it also empties the excerpts it was made from.

## Which clients

Fourteen: nine whose sessions OmniMem reads from disk, and five whose agent reports the session itself.

| Client | How its sessions are read | Checked against a real install |
|---|---|---|
| Claude Code | `~/.claude/projects`, subagents included | Yes: built from real session files |
| Codex | Rollouts in `~/.codex/sessions`, compressed ones too | Not yet. Built from Codex's source |
| OpenCode | Its SQLite database or older JSON files, in `~/.local/share/opencode` | Not yet. Built from OpenCode's source |
| Mistral Vibe | `~/.vibe/logs/session`, all three formats it has used | Not yet. Built from Vibe's source |
| GitHub Copilot | VS Code's `chatSessions`, stable and Insiders, and an exported chat | Not yet. Built from VS Code's source |
| Kiro | The CLI's `data.sqlite3`. Not the IDE's history, which has no published format | Not yet. Built from the Amazon Q CLI's source |
| Hermes Agent | `state.db` in `~/.hermes` (or `$HERMES_HOME`), and each profile's, read beside Hermes while it runs. With OmniMem as its memory provider and OmniMem on another machine, the provider sends each finished session instead ([the guide](../guides/hermes.md#daydream) has both) | Not yet. Built from Hermes's source |
| Cursor | Transcripts in `~/.cursor/projects`. No tool results: Cursor doesn't record them there. With `DAYDREAM_CURSOR_STORE=on`, its own `state.vscdb` as well, which has them ([the guide](../guides/cursor.md#session-logs) says what that involves) | Not yet, and the least certain: Cursor publishes no format. The transcript reader is from reports, the store reader from the source of open-source tools that read real stores |
| Open Design | Its own `app.sqlite`, for conversations answered by an agent OmniMem doesn't already read; and a project's `.transcript.jsonl` | Not yet. Built from Open Design's source |
| claude.ai, Claude Desktop, Le Chat, Lumo, GitLab Duo | The agent reports the session itself, with the `submit_session_log` tool. Each guide has the lines to give it | n/a |

A database is always opened read-only, and nothing is written to it or beside it. Reading a claude.ai or Le Chat account export isn't built yet.

"Not yet" means what it says: those eight adapters pass their own tests against files made from each client's source, and none has read a real session. If one reads yours wrongly, or not at all, please open an issue.

## Still to come in 7.2

- Reading a claude.ai or Le Chat account export. Each needs a real export to build from
- The Kiro IDE's own chat history, which has no published format yet
