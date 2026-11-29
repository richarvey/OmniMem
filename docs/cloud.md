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

That's it. A running OmniMem notices within a minute and starts reporting, then once an hour. No restart, no open ports: the instance calls out, and nothing calls in.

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

## Checking and leaving

```bash
omnimem cloud status     # whether this instance is enrolled, and as what
omnimem cloud leave      # the control plane forgets it, and the key is deleted
```

After leaving, nothing more is sent. If the control plane can't be reached, `leave` keeps the key so you can try again; deleting `cloud/instance.json` by hand stops the reports just as well.

## Running a control plane of your own

The control plane is a small Cloudflare Worker. `CLOUD_URL` points an instance at another one, and has to be an `https://` address.
