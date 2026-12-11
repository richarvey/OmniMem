# Setting Up OmniMem on Google Cloud Platform (Linux)

At the end of this guide OmniMem runs as a systemd service on a Compute Engine VM, answers on `https://omnimem.yourdomain.com/mcp` through Caddy with an access token in front of it, and backs itself up every night. The GCP-specific parts are clearly marked, and the Linux parts work anywhere.

OmniMem 7 is one binary with a SQLite file, so a small VM does the job. No Docker, no Valkey, no container sizing.

> **The easy way is OmniMem Cloud.** Once OmniMem is running, [enrol it](omnimem-cloud.md) and the dashboard can give it a public HTTPS address such as `https://brave-otter-t.omnimem.cloud`, with no domain, certificate or open port, for €7, £6 or $8 a month. It can also keep a sealed backup a day for two months, for €1.50, £1.25 or $1.75 a month.
>
> If you'd rather run it all on systems of your own, this guide is the self-hosted way.

## Before you start

You need:

- A GCP account with a project and billing switched on
- The `gcloud` CLI installed locally, or Cloud Shell
- To be comfortable with SSH and a terminal
- A domain you can point at the VM, for example `omnimem.yourdomain.com`, for HTTPS in step 6
- An Anthropic API key if you want the Claude-powered extras (optional)

## Step 1: Create a VM

### With gcloud

```bash
gcloud compute instances create omnimem \
  --zone=europe-west2-a \
  --machine-type=e2-small \
  --image-family=debian-13 \
  --image-project=debian-cloud \
  --boot-disk-size=10GB \
  --boot-disk-type=pd-balanced \
  --tags=omnimem
```

Pick a zone near where you work. The example uses `europe-west2-a`, London, because that's where I am.

### Picking a machine type

OmniMem needs a few hundred MB of RAM, mostly for the embedding model:

| Machine type | vCPUs | RAM | Notes |
|-------------|-------|-----|-------|
| `e2-small` | 2 | 2 GB | Comfortable for one person |
| `e2-medium` | 2 | 4 GB | Room to run other things alongside |
| `t2a-standard-1` | 1 | 4 GB | ARM64 (Tau T2A), native arm64 build |

For arm64, use `--machine-type=t2a-standard-1` and `--image-family=debian-13-arm64`.

### Or in the Console

1. **Compute Engine → VM instances → Create instance**
2. Set the name, region and machine type
3. **Boot disk → Change**: Debian 13 (or Ubuntu 24.04), 10 GB balanced persistent disk
4. Add the network tag `omnimem`
5. **Create**

## Step 2: Open the firewall

You'll put OmniMem behind Caddy for HTTPS (step 6), so open 80 and 443 and keep 8765 closed:

```bash
gcloud compute firewall-rules create allow-omnimem-https \
  --allow tcp:80,tcp:443 \
  --source-ranges=0.0.0.0/0 \
  --target-tags=omnimem \
  --description="HTTPS for OmniMem through Caddy"
```

If you'd rather reach OmniMem directly from a VPN instead, allow `tcp:8765` from your VPN range only. Never from `0.0.0.0/0`.

## Step 3: Install OmniMem

SSH in:

```bash
gcloud compute ssh omnimem --zone=europe-west2-a
```

