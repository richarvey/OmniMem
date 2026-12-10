# OmniMem Cloud

OmniMem Cloud is for running OmniMem yourself and still having somewhere to see that it's there and healthy. Any OmniMem can enrol: the server package, the Docker image, the desktop app, or an instance in your own AWS account launched from AWS Marketplace. Your memories stay where they are.

The cloud side is a control plane: it knows your instance exists, which version it runs and whether it has checked in lately, and for a Marketplace instance where it runs, which is what lets it give that one a name under `omnimem.cloud`. It never holds a memory, your MCP token, or anything that could read one.

It's off until you enrol an instance, and you can leave whenever you like.

> The service isn't open yet. This page describes what 7.2 can do once it is, and what you can already inspect.

## Enrolling an instance

1. In the OmniMem Cloud dashboard, choose a name for the instance and ask for an enrolment code. The code looks like `7KQM-2XWP-9HRT`, lasts 15 minutes and works once.
2. On the instance:

```bash
omnimem cloud enrol 7KQM-2XWP-9HRT --label "eu-west-1 box"
```

On a server installed from the package, run it as OmniMem's user so the key ends up where the service can read it: `sudo -u omnimem omnimem cloud enrol …`.

That's it. A running OmniMem notices within a minute and starts reporting, then once an hour. No restart, no open ports: the instance only ever calls out.

### What enrolling does

- **It makes a key on your machine.** An Ed25519 key pair is generated there and the private half never leaves it. It's kept in `cloud/instance.json` in the data folder, readable only by OmniMem's user.
- **It sends the public half with your code.** From then on the instance proves who it is by signing each request. There's no shared password that could leak from either end, and nothing the control plane holds lets it act as your instance.
- **On an EC2 instance, it says where it runs.** Every EC2 instance can read a document about itself from the metadata service: its region, account and instance id, and the Marketplace product it was launched from, with AWS's signature over it. Enrolling sends that document and the signature, once. It is how the control plane knows the instance came from the Marketplace listing, and which region its name belongs in. It is not a credential: it lets nobody into your account or your instance. From an EC2 instance that isn't a Marketplace one the document is checked and dropped, and nothing from it is kept. Anywhere else there is no such document, and nothing about where the machine runs is sent.

### Launching an instance with a code

An instance started from OmniMem's machine image can enrol itself the first time it boots, so nobody has to sign in to it to run the command. The dashboard's **Launch on AWS** button does exactly this: it makes a code, starts the instance through CloudFormation in your account and hands the code over. You can do the same from your own template, Terraform or the console.

**On AWS**, have the launch's user data write one line into `/etc/omnimem/enrol.env`, owned by root and readable by nobody else:

```yaml
#cloud-config
write_files:
  - path: /etc/omnimem/enrol.env
    owner: root:root
    permissions: "0600"
    content: |
      OMNIMEM_ENROL_CODE=7KQM-2XWP-9HRT
```

A shell script as user data that writes the same file works as well. The file is watched, so it doesn't matter how late in the boot it appears, and writing it on an instance that has been up for a month works too.

**On Google Compute Engine**, give the instance the code as a metadata attribute called `omnimem-enrol-code`:

```bash
gcloud compute instances create team-memory \
  --image-family=omnimem-arm64 --image-project=YOUR_PROJECT \
  --machine-type=t2a-standard-1 --zone=europe-west4-a \
  --metadata=omnimem-enrol-code=7KQM-2XWP-9HRT
```

The file works on Google too, and wins if both are there. There is no public Google image yet: this is how one you build yourself with `scripts/gce-package.sh` behaves. A Google instance enrols without a name under `omnimem.cloud` for now, since only AWS's proof of where an instance runs is checked.

Either way, this is what happens:

