# Connecting OmniMem to OmniMem Cloud

OmniMem Cloud is the optional service that sits beside an OmniMem you run yourself. Connect your instance and you get somewhere to see it's up and healthy, and three things you can switch on if you want them: a public HTTPS address without opening a port, encrypted backups, and telepathy to keep several machines in step.

Your memories stay on your machine. The cloud side knows your instance exists, which version it runs and when it last checked in, and that's it. It never holds a memory, your MCP token, or a key that could read either.

> OmniMem Cloud is in preview and isn't open to everyone yet. This guide covers OmniMem 7.3.

## Before you start

You need:

- **OmniMem 7.3 or later**, any flavour: the desktop app, the server `.deb` or `.rpm`, the Docker image, or an instance launched from AWS Marketplace
- **An OmniMem Cloud account.** Sign in at [omnimem.cloud](https://omnimem.cloud) with your email address and it sends you a link. There's no password to forget
- **A way to run the `omnimem` command** on the machine. Where it lives depends on how you installed it:

| Installed with | Run it as |
|---|---|
| Homebrew on a Mac | `omnimem …` |
| The DMG | `/Applications/OmniMem.app/Contents/MacOS/omnimem …` |
| The Windows MSI | `& "$env:LOCALAPPDATA\Programs\OmniMem\omnimem.exe" …` |
| The Flatpak | `flatpak run com.squarecows.OmniMem …` |
| The `.deb` or `.rpm` | `sudo -u omnimem omnimem …` |
| Docker | `docker exec omnimem omnimem …` |

On a server, always run it as OmniMem's own user as shown. Run as root it would leave files in OmniMem's data folder that the service can't read.

## Step 1: Make an enrolment code

In the dashboard, choose a name for the instance and ask for an enrolment code. It looks like `7KQM-2XWP-9HRT`, works once and lasts 15 minutes, so have a terminal on the machine ready first.

## Step 2: Enrol the instance

On the machine:

```bash
omnimem cloud enrol 7KQM-2XWP-9HRT --label "laptop"
```

That's the whole of it. A running OmniMem notices within a minute and starts reporting, then once an hour. You don't need to restart anything, and nothing is opened on your machine: it only ever calls out.

Enrolling makes an Ed25519 key pair on your machine and sends only the public half with the code. The private half stays in `cloud/instance.json` in the data folder, readable only by OmniMem's user, and from then on every request is signed with it. There's no shared password that could leak from either end.

Once it's enrolled, the settings panel grows a **Cloud** section in its sidebar, with the **Tunnel**, **Cloud backups** and **Telepathy** pages, within a few seconds and without a restart.

## Step 3: Check it worked

```bash
omnimem cloud status
```

says whether the instance is enrolled and as what, and the dashboard shows it with its version and when it last checked in.

If you'd like to see exactly what it sends before trusting it, this prints the hourly report without sending it:

```bash
omnimem cloud report
```

```json
{
  "version": "7.3.0",
  "started_at": 1795000000,
  "memories": {"episodic": 1200, "project": 14, "knowledge": 380, "preference": 9, "skill": 3},
  "store_bytes": 48000000,
  "queue_depth": 0,
  "last_backup_at": null,
  "certificate_expires_at": 1803000000,
  "update_available": false
}
```

A version, some times and some counts. There's no field a memory, a project name or a tag could travel in, and the cloud refuses a report carrying a field it doesn't know, so a later OmniMem can't quietly start sending more.

## A public address for claude.ai and Mistral

claude.ai, Mistral's Le Chat and other web clients can't reach `127.0.0.1`. They need OmniMem on a public HTTPS address, and the tunnel gives you one without a domain, a certificate or a port forward.

The tunnel only ever carries what `/mcp` already protects, so OmniMem won't ask for one until it has a way to say no to strangers. Set `MCP_AUTH_TOKEN`, or switch on OAuth, first. claude.ai and Mistral need OAuth, so the usual order is:

1. Set `MCP_AUTH_TOKEN` on the panel's **Configuration** page (or keep the one the package made)
2. Switch the tunnel on for the instance in the dashboard. Within a minute or so the panel's **Tunnel** page says **connected** and shows the address, something like `https://brave-otter-t.omnimem.cloud`
3. Switch on OAuth (`OAUTH_ENABLED=true`) and restart OmniMem. You can leave `OAUTH_BASE_URL` empty: OAuth takes the tunnel's address when OmniMem starts and says so in the log
4. Add `https://brave-otter-t.omnimem.cloud/mcp` as a connector in claude.ai, following the [claude.ai guide](claude-ai.md) from its connector step, or in Mistral with the [Mistral guide](mistral.md)

The tunnel is Cloudflare's `cloudflared`, run by OmniMem. If it isn't installed, OmniMem downloads a pinned release the first time a tunnel is switched on and checks its SHA-256 before keeping it; the Docker image already has it. On Windows on Arm, install `cloudflared` yourself and set `CLOUDFLARED_PATH`.

A few things worth knowing:

- **The settings panel treats the tunnel as the internet.** It opens through it only over HTTPS and with a sign-in, never as if you were sitting at the machine
- **TLS ends at Cloudflare's edge.** Traffic is encrypted to Cloudflare and again from Cloudflare to your machine, but Cloudflare's servers see it in between. If that's not for you, the [Tailscale](omnimem-setup-linux-tailscale.md) and [Cloudflare on your own domain](omnimem-setup-linux-cloudflare.md) guides do the same job on your own terms
- **If OmniMem Cloud can't be reached, a tunnel that's up stays up**
- **Don't want it at all?** `CLOUD_TUNNEL=false` stops the instance ever asking for one

A tunnel is €7, £6 or $8 a month, or eleven times that for a year.

## Backups

For €1.50, £1.25 or $1.75 a month, with 500 MB included, OmniMem Cloud keeps a backup a day for two months. Each one is sealed on your machine before it leaves, with a key that never leaves, so we can't read any of them.

Switch backups on for the instance in the dashboard, then make the key, either from **Cloud backups** in the panel (**Make the backup key**) or with:

```bash
omnimem cloud backup setup
```

It shows a recovery code, 14 groups of four characters. **Put it in a password manager or on paper, somewhere that isn't this machine.** There's no reset: lose the machine and the code together and the backups are noise to everyone, us included.

The first backup is taken straight away, then one a day at the time you pick in the dashboard. Restoring, downloading, and building a new machine from a lost one's backups are all in the [OmniMem Cloud reference](../docs/cloud.md#backups).

## More than one machine

If you run OmniMem on a laptop, a desktop and a server, [telepathy](telepathy.md) keeps them sharing one memory through OmniMem Cloud. Enrol each machine as above, put them in a group in the dashboard, then follow that guide to join them. It's €7, £6 or $8 a month for a group of up to five machines.

## On AWS

The dashboard's **Launch on AWS** button starts OmniMem from AWS Marketplace in your own account through CloudFormation, with an enrolment code already in it, so the instance enrols itself the first time it boots and nobody has to sign in to it. A Marketplace instance also gets a name of its own, such as `team-memory.eu-west-1.omnimem.cloud`. The [AWS guide](omnimem-setup-aws-linux.md) covers the rest of running it.

## Leaving

```bash
omnimem cloud leave
```

The cloud forgets the instance and the key is deleted, and nothing more is sent. If the cloud can't be reached, the key is kept so you can try again, and deleting `cloud/instance.json` by hand stops the reports just as well. Your memories aren't touched either way.

## Troubleshooting

**Enrolling refuses the code.** A code works once and for 15 minutes, so one you've used or waited too long with is gone. Make a new one in the dashboard.

**The Cloud section doesn't appear in the panel.** Run `omnimem cloud status`. If it says enrolled, reload the page.

**The tunnel is switched on in the dashboard but the Tunnel page still says Off.** The instance won't ask for a tunnel until `MCP_AUTH_TOKEN` or OAuth is set, or if `CLOUD_TUNNEL` is off; the page says which. Fix that and it asks within a minute.

**The Tunnel page shows Error.** It says why underneath. Behind a proxy that blocks GitHub, install `cloudflared` from Cloudflare's own package and OmniMem will find it on the PATH, or point `CLOUDFLARED_PATH` at it.

Everything here, down to what each check does, is in the [OmniMem Cloud reference](../docs/cloud.md).
