#!/usr/bin/env bash
# Offline checks for onboarding, restart-time host lists and regional results.
# No credentials or network: the metadata and AWS commands below are fixtures.
set -euo pipefail
repo="$(cd "$(dirname "$0")/.." && pwd)"
work="$(mktemp -d)"
trap 'rm -rf "$work"' EXIT
mkdir -p "$work/bin" "$work/scripts"
export PATH="$work/bin:$PATH"
export OMNIMEM_ENV_FILE="$work/settings"
unset MCP_ALLOWED_HOSTS OMNIMEM_AMI_SUBNET OMNIMEM_AMI_SUBNETS
cat >"$work/bin/curl" <<'STUB'
#!/bin/sh
case "$*" in *latest/api/token*) echo fixture ;; *public-hostname*) printf metadata.example ;; esac
STUB
cat >"$work/bin/omnimem" <<'STUB'
#!/bin/sh
echo OmniMem
STUB
chmod +x "$work/bin/"*

cloud="$repo/packaging/cloud"
cat >"$OMNIMEM_ENV_FILE" <<'SETTINGS'
MCP_PORT=9876
MCP_AUTH_TOKEN=dummy
MCP_PUBLIC_URL=http://plain.example
MCP_ALLOWED_HOSTS=old.example
SETTINGS
"$cloud/omnimem-info" >"$work/info"
grep -Fq 'ExitOnForwardFailure=yes -N -L 127.0.0.1:9876:127.0.0.1:9876' "$work/info"
grep 'claude mcp add' "$work/info" | grep -Fq 'http://127.0.0.1:9876/mcp'
if grep -q plain.example "$work/info"; then exit 1; fi
echo MCP_ACME_DOMAIN=tls.example >>"$OMNIMEM_ENV_FILE"
"$cloud/omnimem-info" | grep 'claude mcp add' | grep -Fq 'https://tls.example/mcp'
echo MCP_PUBLIC_URL=https://proxy.example >>"$OMNIMEM_ENV_FILE"
"$cloud/omnimem-info" | grep 'claude mcp add' | grep -Fq 'https://proxy.example/mcp'
test "$("$cloud/instance-setup" printenv MCP_ALLOWED_HOSTS)" = old.example,metadata.example
echo 'export MCP_ALLOWED_HOSTS = "new.example" # after the restart' >>"$OMNIMEM_ENV_FILE"
test "$("$cloud/instance-setup" printenv MCP_ALLOWED_HOSTS)" = new.example,metadata.example

# omnimem-tunnel: the permission alone, a peer config, and both taken away.
# Nothing here touches the system: every path is a scratch one.
t="$work/tunnel"
mkdir -p "$t/bin" "$t/data" "$t/dropin" "$t/modules"
printf 'MCP_PORT=9876\nMCP_AUTH_TOKEN=dummy\n' >"$t/settings"
cat >"$t/bin/wg" <<'STUB'
#!/bin/sh
# wg show <iface> latest-handshakes, as wg prints it: key, tab, time.
printf 'serverkey\t1800000000\n'
STUB
chmod +x "$t/bin/wg"
# Made-up keys: base64 of 32 bytes of digits and letters.
cat >"$t/peer.conf" <<'CONF'
[Interface]
PrivateKey = MDEyMzQ1Njc4OWFiY2RlZjAxMjM0NTY3ODlhYmNkZWY=
Address = 10.66.66.2/24

[Peer]
PublicKey = ZmVkY2JhOTg3NjU0MzIxMGZlZGNiYTk4NzY1NDMyMTA=
Endpoint = wg.example.com:51820
AllowedIPs = 10.66.66.0/24
CONF
tunnel() {
    PATH="$t/bin:$PATH" OMNIMEM_TUNNEL_TEST=1 OMNIMEM_ENV_FILE="$t/settings" \
        OMNIMEM_DATA_DIR="$t/data" OMNIMEM_DROPIN_DIR="$t/dropin" OMNIMEM_MODULES_DIR="$t/modules" \
        sh "$cloud/omnimem-tunnel" "$@"
}
mode() { stat -c %a "$1" 2>/dev/null || stat -f %Lp "$1"; }

tunnel --allow | grep -Fq "paste the config into the panel's Tunnel page"
grep -Fxq 'AmbientCapabilities=CAP_NET_ADMIN' "$t/dropin/wireguard.conf"
grep -Fxq 'RestrictAddressFamilies=AF_NETLINK' "$t/dropin/wireguard.conf"
test "$(cat "$t/modules/omnimem-wireguard.conf")" = wireguard
test ! -e "$t/data/wireguard"
if grep -q WIREGUARD_CONFIG_FILE "$t/settings"; then exit 1; fi

tunnel "$t/peer.conf" >"$t/out"
grep -Fq 'OmniMem answers on http://10.66.66.2:9876 as well as where it did' "$t/out"
cmp -s "$t/peer.conf" "$t/data/wireguard/omnimem.conf"
test "$(mode "$t/data/wireguard/omnimem.conf")" = 600
test "$(mode "$t/data/wireguard")" = 700
grep -Fxq "WIREGUARD_CONFIG_FILE=$t/data/wireguard/omnimem.conf" "$t/settings"
# Where OmniMem listens is left as it was.
grep -Fxq 'MCP_PORT=9876' "$t/settings"
if grep -q MCP_HOST "$t/settings"; then exit 1; fi