- OmniMem runs `omnimem cloud enrol` with the code as its own user, then takes the code out of the file. It looks again at every start and does nothing once the instance is enrolled or when there is no code.
- If OmniMem Cloud can't be reached it tries for a couple of minutes, then leaves the code where it is for the next start. Remember a code only lasts 15 minutes.
- If the code is refused (used already, or run out) the instance carries on unenrolled, and the reason is in `journalctl -u omnimem-enrol`. Make a new code and run `sudo -u omnimem omnimem cloud enrol <code>` by hand.
- The code is never written to the journal or the console.

The code does stay in what you launched the instance with: AWS keeps user data, and Google keeps metadata, for as long as the instance exists, where anyone allowed to describe the instance can read it. The instance can't remove either. That is why a code works once. On Google you can clear it yourself afterwards with `gcloud compute instances remove-metadata team-memory --keys=omnimem-enrol-code`.

## What is reported

Once an hour, this and nothing else:

```json
{
  "version": "7.2.0",
  "started_at": 1795000000,
  "memories": {"episodic": 1200, "project": 14, "knowledge": 380, "preference": 9, "skill": 3},
  "store_bytes": 48000000,
  "queue_depth": 0,
  "last_backup_at": null,
  "certificate_expires_at": 1803000000,
  "update_available": false
}
```

A version, some times and some counts. There is no field a memory's text, a project name or a tag could travel in, and the control plane refuses a report that has any field it doesn't know, so a later OmniMem can't quietly start sending more.

You don't have to take that on trust. This prints exactly what your instance would send, without sending it:

```bash
omnimem cloud report
```

## Checking and leaving

```bash
omnimem cloud status     # whether this instance is enrolled, and as what
omnimem cloud leave      # the control plane forgets it, and the key is deleted
```

After leaving, nothing more is sent. If the control plane can't be reached, `leave` keeps the key so you can try again; deleting `cloud/instance.json` by hand stops the reports as well.

## The instance's name

An instance launched from OmniMem on AWS Marketplace gets more than a place on the dashboard. Enrolling gives it a name, `<the name you chose>.<its region>.omnimem.cloud`, for example `team-memory.eu-west-1.omnimem.cloud`, and the command prints it. The control plane points that name at the address your instance's reports come from, so it follows the instance when a stop and start gives it a new address, within a minute or so of OmniMem starting.

The name is yours to use or ignore. To serve HTTPS at it, with a certificate OmniMem fetches and renews itself:

```bash
sudo omnimem-https team-memory.eu-west-1.omnimem.cloud
```

An OmniMem running anywhere else enrols without a name, and the command says so. Whatever name was chosen with the code stays free.

Two things to know:

- **The instance needs a public IPv4 address of its own.** The address is the one the report arrived from, so behind a NAT gateway the name would point at the gateway.
- **The name is public.** Anyone can look it up, as with any DNS record, though it tells them nothing but an address.

## A tunnel from the dashboard

An enrolled instance can be given a public address from the dashboard, with nobody signing in to it. Switch the tunnel on there and within a minute or so the instance is running a Cloudflare Tunnel and answers at the name the dashboard shows, such as `https://brave-otter-t.omnimem.cloud/mcp`. Switch it off and the tunnel stops. It works wherever OmniMem runs: a server, the Docker image, or the desktop app on a Mac, Windows or Linux.

It is on for every enrolled instance unless you set `CLOUD_TUNNEL=false`. This is the one way enrolling lets anything reach your instance, so here is exactly what it can and can't do:

- **The instance still only calls out**: to the control plane to ask whether there is a tunnel for it, once a minute (more often for a few minutes while you are switching one on, never more than every 15 seconds), and from `cloudflared` to Cloudflare. Nothing is opened on its own address
- **An offer has to be signed by the control plane**, with a key your instance was given when it enrolled, and is sealed to a key made on your machine so only your instance can read it. An offer that fails either check is ignored and logged. The tunnel's token travels inside it and nowhere else
- **What comes down the tunnel still needs your token.** The tunnel is another way to the same `/mcp`, with the same `MCP_AUTH_TOKEN` or OAuth in front of it. Without either, the instance asks for no tunnel at all
- **The settings panel treats the tunnel as the internet.** `cloudflared` hands requests over on loopback, but OmniMem gives the tunnel a listener of its own, so nothing that arrives through it counts as this machine: the panel opens through it only over HTTPS, and only with a sign-in
- **If the control plane can't be reached, nothing changes.** A tunnel that is up stays up

