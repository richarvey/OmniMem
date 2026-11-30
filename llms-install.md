# Installing OmniMem, for an AI agent doing it on someone's behalf

OmniMem is a memory server you run yourself. It speaks MCP over streamable HTTP at `/mcp` on port 8765, and there is no stdio mode, so installing it is two jobs: get the server running, then give the client its URL.

Ask the person which of these they want before you start. Don't run more than one: each would be a separate, empty memory.

## 1. Run the server

### With Docker (any machine with Docker, amd64 or arm64)

```bash
docker run -d --name omnimem \
  --restart unless-stopped \
  -p 127.0.0.1:8765:8765 \
  -v omnimem-data:/data \
  -e MCP_AUTH_TOKEN="$(openssl rand -hex 32)" \
  richarvey/omnimem:latest
```

The token is required: inside a container OmniMem listens beyond localhost, and it refuses to do that without authentication. Read it back for the client's config with:

```bash
docker exec omnimem printenv MCP_AUTH_TOKEN
```

The first start downloads the embedding model (about 90 MB), so give it a minute or two, then check it:

```bash
curl -s http://127.0.0.1:8765/healthz
```

That answers `{"status": "ok"}` once it's ready. Everything it keeps is in the `omnimem-data` volume.

### As a desktop app (Windows x64, macOS on Apple silicon, Linux)

Download the installer for the platform from https://github.com/richarvey/OmniMem/releases/latest and have the person open it: the `.msi` on Windows, the `.dmg` on a Mac, the `.flatpak` on Linux. It sits in the tray or menu bar and serves `http://127.0.0.1:8765/mcp` with no token, because it only listens on the machine itself.

### As a service on a Linux server

Install the `.deb` or `.rpm` from the same releases page (glibc 2.38 or newer: Debian 13, Ubuntu 24.04, Fedora 39). It runs as the `omnimem` systemd service on `127.0.0.1:8765`, configured in `/etc/omnimem/omnimem.env`.

## 2. Add it to the client

The URL is `http://127.0.0.1:8765/mcp`. With Docker, send the token as a bearer header; the desktop app and a default server install need no header.

For Cline, in `cline_mcp_settings.json`:

```json
{
  "mcpServers": {
    "omnimem": {
      "type": "streamableHttp",
      "url": "http://127.0.0.1:8765/mcp",
      "headers": {
        "Authorization": "Bearer PASTE-THE-TOKEN-HERE"
      }
    }
  }
}
```

Leave `headers` out when there is no token. Other clients take the same URL and header in their own format; there is a guide for each in https://github.com/richarvey/OmniMem/tree/main/guides.

## 3. Check it works

Call the `health` tool: an answer at all means the client is connected and signed in. Then call `briefing` at the start of each session: the server sends its own usage guide when a client connects, so there's no instructions file to add.

## If something's wrong

- **Connection refused**: the server isn't up yet, or the model is still downloading. `docker logs omnimem` says which.
- **401**: the token in the header isn't the one the server was started with.
- **The container exits at once**: it was started without `MCP_AUTH_TOKEN`.
- **Port 8765 is taken**: publish another one (`-p 127.0.0.1:8766:8765`) and use that in the URL.
