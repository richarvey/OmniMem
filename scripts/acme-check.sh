#!/usr/bin/env bash
# OmniMem fetching its own certificate (MCP_ACME_DOMAIN), end to end, against
# Pebble, Let's Encrypt's small test certificate authority. On Linux with
# Docker: this checkout's binary runs in a debian:13-slim container on a
# private network where it is known as omnimem.test, and Pebble really does
# connect to it to check the name, as Let's Encrypt would on port 443.
#
#   scripts/acme-check.sh             # builds target/debug/omnimem first
#   OMNIMEM_BINARY=path scripts/acme-check.sh
#
# What it checks:
#   - a certificate is fetched, and its chain verifies against Pebble's root
#   - the key and the account are kept readable by OmniMem's user only
#   - MCP still wants its token, and a stray acme-tls/1 connection gets nothing
#   - a restart serves the kept certificate without asking for another
#   - a certificate two thirds through its life is replaced, with no restart
#
# Pebble's certificates last two minutes here, so the whole run takes about
# three. Nothing is left behind: the containers, the network and the
# temporary folder go when it ends.
set -euo pipefail

repo="$(cd "$(dirname "$0")/.." && pwd)"
binary="${OMNIMEM_BINARY:-$repo/target/debug/omnimem}"
# Pinned by digest: Pebble publishes no version tags worth the name.
pebble_image="ghcr.io/letsencrypt/pebble@sha256:0c81f05db371f436c97fb894bd6d2ab8fc9c8e2ce40f8bef8a8e15941bcd75ef"
lifetime=120
name="omnimem-acme-$$"
domain=omnimem.test

if [ -z "${OMNIMEM_BINARY:-}" ]; then
    (cd "$repo" && cargo build -p omnimem)
fi
[ -x "$binary" ] || {
    echo "no binary at $binary" >&2
    exit 1
}

work="$(mktemp -d)"
cleanup() {
    docker rm -f "$name-omnimem" "$name-pebble" >/dev/null 2>&1 || true
    docker network rm "$name" >/dev/null 2>&1 || true
    rm -rf "$work"
}
trap cleanup EXIT

fail() {
    echo "FAILED: $*" >&2
    echo "--- omnimem" >&2
    docker logs "$name-omnimem" 2>&1 | tail -n 40 >&2 || true
    echo "--- pebble" >&2
    docker logs "$name-pebble" 2>&1 | tail -n 20 >&2 || true
    exit 1
}

mkdir -p "$work/data" "$work/pebble"
# tlsPort is where Pebble goes to check a name: OmniMem's own port here,
# 443 on the real internet.
cat >"$work/pebble/config.json" <<EOF
{
  "pebble": {
    "listenAddress": "0.0.0.0:14000",
    "managementListenAddress": "0.0.0.0:15000",
    "certificate": "test/certs/localhost/cert.pem",
    "privateKey": "test/certs/localhost/key.pem",
    "httpPort": 80,
    "tlsPort": 8765,
    "ocspResponderURL": "",
    "externalAccountBindingRequired": false,
    "retryAfter": { "authz": 1, "order": 1 },
    "keyAlgorithm": "ecdsa",
    "profiles": {
      "default": { "description": "two minutes", "validityPeriod": $lifetime }
    }
  }
}
EOF

docker network create "$name" >/dev/null
docker run --detach --name "$name-pebble" --network "$name" --network-alias pebble \
    --publish 127.0.0.1::15000 \
    --env PEBBLE_VA_NOSLEEP=1 --env PEBBLE_WFE_NONCEREJECT=0 \
    --volume "$work/pebble:/config:ro" \
    "$pebble_image" -config /config/config.json >/dev/null
# The certificate Pebble's own API answers with is signed by a root that
# ships in its image. The certificates it issues come from another, made
# fresh each time it starts.
docker cp "$name-pebble:/test/certs/pebble.minica.pem" "$work/pebble-api-root.pem" >/dev/null
management="$(docker port "$name-pebble" 15000/tcp | head -n 1 | sed 's/.*://')"
for _ in $(seq 30); do
    if curl -sf --cacert "$work/pebble-api-root.pem" \
        "https://localhost:$management/roots/0" -o "$work/issuing-root.pem"; then
        break
    fi
    sleep 1