While a tunnel is on, its address counts as one of yours without being typed anywhere. It is let in as if `MCP_PUBLIC_URL` listed it, and with OAuth on it is one more `OAUTH_BASE_URL` entry, so claude.ai signing in through the tunnel is shown documents naming the tunnel's address and gets a token that works there. The Configuration page shows the address beside both settings while the tunnel is on.

OAuth can even go without `OAUTH_BASE_URL`: switched on with it empty, OAuth takes the address of the tunnel in force when OmniMem starts, and says so in the log. Nothing is written to your settings, so this needs the tunnel at every start, and without one OmniMem refuses to start, as it always has with OAuth half set up. A tunnel is only asked for once a token or OAuth is in place, so the first time round set `MCP_AUTH_TOKEN`, let the tunnel come up, then switch OAuth on and restart. If the tunnel's address changes while OmniMem runs, requests through the tunnel are answered at the new one straight away; the listener on the machine itself keeps naming the old one until a restart.

### cloudflared

The tunnel is run by Cloudflare's `cloudflared`, as a child of OmniMem: started when a tunnel is offered, started again (after a short wait that grows) if it stops, and stopped when the offer goes or OmniMem does. The token reaches it in its environment, never on its command line, so `ps` doesn't show it. Its log lines go into OmniMem's log, the routine ones at debug.

OmniMem looks for `cloudflared` in this order:

1. `CLOUDFLARED_PATH`, if you set it
2. `cloudflared` on the `PATH`, or in `~/.local/bin`, `/opt/homebrew/bin`, `/usr/local/bin` or `/usr/bin`
3. Failing both, it downloads the release it pins (2026.12.0) from Cloudflare's GitHub releases into the data folder, the first time a tunnel is offered, and checks it against the SHA-256 written into OmniMem before keeping it. Nothing is downloaded until then

The Docker image has the pinned `cloudflared` in it already. The `.deb` and `.rpm` don't depend on it, since Debian and Fedora don't carry it: install Cloudflare's own package if you'd rather keep it up to date yourself, or let OmniMem fetch its copy. There is no download for Windows on Arm or 32-bit machines; install `cloudflared` and set `CLOUDFLARED_PATH` there.

The panel's **Tunnel** page, in the sidebar's **Cloud** section once the instance is enrolled, shows whether the tunnel is off, starting, connected or in trouble (and why), the name it is reached by and which `cloudflared` runs it.

## Backups

For €1.50, £1.25 or $1.75 a month an instance, with 500 MB included and storage beyond that by the gigabyte, OmniMem Cloud keeps a backup a day for two months. It can't read any of them: each one is sealed on your machine before it leaves, with a key that is made there and never sent. That is the whole point, and it has one consequence you can't get round: **the recovery code is yours to keep, and there is no reset.** Lose the machine and the code together and the backups are noise, to you, to us and to anyone else.

### Switching them on

Switch backups on for the instance in the dashboard, then make its key. In the instance's settings panel that is **Cloud backups**, in the sidebar's **Cloud** section, then **Make the backup key**; or on the machine:

```bash
omnimem cloud backup setup
```

Either way it makes the key and shows the recovery code, 14 groups of four characters. Put it in a password manager or on paper, somewhere that isn't this machine. `omnimem cloud backup code` prints it again for as long as the machine is alive. A running OmniMem tells the control plane the key is ready within a minute, takes the first backup straight away and then one a day at the time you set in the dashboard.

