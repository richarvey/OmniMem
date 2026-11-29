# OmniMem Cloud

OmniMem Cloud is for running OmniMem in your own cloud account and still having somewhere to see that it's there and healthy. Your memories stay on your instance. The cloud side is a control plane: it knows your instance exists, which version it runs and whether it has checked in lately. It never holds a memory, your MCP token, or anything that could read one.

It's off until you enrol an instance, and you can leave whenever you like.

> The service isn't open yet. This page describes what 7.2 can do once it is, and what you can already inspect.

## Enrolling an instance

1. In the OmniMem Cloud dashboard, ask for an enrolment code. It looks like `7KQM-2XWP-9HRT`, lasts 15 minutes and works once.
2. On the instance:

```bash
omnimem cloud enrol 7KQM-2XWP-9HRT --label "eu-west-1 box"
```

On a server installed from the package, run it as OmniMem's user so the key ends up where the service can read it: `sudo -u omnimem omnimem cloud enrol …`.

That's it. A running OmniMem notices within a minute and starts reporting, then once an hour. No restart, no open ports: the instance only ever calls out.

## What enrolling does

- **It makes a key on your machine.** An Ed25519 key pair is generated there and the private half never leaves it. It's kept in `cloud/instance.json` in the data folder, readable only by OmniMem's user.
- **It sends the public half with your code.** From then on the instance proves who it is by signing each request. There's no shared password that could leak from either end, and nothing the control plane holds lets it act as your instance.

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

You don't have to take that on trust:

```bash
omnimem cloud report
```

prints exactly what your instance would send, without sending it.

## A tunnel from the dashboard

An enrolled instance on a Linux server can be given a public address from the dashboard, with nobody signing in to it. Switch the tunnel on there and within a minute or so the instance has joined OmniMem Cloud's WireGuard server and answers at the name the dashboard shows, such as `https://brave-otter.tunnel.omnimem.cloud/mcp`. Switch it off and the instance leaves.

It is on for every enrolled instance unless you set `CLOUD_TUNNEL=false`. This is the one way enrolling lets anything reach your instance, so here is exactly what it can and can't do:

- **The instance still only calls out**: to the control plane to ask whether there is a tunnel for it, once a minute (more often for a few minutes while you are switching one on, never more than every 15 seconds), and to the WireGuard server. Nothing is opened on its own address
- **The WireGuard key is made on your machine** and only its public half is sent, so the control plane holds nothing that could join the tunnel as your instance
- **An offer has to be signed by the control plane**, with a key your instance was given when it enrolled, and is sealed so only your instance can read it. An offer that fails either check is ignored and logged
- **What comes down the tunnel still needs your token.** The tunnel is another way to the same `/mcp`, with the same `MCP_AUTH_TOKEN` or OAuth in front of it. Without either, the instance takes no tunnel at all
- **It never reroutes your machine**: only the tunnel's own network goes down it
- **If the control plane can't be reached, nothing changes.** A tunnel that is up stays up

A tunnel config of your own (`WIREGUARD_CONFIG_FILE`) always comes first, and the dashboard's is then not asked for. The panel's Tunnel page shows whichever is running. See [WireGuard tunnel to your own server](remote-access.md#wireguard-tunnel-to-your-own-server) for what the tunnel itself does.

> The control plane can't offer a tunnel yet: this is the instance's half.

## Checking and leaving

```bash
omnimem cloud status     # whether this instance is enrolled, and as what
omnimem cloud leave      # the control plane forgets it, and the key is deleted
```

After leaving, nothing more is sent. If the control plane can't be reached, `leave` keeps the key so you can try again; deleting `cloud/instance.json` by hand stops the reports just as well.

## Running a control plane of your own

The control plane is a small Cloudflare Worker. `CLOUD_URL` points an instance at another one, and has to be an `https://` address.
