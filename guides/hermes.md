# Connecting OmniMem to Hermes Agent

[Hermes Agent](https://hermes-agent.nousresearch.com) is Nous Research's open source agent: a CLI, a desktop app and a gateway for chat platforms, all sharing one profile. It has two things that suit OmniMem well. It runs shell hooks around tool calls, and it has a slot for a memory of your choosing. OmniMem fills both.

One caveat before you start. All of this was built from Hermes's own source and documentation as they stood on 4 December 2026, and tested against files and a stand-in made from them. It hasn't yet been run inside a real Hermes install. If something doesn't behave as this page says, [tell me](https://github.com/richarvey/OmniMem/issues) and I'll fix it.

## The quick way

With OmniMem installed and running, and Hermes installed:

```bash
omnimem install-hooks --hermes
hermes memory setup          # choose "omnimem"
hermes chat                  # approve OmniMem's three hooks when it asks
```

That's the lot. The rest of this page says what each step does and what your choices are.

## What you get

| | What it does | How |
|---|---|---|
| Dead-end guard | Stops a shell command or file edit that repeats an approach this project already tried and abandoned, and tells the agent what worked instead | A `pre_tool_call` hook |
| Briefing | Starts a session with where the project stands and what has been abandoned | A `pre_llm_call` hook, on a session's first turn only |
| Memory | Recalls what OmniMem knows before each turn, gives the agent `omnimem_recall`, `omnimem_remember` and `omnimem_warn_if_abandoned`, and keeps a copy of what Hermes adds to its own memory | OmniMem's memory provider, once you choose it |
| Daydream | Reads a finished session, scrubs the secrets out, and proposes what it learned for you to accept | An `on_session_finalize` hook, when `DAYDREAM=hooks` |

The hooks and the memory provider are separate, and you can have either without the other.

## Step by step

### 1. Install OmniMem

If you haven't already, follow the guide for your machine: [macOS](omnimem-setup-macos.md), [Windows](omnimem-setup-windows.md), [Linux](omnimem-setup-linux-tailscale.md) or [Docker](docker.md). On a Mac it's one line:

```bash
brew install --cask richarvey/tap/omnimem
```

### 2. Add the hooks and the memory provider

```bash
omnimem install-hooks --hermes
```

It tells you what it did:

```
/home/alex/.hermes/config.yaml
  added        pre_tool_call       /usr/bin/omnimem hook pre-tool-use --agent hermes
  added        pre_llm_call        /usr/bin/omnimem hook session-start --agent hermes
  added        on_session_finalize /usr/bin/omnimem hook session-end --agent hermes
  added        memory provider     /home/alex/.hermes/plugins/omnimem
```

Each hook runs OmniMem by its full path, wherever yours is installed, since Hermes can't count on your shell's PATH.

Add `--dry-run` first if you'd like to see that without anything being written.

Two things are written. The three hooks go under `hooks:` in Hermes's `config.yaml`, beside whatever is already there. Your comments, your own hooks and every other setting stay exactly as they were, and a copy of the file as it was is kept beside it as `config.yaml.omnimem-backup`. If your `config.yaml` is laid out in a way OmniMem can't safely follow, it leaves the file alone and prints the lines for you to paste in yourself.

The memory provider goes in a folder of its own, `plugins/omnimem`. Putting it there chooses nothing: Hermes only loads the memory provider you pick.

Running the command again after an OmniMem upgrade brings both up to date, and changes nothing if they already are.

### 3. Approve the hooks

Hermes won't run a hook it hasn't been told to trust. The next time you start `hermes chat` it shows you each of OmniMem's three commands and asks. Say yes to each, once.

OmniMem never approves its own hooks for you. That decision is yours, and Hermes keeps it in `shell-hooks-allowlist.json`.

To see where each hook stands:

```bash
hermes hooks list
hermes hooks doctor
```

The gateway and the desktop app don't ask, so approve the hooks from `hermes chat` first.

### 4. Make OmniMem Hermes's memory

```bash
hermes memory setup
```

Choose **omnimem** from the list. It asks four things:

| Question | What to answer |
|---|---|
| OmniMem's MCP address | Press Enter for `http://127.0.0.1:8765/mcp`, which is OmniMem on this machine. The desktop app's **Copy MCP URL** gives you the real one |
| Access token | Only if OmniMem has one (`MCP_AUTH_TOKEN`). Hermes keeps it in its `.env` as `OMNIMEM_MCP_TOKEN`, not in `config.yaml` |
| Project | Leave empty, and memories are filed under the folder each session works in. Name one to file everything under it |
| Session logs | Leave `off` when OmniMem is on this machine (see [Daydream](#daydream) below) |

Check it took:

```bash
hermes memory status
```

Hermes's own `MEMORY.md` and `USER.md` carry on working as before. OmniMem is added alongside, and whatever Hermes adds to those files is copied into OmniMem too, so it's there for your other agents.

Only one memory provider can be active at a time. If you already use another, this replaces it as the active one. To go back, run `hermes memory setup` again, or `hermes memory off`.

### 5. Optional: all of OmniMem's tools

The memory provider gives the agent three tools, which cover the everyday use. If you want the whole set (experience, skills, project context and the rest), add OmniMem as an MCP server too:

```bash
hermes mcp add omnimem --url http://127.0.0.1:8765/mcp
```

Or by hand in `config.yaml`:

```yaml
mcp_servers:
  omnimem:
    url: "http://127.0.0.1:8765/mcp"
    headers:
      Authorization: "Bearer ${MCP_OMNIMEM_API_KEY}"
```

Leave the `headers` out if OmniMem has no access token.

## Daydream

Daydream is how OmniMem learns from the sessions you actually had. It never runs unattended, and nothing it finds is believed until you accept it.

Set `DAYDREAM=hooks` (the Configuration page in OmniMem's settings panel, or `omnimem.env`). From then on, when a Hermes session finishes, the `on_session_finalize` hook tells OmniMem, which reads the session from Hermes's `state.db`, takes the secrets out, and looks for the patterns worth keeping: something that failed and what fixed it, a correction you made, an approach that was dropped. What it finds shows up in the settings panel as suggestions waiting for you. Accept the ones that are right and reject the rest.

OmniMem opens Hermes's database read-only and writes nothing to it or beside it.

![The Sources tab of the Daydream page, with a card for each client, where its sessions are kept and a Read now button](../docs/images/guides/panel-daydream-sources.webp)

*The **Sources** tab of the settings panel's **Daydream** page. Hermes Agent has a card of its own once its sessions are on this machine, and **Daydream now** reads every client at once.*

You can also read past sessions whenever you like, without the hook: **Daydream now** in the settings panel, or `omnimem logs` from a terminal.

## OmniMem on another machine

The hooks run `omnimem` on the machine Hermes is on, against the store on that machine, so they only help when OmniMem is local.

The memory provider is different. It talks to OmniMem over the network, so it works wherever OmniMem is. In `hermes memory setup`, give it the remote address and the access token, and set **Session logs** to `on`. Finished sessions are then sent to OmniMem for daydream by the provider, since the hook can't do it from here. They pass through Hermes's own secret scrub before they leave, and through OmniMem's when they arrive.

## More than one profile

Each Hermes profile has its own `config.yaml` and its own plugins. `omnimem install-hooks --hermes` writes to the default profile. For another, name its folder:

```bash
HERMES_HOME=~/.hermes/profiles/coder omnimem install-hooks --hermes
```

## Taking it out

```bash
hermes memory off        # stop using OmniMem as the memory
hermes hooks list        # shows OmniMem's three commands
hermes hooks revoke "<one of those commands>"   # once for each, to withdraw your approval
```

Then delete OmniMem's three entries from `hooks:` in `config.yaml` (each ends `--agent hermes`), and the `plugins/omnimem` folder. Nothing in OmniMem's store is touched by any of this.

## If something isn't working

- **The hooks don't seem to run.** `hermes hooks list` shows whether each is approved. Start `hermes chat` once to be asked.
- **`hermes memory setup` doesn't list omnimem.** Check `~/.hermes/plugins/omnimem/` exists, and that you ran `install-hooks` for the profile you're using.
- **Nothing is recalled.** `hermes memory status`, then check OmniMem is running and the address is right. A wrong access token shows up as an error when the agent calls `omnimem_recall`. When OmniMem can't be reached the provider stays quiet and Hermes carries on without it, by design.
- **In the Flatpak.** OmniMem's Flatpak can't reach Hermes's folder: its sandbox reads only the session folders of the clients it lists, and `~/.hermes/state.db` isn't one of them, so daydream can't read Hermes's sessions there, on its own or from the hook. Hermes can't run the OmniMem inside it either. Use OmniMem's package or the tarball for Hermes.