The **Cloud backups** page then lists what OmniMem Cloud holds for your account, each to restore (with its settings, if you tick the box), download or delete, with **Back up now** and **Show the recovery code** at the top. Above the list it says how many are held, how long ago the newest was made and when the oldest goes, and draws a column for each day, so a day with no backup shows. The **Cloud** section, with this page and **Tunnel**, is in the sidebar only on an enrolled instance, and appears within a few seconds of `omnimem cloud enrol` without a restart. The same from the command line:

| Command | What it does |
|---|---|
| `omnimem cloud backup setup` | Makes this instance's backup key and shows the recovery code. With `--code`, takes the key from a recovery code you kept, or with `--code-stdin` reads it from standard input, which keeps it out of your shell's history |
| `omnimem cloud backup code` | Prints the recovery code again |
| `omnimem cloud backup now` | One now, without waiting for the time |
| `omnimem cloud backup list` | What is held for your account, and until when |
| `omnimem cloud backup restore` | The newest one, or name one: `restore bkp_…`. `--settings` puts settings back too, and `--file` restores a file you downloaded |
| `omnimem cloud backup download` | Saves one to a file, still sealed. It won't replace a file that is there without `--force` |
| `omnimem cloud backup open <file> --out <folder>` | Opens a backup file into plain files, with the code from this machine's key, `--code` or `--code-stdin`. It won't replace `backup.json` or `settings.env` without `--force` |
| `omnimem cloud backup delete bkp_…` | Deletes one backup from OmniMem Cloud |
| `omnimem cloud backup forget-key` | Deletes this instance's backup key. Its backups then open only with the recovery code |

On a server installed from the package, run these as OmniMem's user, as you enrolled: `sudo -u omnimem omnimem cloud backup …`. Run as root they would leave files in `/var/lib/omnimem` that the service can't read, so they refuse and print the command to use instead. Opening a backup, setting up a key, enrolling and listing work before the machine has a store, as they need to when you are recovering onto a new one.

### What a backup holds

Three things:

- **every memory**, as `omnimem export` writes them
- **your reading list** of RSS feeds
- **your settings**, as they are when the backup is made: the settings file (and, in the desktop app, the keychain) read again, so a change you saved on the Configuration page since OmniMem started is in, with anything OmniMem's environment sets on top (Docker's `-e`, systemd's `Environment=`). Secrets are included: your MCP token, your Anthropic key, the panel's password. That is safe to send only because it is sealed before it leaves

Left out are the settings that describe the machine and not the service, since they would be wrong anywhere else: where the database is (`OMNIMEM_DB`), the addresses it listens on and is reached at (`MCP_HOST`, `MCP_PORT`, `ADMIN_TRUSTED_PROXIES`, `MCP_ACME_DOMAIN`), files and folders on its disk (`MCP_TLS_CERT`, `MCP_TLS_KEY`, `MCP_ACME_ROOT`, `CLOUDFLARED_PATH`, `SCRUB_RULES_FILE`, `BACKUP_DIR`, `SKILL_EXPORT_DIR`, `FEEDS_CONFIG_PATH`, `HF_HOME`, `HF_HUB_CACHE`, `DAYDREAM_CORRECTION_LEXICON`, and `EMBEDDING_MODEL` when it names a folder rather than a model on Hugging Face), and where your AI clients keep their files (`CLAUDE_CONFIG_DIR`, `CODEX_HOME`, `VIBE_HOME`, `VIBE_SESSION_LOGGING__SAVE_DIR`, `HERMES_HOME`, `OPENCODE_DB`, `VSCODE_APPDATA`, `VSCODE_PORTABLE`, `OD_DATA_DIR`). The audit log is not in a backup either.

### Restoring

Restoring fetches the backup, opens it with the key and merges it into the store, the same merge as restoring a backup file. What is there is backed up first, into the ordinary backups folder as `before_cloud_restore_….json`, so a restore can be undone.

