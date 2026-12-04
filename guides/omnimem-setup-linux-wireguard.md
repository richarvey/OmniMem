# Setting Up OmniMem on Linux with a WireGuard Tunnel

At the end of this guide OmniMem runs on a machine that opens no ports at all (a box under your desk, a home server behind NAT, a VM with no public address), and it's reachable at `https://omnimem.example.com` with your own domain and certificate. It works by having OmniMem call out over WireGuard to a small server of yours, where a proxy takes the HTTPS and hands requests back down the tunnel.

You don't need OmniMem Cloud for any of this. The server, the proxy and the name are all yours.

The plan: install OmniMem and give it an access token, set up WireGuard and Caddy on a small public server, then point OmniMem at that server with one command.

```
 your client ──HTTPS──▶ the hub (Caddy) ──WireGuard──▶ OmniMem
                        public address                 no open ports
```

## Before you start

You need:

- **A Linux machine for OmniMem**, running Debian 13, Ubuntu 24.04, Fedora 39 or later, with a kernel of 5.6 or newer (all of those have one). It needs to reach the internet, and nothing needs to reach it
- **A small public server for the hub**: the cheapest VPS going is plenty. It needs a public IP address, UDP port 51820 open for WireGuard, and TCP 80 and 443 open for Caddy
- **A domain name** you can add a DNS record to. This guide uses `omnimem.example.com`
- An Anthropic API key if you want the Claude-powered extras (optional)

The tunnel is built into OmniMem's Linux server. On a Mac, on Windows, in the desktop app or in Docker, use [Tailscale](omnimem-setup-linux-tailscale.md) instead: it's WireGuard underneath, with a client for each of them.

Two machines are involved, so each step says which one it's on.

## Step 1: Install OmniMem