# --off takes the tunnel and leaves the permission, which a cloud image
# has from the start; --forbid takes that too.
tunnel --off >/dev/null
if grep -q '^WIREGUARD_CONFIG_FILE=' "$t/settings"; then exit 1; fi
test ! -e "$t/data/wireguard" -a -e "$t/dropin/wireguard.conf"
tunnel --forbid >/dev/null
test ! -e "$t/dropin/wireguard.conf" -a ! -e "$t/modules/omnimem-wireguard.conf"
grep -Fq 'omnimem.service.d-wireguard.conf' "$cloud/install"

# Not a peer config, and no way to authenticate: both refused, nothing written.
echo 'MCP_PORT=1' >"$t/not.conf"
if tunnel "$t/not.conf" 2>"$t/err"; then exit 1; fi
grep -Fq "isn't a WireGuard peer config" "$t/err"
echo 'MCP_PORT=9876' >"$t/settings"
if tunnel "$t/peer.conf" 2>"$t/err"; then exit 1; fi
grep -Fq 'a tunnel is a way in' "$t/err"
test ! -e "$t/data/wireguard" -a ! -e "$t/dropin/wireguard.conf"

# OAuth switched on in any of the ways OmniMem reads, or a token in the
# service's environment, is authentication enough.
for on in OAUTH_ENABLED=1 OAUTH_ENABLED=YES OAUTH_ENABLED=True; do
    printf 'MCP_PORT=9876\n%s\n' "$on" >"$t/settings"
    tunnel "$t/peer.conf" | grep -Fq 'answers on http://10.66.66.2:9876'
    tunnel --off >/dev/null
done
echo 'MCP_PORT=9876' >"$t/settings"
MCP_AUTH_TOKEN=from-the-environment tunnel "$t/peer.conf" | grep -Fq 'answers on http'
tunnel --forbid >/dev/null

# On every address the tunnel answers on 8765, or WIREGUARD_PORT; every
# address on 8765 itself leaves it none, and nothing is changed.
printf 'MCP_HOST=0.0.0.0\nMCP_PORT=443\nMCP_AUTH_TOKEN=dummy\n' >"$t/settings"
tunnel "$t/peer.conf" | grep -Fq 'answers on http://10.66.66.2:8765 '
echo WIREGUARD_PORT=9100 >>"$t/settings"
tunnel "$t/peer.conf" | grep -Fq 'answers on http://10.66.66.2:9100 '
tunnel --forbid >/dev/null
printf 'MCP_HOST=0.0.0.0\nMCP_AUTH_TOKEN=dummy\n' >"$t/settings"
if tunnel "$t/peer.conf" 2>"$t/err"; then exit 1; fi
grep -Fq 'set WIREGUARD_PORT' "$t/err"
test ! -e "$t/data/wireguard" -a ! -e "$t/dropin/wireguard.conf"
echo "omnimem-tunnel grants, joins, reports and removes offline."

# Use the real copy command and manifest writer, with an isolated dist/ and
# an AWS fixture that knows just these responses. No shell function is mocked
# inside ami-package.sh.
cp "$repo/scripts/ami-package.sh" "$work/scripts/"
cp "$repo/Cargo.toml" "$work/"
cat >"$work/bin/aws" <<'STUB'
#!/bin/sh
case "$*" in
    *'Architecture,Name,State'*) printf 'arm64 image available\n' ;;
    *'Images[0].Description'*) echo description ;;
    *'--region unreachable'*) echo 'could not connect' >&2; exit 1 ;;
    *'--region pending'*) echo ami-pending ;;
    *'--region nosubnet'*) echo ami-nosubnet ;;
    *'--region ready'*) echo ami-ready ;;
    *'wait image-available'*) [ "$AWS_REGION" != pending ] ;;
    *'Images[0].State'*) if [ "$AWS_REGION" = pending ]; then echo pending; else echo available; fi ;;
    *'describe-vpcs'*) if [ "$AWS_REGION" = nosubnet ]; then echo None; else echo vpc-test; fi ;;
    *'Images[0].Architecture'*) echo arm64 ;;
    *'describe-instance-type-offerings'*) echo ready-a ;;
    *'describe-subnets'*) echo subnet-test ;;
    *'create-security-group'*) echo sg-test ;;
    *'run-instances'*) echo i-test ;;
    *'get-console-output'*) echo 'OmniMem loopback check passed' ;;
    *'wait instance-'* | *'terminate-instances'* | *'delete-security-group'*) ;;
    *) echo "unexpected fixture request: $*" >&2; exit 1 ;;
esac
STUB
chmod +x "$work/bin/aws"
export AWS_REGION=source OMNIMEM_AMI_REGIONS="nosubnet pending ready unreachable"
if bash "$work/scripts/ami-package.sh" --copy ami-source >"$work/result" 2>&1; then
    echo "A copy still pending was reported as successful." >&2
    exit 1
fi
manifest="$work/dist/aws/images-arm64.txt"
grep -q '^pending ami-pending failed ' "$manifest"
grep -q '^nosubnet ami-nosubnet not-started ' "$manifest"
grep -q '^unreachable none not-reached ' "$manifest"
grep -qx 'ready ami-ready boot-tested' "$manifest"
grep -q 'is in 3 regions:' "$work/result"
export OMNIMEM_AMI_REGIONS="nosubnet unreachable"
bash "$work/scripts/ami-package.sh" --copy ami-source >"$work/result" 2>&1
grep -q 'is in 2 regions:' "$work/result"
export OMNIMEM_AMI_REGIONS=source
bash "$work/scripts/ami-package.sh" --copy ami-source >"$work/result" 2>&1
grep -qx 'source ami-source built' "$manifest"
echo "Cloud onboarding, host list refresh and regional copy results passed offline."
