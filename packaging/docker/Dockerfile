# OmniMem's server image: the Linux server .deb, installed with apt on Debian
# 13 exactly as on a server, running `omnimem serve` in the foreground.
#
# scripts/docker-image.sh builds it, one architecture per runner, from a
# context holding this file and the .deb as omnimem.deb. Everything that
# matters lives in the /data volume (see guides/docker.md).

# cloudflared, for the tunnel OmniMem Cloud offers an enrolled instance:
# Cloudflare's release, pinned and checked, so the container never fetches
# one itself. The version and hashes are the ones in
# crates/omnimem-app/src/cloudflared.rs, and a test there fails until they
# agree. Both architectures are fetched and the one this build is for kept.
FROM debian:13-slim AS cloudflared
ARG TARGETARCH
ARG CLOUDFLARED_VERSION=2026.12.0
ADD --checksum=sha256:55a73f40dfac9bee4a3bde83d8e8ff9364ba35816c4921adca949dc4fb9ba3ef \
    https://github.com/cloudflare/cloudflared/releases/download/${CLOUDFLARED_VERSION}/cloudflared-linux-amd64 /cloudflared/amd64
ADD --checksum=sha256:113022beb797eb4bb1fa4a32f451aac7ea013dbfad1a55ee22b59c424bf2d373 \
    https://github.com/cloudflare/cloudflared/releases/download/${CLOUDFLARED_VERSION}/cloudflared-linux-arm64 /cloudflared/arm64
RUN install -m 0755 "/cloudflared/${TARGETARCH}" /usr/local/bin/cloudflared

FROM debian:13-slim

# The MCP Registry takes this image as OmniMem's only when it says so itself:
# the label must be the name in server.json, letter for letter.
LABEL io.modelcontextprotocol.server.name="io.github.richarvey/omnimem"

# The 6.x images ran as uid 1000 too, so a bind-mounted folder that worked
# with them still does. Made before the package, whose postinst then finds
# the user already there.
RUN groupadd --system --gid 1000 omnimem \
    && useradd --system --uid 1000 --gid omnimem --home-dir /var/lib/omnimem \
        --no-create-home --shell /usr/sbin/nologin --comment "OmniMem" omnimem

COPY omnimem.deb /tmp/omnimem.deb
# The package lets the service save /etc/omnimem/omnimem.env from the
# settings panel. Not here: a save inside the container would be gone the
# next time it's recreated, so the folder goes back to root and the panel
# says to change the environment or a mounted file instead.
RUN apt-get update \
    && DEBIAN_FRONTEND=noninteractive apt-get install -y --no-install-recommends /tmp/omnimem.deb \
    && rm -rf /var/lib/apt/lists/* /tmp/omnimem.deb \
    && install -d -o omnimem -g omnimem -m 0750 /data /data/hf-cache \
    && chown root:root /etc/omnimem && chmod 0755 /etc/omnimem

# The database, feeds.yml and backups sit together in /data; the embedding
# model downloads into it once. 0.0.0.0 so the published port reaches the
# server, which is why it won't start without MCP_AUTH_TOKEN or OAuth.
# These win over the package's /etc/omnimem/omnimem.env, which the server
# still reads: mount your own file there to configure it with comments.
ENV OMNIMEM_DB=/data/omnimem.db \
    HF_HOME=/data/hf-cache \
    MCP_HOST=0.0.0.0

COPY --from=cloudflared /usr/local/bin/cloudflared /usr/local/bin/cloudflared

USER omnimem
WORKDIR /data
VOLUME /data
EXPOSE 8765

# Probe /healthz using the same settings file and environment as serve. An
# ACME listener is not ready until it has a certificate and can answer HTTPS.
# The first start downloads the model (about 90 MB), hence the start period.
HEALTHCHECK --interval=30s --timeout=5s --start-period=180s --retries=3 \
    CMD ["omnimem", "healthcheck"]

ENTRYPOINT ["omnimem"]
CMD ["serve"]
