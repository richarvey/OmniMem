#!/usr/bin/env bash
# The WireGuard tunnel against a real kernel, which no unit test has: a
# WireGuard server in one container, and in another OmniMem's tunnel code
# (crates/omnimem-wireguard/examples/tunnel.rs) run as an ordinary user with
# CAP_NET_ADMIN and nothing else, as the systemd drop-in grants. It passes
# when the server reaches the listener on the tunnel's address, a handshake
# shows, and the interface is gone afterwards.
#
# Anywhere with Docker whose kernel has WireGuard (5.6 or newer). About a
# minute, most of it installing iproute2 and wireguard-tools.
set -euo pipefail

repo="$(cd "$(dirname "$0")/.." && pwd)"
cache="${OMNIMEM_CHECKS_CACHE:-$HOME/.cache/omnimem-checks}"
rust="$(sed -n 's/^FROM rust:\([0-9.]*\)-.*/\1/p' "$repo/ci/desktop/Dockerfile")"
tag="omnimem-wg-check-$$"
image="$tag"
network="$tag"
volume="$tag"
port=8765

cleanup() {
    docker rm -f "$tag-server" "$tag-client" >/dev/null 2>&1 || true
    docker network rm "$network" >/dev/null 2>&1 || true
    docker volume rm "$volume" >/dev/null 2>&1 || true
    docker image rm "$image" >/dev/null 2>&1 || true
}
trap cleanup EXIT

mkdir -p "$cache/target" "$cache/home" "$cache/cargo" "$HOME/.cargo/registry"
docker build --quiet --build-arg RUST_VERSION="$rust" --tag omnimem-checks "$repo/ci/checks" >/dev/null
docker run --rm --user "$(id -u):$(id -g)" \
    --env HOME=/cache/home --env CARGO_HOME=/cache/cargo --env CARGO_TARGET_DIR=/cache/target \
    --volume "$repo:/work:ro" --volume "$cache:/cache" \
    --volume "$HOME/.cargo/registry:/cache/cargo/registry" --workdir /work \
    omnimem-checks cargo build --quiet --locked -p omnimem-wireguard --example tunnel

# Both ends from one image: the tools, and the example beside them. Built
# from the cache folder, never a file mounted from a temporary one.
cp "$cache/target/debug/examples/tunnel" "$cache/wg-check-tunnel"
docker build --quiet --tag "$image" --file - "$cache" >/dev/null <<'EOF'
FROM debian:13-slim
RUN apt-get -q update && apt-get -q -y install --no-install-recommends iproute2 wireguard-tools >/dev/null
COPY wg-check-tunnel /usr/local/bin/tunnel
EOF
rm -f "$cache/wg-check-tunnel"

docker network create "$network" >/dev/null
docker volume create "$volume" >/dev/null

# The server: keys for both ends, its own interface, and then it keeps
# asking for the client down the tunnel until it gets an answer.
docker run -d --name "$tag-server" --network "$network" --network-alias wg-server \
    --cap-add NET_ADMIN --volume "$volume:/shared" "$image" bash -euc '
    umask 077
    server="$(wg genkey)"; client="$(wg genkey)"
    ip link add dev wg0 type wireguard
    wg set wg0 listen-port 51820 private-key <(printf %s "$server") \
        peer "$(printf %s "$client" | wg pubkey)" allowed-ips 10.66.66.2/32
    ip address add 10.66.66.1/24 dev wg0
    ip link set dev wg0 up
    # As a server would hand it out, with what wg-quick alone would act on:
    # a default route and a hook, neither of which may happen.
    cat >/shared/omnimem.conf <<CONF
[Interface]
PrivateKey = $client
Address = 10.66.66.2/24
PostUp = touch /shared/hook-ran

[Peer]
PublicKey = $(printf %s "$server" | wg pubkey)
Endpoint = wg-server:51820
AllowedIPs = 10.66.66.0/24, 0.0.0.0/0
CONF
    chown 1000:1000 /shared/omnimem.conf
    touch /shared/ready
    for _ in $(seq 300); do
        if answer="$(timeout 2 bash -c "exec 3<>/dev/tcp/10.66.66.2/'"$port"' && head -n 1 <&3" 2>/dev/null)" &&
            [ -n "$answer" ]; then
            printf "%s\n" "$answer" >/shared/answer
            exit 0
        fi
        sleep 0.2
    done
    exit 1
' >/dev/null

for _ in $(seq 100); do
    docker run --rm --volume "$volume:/shared" "$image" test -e /shared/ready 2>/dev/null && break
    sleep 0.3
done

# The client: uid 1000 with CAP_NET_ADMIN ambient and nothing else in reach.
client="$(docker run --name "$tag-client" --network "$network" --cap-add NET_ADMIN \
    --volume "$volume:/shared" "$image" bash -euc '
    before="$(ip route show default)"
    setpriv --reuid 1000 --regid 1000 --clear-groups \
        --inh-caps +net_admin --ambient-caps +net_admin --bounding-set -all,+net_admin \
        tunnel /shared/omnimem.conf '"$port"'
    [ "$(ip route show default)" = "$before" ] || { echo "the default route changed" >&2; exit 1; }
    if ip link show dev omnimem >/dev/null 2>&1; then echo "the interface was left behind" >&2; exit 1; fi
    [ ! -e /shared/hook-ran ] || { echo "PostUp ran" >&2; exit 1; }
    echo "gone: no interface, same default route, no hook run"
' 2>&1)" || {
    printf '%s\n' "$client" >&2
    docker logs "$tag-server" >&2 || true
    echo "WireGuard check failed" >&2
    exit 1
}
printf '%s\n' "$client"
docker wait "$tag-server" >/dev/null
answer="$(docker run --rm --volume "$volume:/shared" "$image" cat /shared/answer)"
[ "$answer" = "hello down the tunnel" ] || { echo "the server heard: $answer" >&2; exit 1; }
echo "The server reached OmniMem down the tunnel as an unprivileged user with CAP_NET_ADMIN."
