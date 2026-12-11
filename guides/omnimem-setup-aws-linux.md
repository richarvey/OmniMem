# Setting Up OmniMem on AWS (Linux)

At the end of this guide OmniMem runs as a systemd service on an EC2 instance, answers on `https://omnimem.yourdomain.com/mcp` through Caddy with an access token in front of it, and backs itself up every night. Nearly all of it applies to any Linux server, so if you're on bare metal, another cloud or a VPS, skip the AWS-specific bits and carry on.

OmniMem 7 is one binary and one SQLite file, which makes this a lot less work than it used to be. No Docker, no Valkey, no working out how much RAM four containers want.

> **The easy way is OmniMem Cloud.** Once OmniMem is running, [enrol it](omnimem-cloud.md) and the dashboard can give it a public HTTPS address such as `https://brave-otter-t.omnimem.cloud`, with no domain, certificate or open port, for €7, £6 or $8 a month. It can also keep a sealed backup a day for two months, for €1.50, £1.25 or $1.75 a month.
>
> If you'd rather run it all on systems of your own, this guide is the self-hosted way.

## Before you start

You need:

- An AWS account with EC2 access
- To be comfortable with SSH and a terminal
- A domain you can point at the instance, for example `omnimem.yourdomain.com`, for HTTPS in step 5
- An Anthropic API key if you want the Claude-powered extras (optional)

## Step 1: Launch an EC2 instance

### Instance type

OmniMem's appetite is mostly the embedding model, a few hundred MB of RAM. A small instance is plenty for one person:

| Instance | vCPUs | RAM | Notes |
|----------|-------|-----|-------|
| `t4g.small` | 2 | 2 GB | ARM64 (Graviton). Comfortable for one person, and what I'd pick |
| `t4g.medium` | 2 | 4 GB | ARM64, room to run other things alongside |
| `t3.small` | 2 | 2 GB | x86_64, if you need Intel |

**Graviton is the one to go for.** It's cheaper, and OmniMem ships a native arm64 build.

### AMI

**Ubuntu 24.04 LTS** or **Debian 13**. Pick the arm64 AMI for Graviton. OmniMem needs glibc 2.38 or newer, which rules out Debian 12, Ubuntu 22.04 and Amazon Linux 2023.