Download the `.deb` for your architecture from the [releases page](https://code.squarecows.com/ric/omnimem/releases) and install it:

```bash
sudo apt install ./omnimem_<version>_amd64.deb
```

On a T2A VM it's `omnimem_<version>_arm64.deb`.

You now have:

- a systemd service, `omnimem.service`, running `omnimem serve` as the `omnimem` system user
- configuration in `/etc/omnimem/omnimem.env`, which is a link to the service's own file, `/var/lib/omnimem/settings/omnimem.env`
- the database, `feeds.yml`, backups and the model cache in `/var/lib/omnimem`

## Step 4: Configure it

Generate an access token:

```bash
openssl rand -hex 32
```

Open the settings file:

```bash
sudo -u omnimem nano /var/lib/omnimem/settings/omnimem.env
```

Add the token, and your Anthropic key if you have one:

```bash
MCP_AUTH_TOKEN=paste-the-token-here
ANTHROPIC_API_KEY=sk-ant-your-key-here    # optional
```

Leave `MCP_HOST` at its default, `127.0.0.1`. Caddy is going to talk to OmniMem over localhost, so it never needs to listen anywhere else.

If you do change `MCP_HOST` to `0.0.0.0` (the VPN route), OmniMem won't start without the token or OAuth.

The [configuration reference](../docs/configuration.md) has everything else.

## Step 5: Start it

The package started OmniMem when you installed it, with none of the settings above. Restart it so it reads them:

```bash
sudo systemctl restart omnimem
journalctl -u omnimem -f
```

The first start downloads the embedding model, about 90 MB. You're in business when the log says the MCP server is listening on `/mcp`:

```
… INFO omnimem_mcp::http: OmniMem MCP server listening on /mcp address=127.0.0.1:8765 auth="bearer" scheme="http"
```

Check it:

```bash
curl http://127.0.0.1:8765/healthz
```

You should see:

```
{"status": "ok"}
```

## Step 6: HTTPS with Caddy

Caddy gets a Let's Encrypt certificate for your domain on its own, as long as the domain points at the VM's external IP. Sort the IP out first.

### Using a static external IP

VMs get an ephemeral external IP by default, and it can change when the VM restarts. Then your DNS points at the wrong thing. Reserve one:

```bash
gcloud compute addresses create omnimem-ip --region=europe-west2

gcloud compute instances delete-access-config omnimem \
  --zone=europe-west2-a \
  --access-config-name="External NAT"

gcloud compute instances add-access-config omnimem \
  --zone=europe-west2-a \
  --address=$(gcloud compute addresses describe omnimem-ip --region=europe-west2 --format='get(address)')
```

Point your domain (`omnimem.yourdomain.com` here) at that address.

### Install Caddy

On the VM:

```bash
sudo apt install -y debian-keyring debian-archive-keyring apt-transport-https curl
curl -1sLf 'https://dl.cloudsmith.io/public/caddy/stable/gpg.key' | sudo gpg --dearmor -o /usr/share/keyrings/caddy-stable-archive-keyring.gpg
curl -1sLf 'https://dl.cloudsmith.io/public/caddy/stable/debian.deb.txt' | sudo tee /etc/apt/sources.list.d/caddy-stable.list
sudo apt update
sudo apt install caddy
```

### Configure Caddy

Put this in `/etc/caddy/Caddyfile`:

```
omnimem.yourdomain.com {
    reverse_proxy localhost:8765
}
```

One port, one line. `/mcp`, the OAuth routes and `/healthz` all come from OmniMem on 8765.

### Tell OmniMem its public address

OmniMem only answers to hostnames it trusts. Add yours to `/etc/omnimem/omnimem.env`:

```bash
MCP_PUBLIC_URL=https://omnimem.yourdomain.com
```

Then restart both:

```bash
sudo systemctl restart omnimem caddy
```

### Check it from outside

From your own machine, not the VM:

```bash
curl https://omnimem.yourdomain.com/healthz
```

The same `{"status": "ok"}` means Caddy has its certificate and is forwarding to OmniMem.

## Connect your AI client

### Claude Code

On the machine where you run Claude Code:

```bash
claude mcp add --transport http omnimem https://omnimem.yourdomain.com/mcp \
  --header "Authorization: Bearer your-token-here" \
  --scope user
```

So you aren't asked on every call, allow the OmniMem tools in `~/.claude/settings.json`:

```json
{
  "permissions": {
    "allow": [
      "mcp__omnimem__*"
    ]
  }
}
```

The [connection guides](README.md) cover the other agents.

### claude.ai

claude.ai connects with OAuth rather than a token. Add these to the environment file and restart OmniMem:

```bash
OAUTH_ENABLED=true
OAUTH_BASE_URL=https://omnimem.yourdomain.com
OAUTH_ADMIN_USER=admin
OAUTH_ADMIN_PASSWORD=a-strong-password-here
```

Then follow [the claude.ai guide](claude-ai.md). Your token-based clients keep working alongside it.

## RSS feeds (optional)

OmniMem can read feeds into its knowledge. List them in `feeds.yml`:

```bash
sudo -u omnimem nano /var/lib/omnimem/feeds.yml
```

```yaml
feeds:
  - name: "Google Cloud Blog"
    url: "https://cloud.google.com/blog/rss"
    topics: ["gcp", "cloud"]
  - name: "Go Blog"
    url: "https://go.dev/blog/feed.atom"
    topics: ["go", "programming"]
```

OmniMem picks up the change on its own. See [RSS and knowledge](../docs/rss-knowledge.md) for the rest of the format.

## Backing up

Everything lives in `/var/lib/omnimem`, and the database is one SQLite file. Don't copy it while OmniMem is running. Take a proper backup instead.

### Nightly backups

```bash
sudo crontab -u omnimem -e
```

```
0 2 * * * /usr/bin/omnimem --db /var/lib/omnimem/omnimem.db export /var/lib/omnimem/backups/omnimem-$(date +\%Y\%m\%d).json
```

### Off to Cloud Storage

A backup on the same disk isn't much of a backup. Ship them off the VM:

```bash
gcloud storage cp /var/lib/omnimem/backups/omnimem-$(date +%Y%m%d).json gs://your-backup-bucket/omnimem/
```

Give the VM's service account write access to the bucket and add the copy to the cron job.

## Upgrading

Download the new package and install it over the old one:

```bash
sudo apt install ./omnimem_<new-version>_amd64.deb
sudo systemctl restart omnimem
```

The database migrates itself on start. Take a backup first anyway.

## Saving money

### Stop it when you're not using it

```bash
gcloud compute instances stop omnimem --zone=europe-west2-a
gcloud compute instances start omnimem --zone=europe-west2-a
```

A stopped VM only costs its disk. Your memories are on that disk, so nothing's lost.

### Spot VMs

For personal use, `--provisioning-model=SPOT` saves a lot, with the catch that GCP can take the VM back at short notice. OmniMem writes every change to disk as it goes, so a reclaimed VM only needs starting again.

## Docker instead

If you'd rather run containers, the `richarvey/omnimem` image works on any VM. The firewall and Caddy steps still apply. See [Running OmniMem in Docker](docker.md).

## Coming from 6.x

1. On the 6.x server, call `dump_to_file` and copy the JSON file across.
2. Import it on the new VM:

```bash
sudo -u omnimem omnimem --db /var/lib/omnimem/omnimem.db import backup.json
sudo systemctl restart omnimem
```

The import re-embeds every memory at roughly 8 ms each. Then change your clients from `/sse` to `/mcp`, and delete the old firewall rule for port 8080.

## If something isn't working

- **Can't SSH in.** The default network allows port 22, but custom networks might not.
- **The service won't start.** Run `journalctl -u omnimem -e`. If `MCP_HOST` isn't local and there's no token or OAuth, OmniMem refuses on purpose and says so. If OAuth is on with a setting missing, the log names it.
- **421 Misdirected Request through Caddy.** OmniMem doesn't trust the hostname. Set `MCP_PUBLIC_URL` (or `OAUTH_BASE_URL`) to the address clients use, and restart OmniMem.
- **External IP changed after a restart.** Reserve a [static IP](#using-a-static-external-ip) and update DNS.
- **Caddy can't get a certificate.** Ports 80 and 443 must be open and your DNS A record must point at the VM. `journalctl -u caddy` says what went wrong.