**On the OmniMem machine.** Download the package from the [releases page](https://code.squarecows.com/ric/omnimem/releases). On Debian or Ubuntu:

```bash
sudo apt install ./omnimem_<version>_amd64.deb     # or _arm64.deb
```

On Fedora:

```bash
sudo dnf install ./omnimem-<version>.x86_64.rpm    # or .aarch64.rpm
```

That gives you the `omnimem` service, already running on `127.0.0.1:8765`, its settings in `/etc/omnimem/omnimem.env`, and the `omnimem-tunnel` command you'll use in step 5. Install WireGuard's tools too, which `omnimem-tunnel` uses to check the tunnel came up:

```bash
sudo apt install wireguard-tools     # or: sudo dnf install wireguard-tools
```

## Step 2: Give OmniMem an access token

A tunnel is a way in from another machine, so OmniMem won't make one until callers have to prove who they are. Make a token:

```bash
openssl rand -hex 32
```

Put it in `/etc/omnimem/omnimem.env`:

```bash
MCP_AUTH_TOKEN=paste-the-token-here
```

Keep it somewhere safe: your clients send it with every request. Then restart OmniMem so it reads the setting:

```bash
sudo systemctl restart omnimem
```

If you'd rather sign in with OAuth (claude.ai needs that), switch it on now instead or as well: see [claude.ai](claude-ai.md) for the settings.

## Step 3: Set up WireGuard on the hub

**On the hub.** Install WireGuard and make two key pairs, one for the hub and one for OmniMem:

```bash
sudo apt install wireguard-tools
wg genkey | tee hub.key | wg pubkey > hub.pub
wg genkey | tee omnimem.key | wg pubkey > omnimem.pub
```

Write `/etc/wireguard/wg0.conf`, with the hub's private key and OmniMem's public key:

```ini
[Interface]
PrivateKey = <contents of hub.key>
Address = 10.66.66.1/24
ListenPort = 51820

[Peer]
# OmniMem
PublicKey = <contents of omnimem.pub>
AllowedIPs = 10.66.66.2/32
```

Bring it up, now and at every boot:

```bash
sudo systemctl enable --now wg-quick@wg0
```

Make sure UDP 51820 is open, in the VPS provider's firewall as well as any on the machine itself.

## Step 4: Write OmniMem's peer config

**Still on the hub.** Write `peer.conf`, with OmniMem's private key, the hub's public key and the hub's public address:

```ini
[Interface]
PrivateKey = <contents of omnimem.key>
Address = 10.66.66.2/24

[Peer]
PublicKey = <contents of hub.pub>
Endpoint = <the hub's public IP or name>:51820
AllowedIPs = 10.66.66.0/24
```

Give the address its network (`/24`), not a single host (`/32`): with `/32` there's no way back to the hub, and the settings panel's **Tunnel** page refuses such a config.

Copy `peer.conf` to the OmniMem machine (with `scp`, say), then delete `omnimem.key` and `peer.conf` from the hub. That private key belongs to OmniMem alone.

## Step 5: Join the tunnel

**On the OmniMem machine:**

```bash
sudo omnimem-tunnel peer.conf
```

It checks the file is a WireGuard peer config and that a token is set, copies the config to `/var/lib/omnimem/wireguard/omnimem.conf` (readable by OmniMem alone), gives the service the one permission it needs to make a network interface, restarts it and waits for the hub to answer. You should see:

```
The tunnel is up, and OmniMem answers on http://10.66.66.2:8765 as well as where it did.
```

OmniMem never runs as root for this, and it never touches the machine's own routing: only traffic for the tunnel's network goes down it.

Check it from the hub:

```bash
curl http://10.66.66.2:8765/healthz
```

That should answer `{"status": "ok"}`. The tunnel listener is plain HTTP, because WireGuard does the encrypting; Caddy adds HTTPS in the next step.

You can delete `peer.conf` from the OmniMem machine too now: OmniMem has its own copy.

## Step 6: HTTPS with Caddy on the hub

**On the hub.** Point your domain at it first: an `A` record for `omnimem.example.com` with the hub's public IP address. Then install Caddy (see [caddyserver.com](https://caddyserver.com/docs/install) for your distribution) and write `/etc/caddy/Caddyfile`:

```caddyfile
omnimem.example.com {
    reverse_proxy 10.66.66.2:8765
}
```

Reload it:

```bash
sudo systemctl reload caddy
```

Caddy gets a certificate from Let's Encrypt the first time someone visits and renews it from then on, which is why it needs ports 80 and 443.

## Step 7: Tell OmniMem its public name

**On the OmniMem machine.** OmniMem only answers to names it trusts, so add these to `/etc/omnimem/omnimem.env`:

```bash
MCP_PUBLIC_URL=https://omnimem.example.com
ADMIN_TRUSTED_PROXIES=10.66.66.1
```

`MCP_PUBLIC_URL` lets requests for your name through. `ADMIN_TRUSTED_PROXIES` names the hub's tunnel address, so the settings panel believes Caddy when it says a request arrived over HTTPS. Restart:

```bash
sudo systemctl restart omnimem
```

### Check it from outside

From any machine:

```bash
curl https://omnimem.example.com/healthz
```

The same `{"status": "ok"}` means the whole path works: DNS, Caddy's certificate, the tunnel and OmniMem.

## Connect your AI client

Use `https://omnimem.example.com/mcp` with your token. For Claude Code:

```bash
claude mcp add --transport http omnimem https://omnimem.example.com/mcp \
  --header "Authorization: Bearer your-token-here" \
  --scope user
```

Every client has its own guide: see [the guides](README.md). For claude.ai and other clients that sign in in a browser, you'll want OAuth: [claude.ai](claude-ai.md) covers it, with `OAUTH_BASE_URL=https://omnimem.example.com`.

## The settings panel

The panel is at `https://omnimem.example.com/admin`. To sign in from another machine, set `OAUTH_ADMIN_USER` and `OAUTH_ADMIN_PASSWORD` in the settings file and restart: `/admin` then asks for them. See [the settings panel](../docs/settings-panel.md).

Its **Tunnel** page shows the tunnel's state: the latest handshake and the traffic each way. You can also set a tunnel up from there instead of with a file: run `sudo omnimem-tunnel --allow` once, then paste the config into the page.

## Taking it down

```bash
sudo omnimem-tunnel --off       # leave the tunnel; OmniMem keeps the permission
sudo omnimem-tunnel --forbid    # leave it, and take the permission away too
```

OmniMem goes on serving on `127.0.0.1:8765` either way.

## Backing up and upgrading

Everything OmniMem holds is in `/var/lib/omnimem`, the tunnel's config included. Take a backup from the settings panel's **Backups** page, or with `dump_to_file()` from any client.

To upgrade, install the newer package over the old one as in step 1. The database migrates itself on start, and the tunnel comes back with it. Take a backup first anyway.

## If something isn't working

- **"The server hasn't answered yet".** `omnimem-tunnel` waits about a minute for the hub. The usual causes: the hub's `[Peer]` doesn't have OmniMem's public key, UDP 51820 is closed on the hub, or the `Endpoint` is wrong. OmniMem keeps trying in the background, and its log says what it sees: `sudo journalctl -u omnimem -n 20`. On the hub, `sudo wg show` lists a `latest handshake` once the two have spoken.
- **"Set MCP_AUTH_TOKEN (or OAuth) … first: a tunnel is a way in".** Step 2 hasn't taken: check the line is in `/etc/omnimem/omnimem.env` and not commented out.
- **"wg is not installed".** Install `wireguard-tools` on the OmniMem machine (step 1).
- **`421 Misdirected Request` through the domain.** OmniMem doesn't know the name yet: check `MCP_PUBLIC_URL` (step 7) and restart. See [421 and 403 errors](../docs/remote-access.md#421-misdirected-request-or-403-forbidden-origin).
- **Caddy can't get a certificate.** The `A` record has to point at the hub, and ports 80 and 443 have to reach it. Caddy's log says which: `sudo journalctl -u caddy -n 50`.
- **The panel refuses to sign you in over the domain.** `ADMIN_TRUSTED_PROXIES` has to be the hub's tunnel address, `10.66.66.1`.
- **Clients get 401.** The token after `Bearer` has to match `MCP_AUTH_TOKEN` exactly.

What the tunnel deliberately doesn't do (run a config's `PostUp` lines, become the machine's default route, stop OmniMem when it's down) is in [the reference](../docs/remote-access.md#what-it-deliberately-doesnt-do).