If your account has the prebuilt OmniMem AMI, see [the prebuilt OmniMem AMI](#the-prebuilt-omnimem-ami) below instead: the service is already installed on it.

### Storage

The default 8 GB root volume is enough. OmniMem's binary, model and database fit in well under a gigabyte. Make it 16 GB gp3 if you want headroom for backups.

### Security group

| Port | Source | Purpose |
|------|--------|---------|
| 22 | Your IP | SSH |
| 443 | `0.0.0.0/0` | HTTPS through Caddy (step 5) |
| 80 | `0.0.0.0/0` | Let's Encrypt certificate checks (step 5) |

Keep port 8765 closed to the world. OmniMem will listen on localhost and Caddy will forward to it. If you'd rather skip TLS and reach it only from a VPN, open 8765 to your VPN range instead, and never to `0.0.0.0/0`.

### Key pair and launch

Create or pick an SSH key pair, launch, and note the public IP or DNS name.

## Step 2: Install OmniMem

SSH in:

```bash
ssh -i your-key.pem ubuntu@<instance-ip>
```

Download the package for your architecture from the [releases page](https://code.squarecows.com/ric/omnimem/releases) and install it. On Graviton with Ubuntu or Debian:

```bash
sudo apt install ./omnimem_<version>_arm64.deb
```

On Fedora 39 or later use the `.rpm` (`omnimem-<version>.aarch64.rpm`, or `x86_64` on Intel):

```bash
sudo dnf install ./omnimem-<version>.aarch64.rpm
```

You now have:

- a systemd service, `omnimem.service`, running `omnimem serve` as the `omnimem` system user
- configuration in `/etc/omnimem/omnimem.env`, which is a link to the service's own file, `/var/lib/omnimem/settings/omnimem.env`
- the database, `feeds.yml`, backups and the model cache in `/var/lib/omnimem`

## Step 3: Configure it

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

If you do change `MCP_HOST` to `0.0.0.0` (the VPN route), OmniMem won't start without the token or OAuth. Good.

The [configuration reference](../docs/configuration.md) has everything else.

## Step 4: Start it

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

## Step 5: HTTPS with Caddy

Plain HTTP is fine inside a private network, but for anything on the internet you want TLS. Caddy sorts out Let's Encrypt certificates on its own, which is why I reach for it every time.

Point your domain (`omnimem.yourdomain.com` here) at the instance, and check ports 80 and 443 are open (step 1).

### Install Caddy

```bash
sudo apt install -y debian-keyring debian-archive-keyring apt-transport-https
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

That's the whole thing. OmniMem serves `/mcp`, the OAuth routes and `/healthz` on the one port, and the settings panel at `/admin` on the same one, so there's nothing to route separately.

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

From your own machine, not the instance:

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
  - name: "AWS News Blog"
    url: "https://aws.amazon.com/blogs/aws/feed/"
    topics: ["aws", "cloud"]
  - name: "Rust Blog"
    url: "https://blog.rust-lang.org/feed.xml"
    topics: ["rust", "programming"]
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

### Off to S3

A backup on the same disk isn't much of a backup. Ship them off the instance:

```bash
aws s3 cp /var/lib/omnimem/backups/omnimem-$(date +%Y%m%d).json s3://your-backup-bucket/omnimem/
```

Give the instance an IAM role with write access to that bucket rather than putting keys on the box, and add the copy to the cron job.

## Upgrading

Download the new package and install it over the old one:

```bash
sudo apt install ./omnimem_<new-version>_arm64.deb
sudo systemctl restart omnimem
```

The database migrates itself on start. Take a backup first anyway.

## The prebuilt OmniMem AMI

If your account has the prebuilt OmniMem AMI, the service is already installed.

1. Allow SSH from your IP and leave port 8765 closed.
2. Sign in as `admin` with the launch key.
3. Run `sudo omnimem-info`. It prints a tunnel command for your own machine and a loopback MCP address.
4. Leave the tunnel open while the client runs.

For a direct HTTPS connection instead of the tunnel, point a DNS name at the instance and allow port 443 from anywhere. Then run:

```bash
sudo omnimem-https your.example.com
sudo omnimem-info
```

To have the instance enrol with [OmniMem Cloud](../docs/cloud.md) by itself on first boot, launch it with an enrolment code in its user data: see [launching an instance with a code](../docs/cloud.md#launching-an-instance-with-a-code).

Upgrading an older instance keeps its configured bind address. You can close inbound port 8765 and use the tunnel there too.

## Docker instead

If your instances run everything in containers, use the `richarvey/omnimem` image. The security group and Caddy parts of this guide still apply. See [Running OmniMem in Docker](docker.md).

## Coming from 6.x

1. On the 6.x server, call `dump_to_file` and copy the JSON file across.
2. Import it on the new instance:

```bash
sudo -u omnimem omnimem --db /var/lib/omnimem/omnimem.db import backup.json
sudo systemctl restart omnimem
```

The import re-embeds every memory at roughly 8 ms each. Then change your clients from `/sse` to `/mcp`, and remove the old port 8080 rule from the security group.

## If something isn't working

- **The service won't start.** Run `journalctl -u omnimem -e`. If `MCP_HOST` is `0.0.0.0` without a token or OAuth, OmniMem refuses on purpose and says so. If OAuth is on with a setting missing, the log names it.
- **421 Misdirected Request through Caddy.** OmniMem doesn't trust the hostname. Set `MCP_PUBLIC_URL` (or `OAUTH_BASE_URL`) to the address clients use, and restart OmniMem.
- **Clients get 401.** The token after `Bearer` has to match `MCP_AUTH_TOKEN` exactly.
- **Caddy can't get a certificate.** Ports 80 and 443 must be open and the DNS record must point at the instance. `journalctl -u caddy` says what went wrong.
- **High latency from far away.** Recall embeds your query on the server, so a server in `us-east-1` feels slower from Europe. Launch it in a region near you.