A restore puts back memories and the reading list. Settings are only put back when you say so, with `--settings`, on the machine itself: they go into its settings file, the command names each one it set (never its value), and they take effect when OmniMem is next started. In the desktop app secrets belong in the keychain, which the command doesn't reach, so it leaves them out and names them: restore from the panel's **Backups** page instead, which puts them in the keychain, or set them again on **Configuration**.

A file you restore is handed to the running OmniMem as a copy in its data folder, which it deletes once read, so it can be anywhere you can read it: a server's OmniMem has a `/tmp` of its own and can't see home folders.

You can also ask for a restore from the dashboard, and the instance does it the next time it asks, within a minute or so; that never touches settings. `CLOUD_RESTORE=false` refuses those, leaving the command on the machine as the only way.

### A new machine from a lost one's backup

Install OmniMem somewhere new, start it, enrol it to the same account, and give it the code:

```bash
omnimem cloud enrol 7KQM-2XWP-9HRT
omnimem cloud backup setup --code 7Q2M-…
omnimem cloud backup restore --settings
```

It picks the newest of the account's backups the code opens, restores its memories and reading list, and puts its settings back, so the new machine answers with the old one's token and the rest of its configuration after a restart. From then on its own backups are sealed with the same code.

**Or from a file, with no enrolment at all.** A backup can be downloaded from the dashboard, or with `omnimem cloud backup download` on any instance of the account, as one `.ombak` file. It is still sealed, so it is safe to keep anywhere and useless without the code. On the new machine:

```bash
omnimem cloud backup setup --code 7Q2M-…
omnimem cloud backup restore --file omnimem-backup-20261130-0230.ombak --settings
```

`omnimem cloud backup open <file> --out <folder>` opens one into `backup.json`, which `omnimem import` reads, and `settings.env`. Both are plain text with your secrets in them, readable only by you, and yours to delete when you are done.

### What we hold and what we don't

- **We hold sealed bytes, and facts about them**: when a backup was made, how big it is, how many records the instance said it holds, which OmniMem version made it, and a short id for the key that sealed it. The id is a hash that says two backups share a key; it says nothing about the key
- **We never hold the key or the code.** Nothing here sends either, and the control plane has no field for them
- **A backup can't be swapped for another or cut short without it showing.** It is sealed in numbered chunks under a key of its own, and one that was changed doesn't open
- **Only your account reaches your backups.** Any instance enrolled to your account can list and fetch them, which is how a replacement gets them back; without the code they are no use to it either
- **Two months means two months.** A backup is deleted for good 62 days after it was made, and one you delete is gone at once. Stop paying, or leave, and no new ones are taken, while those already held stay until their own two months are up

### How big a backup can be

A backup is built in memory before it is sent, so the instance needs free memory of a few times the backup's size for a moment each day. That is small: a store of 8,500 memories is under 10 MB before it is compressed. A backup larger than 100 MB sealed is refused, and one that is more than 100 MB as plain JSON can't be restored by a running OmniMem yet: `omnimem import` on the opened file is the way for a store that size.

## Telepathy

Telepathy keeps your machines' memories in step through OmniMem Cloud's relay. [The guide](../guides/telepathy.md) sets it up across your machines, a hosted instance included, and [telepathy.md](telepathy.md) is the reference. The promise above still holds: what the relay carries is sealed on your machines with a key it never sees. What it does see is:

- your account and the group;
- which of your machines sent each batch of changes, and when;
- how big it is sealed, to within a power of two, since everything is padded first;
- the address it came from;
- when a snapshot was taken, by which machine, and how big it is;
- that two of your machines paired, and when.

Nothing else: not what a memory says, its tags, its project, its key or its namespace, nor your reading list, your recovery code, a pairing code or any key made from them. A hosted OmniMem is the one exception, since it's a machine of yours that runs on ours and so holds the sync key; join it with only that key and it opens none of your backups.

## Running a control plane of your own

The control plane is a small Cloudflare Worker. `CLOUD_URL` points an instance at another one, and has to be an `https://` address.
