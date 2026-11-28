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