done
[ -s "$work/issuing-root.pem" ] || fail "Pebble did not start"

token="$(openssl rand -hex 32)"
model=()
cache="${HF_HOME:-$HOME/.cache/huggingface}"
if [ -d "$cache" ]; then
    # The embedding model, if this machine already has it, saves a download.
    model=(--volume "$cache:/model" --env HF_HOME=/model)
fi
docker run --detach --name "$name-omnimem" --network "$name" --network-alias "$domain" \
    --publish 127.0.0.1::8765 \
    --user "$(id -u):$(id -g)" \
    --volume "$binary:/usr/local/bin/omnimem:ro" \
    --volume /etc/ssl/certs:/etc/ssl/certs:ro \
    --volume "$work/pebble-api-root.pem:/pebble-api-root.pem:ro" \
    --volume "$work/data:/data" \
    "${model[@]}" \
    --env HOME=/data \
    --env OMNIMEM_DB=/data/omnimem.db \
    --env MCP_HOST=0.0.0.0 \
    --env MCP_AUTH_TOKEN="$token" \
    --env MCP_ACME_DOMAIN="$domain" \
    --env MCP_ACME_DIRECTORY=https://pebble:14000/dir \
    --env MCP_ACME_ROOT=/pebble-api-root.pem \
    debian:13-slim omnimem serve >/dev/null
port="$(docker port "$name-omnimem" 8765/tcp | head -n 1 | sed 's/.*://')"

# Verified HTTPS: the name on the certificate, the chain up to Pebble's root.
https() {
    curl -sS --max-time 5 --cacert "$work/issuing-root.pem" \
        --resolve "$domain:$port:127.0.0.1" "$@"
}
healthy() {
    [ "$(https -o /dev/null -w '%{http_code}' "https://$domain:$port/healthz" 2>/dev/null)" = 200 ]
}
serial() {
    openssl s_client -connect "127.0.0.1:$port" -servername "$domain" </dev/null 2>/dev/null |
        openssl x509 -noout -serial 2>/dev/null
}
wait_until() {
    local seconds="$1"
    shift
    for _ in $(seq "$seconds"); do
        if "$@"; then
            return 0
        fi
        sleep 1
    done
    return 1
}

wait_until 120 healthy || fail "no certificate that verifies was served"
first="$(serial)"
[ -n "$first" ] || fail "could not read the certificate's serial number"
echo "fetched a certificate ($first)"

kept="$(find "$work/data/acme" -name identity.pem)"
[ -n "$kept" ] || fail "the key was not kept in the data folder"
for file in "$kept" "$(dirname "$kept")/account.json"; do
    [ "$(stat -c %a "$file")" = 600 ] || fail "$file is not mode 600"
done
echo "the key and the account are kept, mode 600"

status="$(https -o /dev/null -w '%{http_code}' -X POST "https://$domain:$port/mcp")"
[ "$status" = 401 ] || fail "MCP without a token answered $status, not 401"
if openssl s_client -connect "127.0.0.1:$port" -servername "$domain" -alpn acme-tls/1 \
    </dev/null >"$work/stray.txt" 2>&1 && grep -q 'BEGIN CERTIFICATE' "$work/stray.txt"; then
    fail "a stray acme-tls/1 connection was shown a certificate"
fi
echo "MCP wants its token, and a stray acme-tls/1 connection gets nothing"

restarted="$(date -u +%Y-%m-%dT%H:%M:%SZ)"
docker restart --timeout 10 "$name-omnimem" >/dev/null
port="$(docker port "$name-omnimem" 8765/tcp | head -n 1 | sed 's/.*://')"
wait_until 60 healthy || fail "nothing was served after a restart"
[ "$(serial)" = "$first" ] || fail "a restart did not serve the kept certificate"
if docker logs --since "$restarted" "$name-omnimem" 2>&1 | grep -q 'asking for a certificate'; then
    fail "a restart asked for a certificate it already had"
fi
echo "a restart serves the kept certificate without asking again"

renewed() {
    local now
    now="$(serial)"
    [ -n "$now" ] && [ "$now" != "$first" ]
}
wait_until "$lifetime" renewed || fail "the certificate was not renewed"
healthy || fail "the renewed certificate does not verify"
echo "renewed without a restart ($(serial))"
echo "acme-check: all passed"
