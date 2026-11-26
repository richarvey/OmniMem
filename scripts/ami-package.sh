#!/usr/bin/env bash
# OmniMem's Amazon Machine Image, for this machine's architecture or the one
# named, from the server .deb that scripts/linux-package.sh left in
# $OMNIMEM_DIST (default dist/linux):
#
#   scripts/ami-package.sh [arm64|amd64]     build it and test it
#   scripts/ami-package.sh --test AMI_ID     test an image already built
#
# Needs Docker (Packer runs in its own container) and AWS credentials in the
# environment or ~/.aws, for an account that may run instances and register
# images in $AWS_REGION (default: the profile's region). An account with no
# default VPC there names a public subnet in $OMNIMEM_AMI_SUBNET. The image is
# private to that account; publishing it to AWS Marketplace is a separate step.
#
# The test launches one instance from the image, behind a security group
# that lets in this machine's address only, and checks what the image
# promises: a token of its own made on first boot and printed nowhere, MCP
# refused without it and answered with it at the instance's public address,
# no key but the launch key, and the embedding model already there. A second
# instance checks its token differs, then answers HTTPS on port 443 with a
# certificate made on the spot. Then it removes everything it made.
set -euo pipefail

repo="$(cd "$(dirname "$0")/.." && pwd)"
dist="${OMNIMEM_DIST:-$repo/dist/linux}"
version="$(sed -n 's/^version = "\(.*\)"$/\1/p' "$repo/Cargo.toml" | head -n 1)"
pkgver="$(printf %s "$version" | tr - \~)"
region="${AWS_REGION:-$(aws configure get region)}"
export AWS_REGION="$region" AWS_DEFAULT_REGION="$region" AWS_PAGER=""
subnet="${OMNIMEM_AMI_SUBNET:-}"

test_image() {
    # Not local: the exit trap runs after this function has returned.
    ami="$1" ids=() sg=""
    local arch type tag key me work
    arch="$(aws ec2 describe-images --image-ids "$ami" --query 'Images[0].Architecture' --output text)"
    case "$arch" in arm64) type=t4g.small ;; *) type=t3.small ;; esac
    tag="omnimem-ami-test-$$"
    work="$(mktemp -d)"
    key="$work/key"
    test_tag="$tag" test_work="$work"
    cleanup() {
        [ "${#ids[@]}" -eq 0 ] || {
            aws ec2 terminate-instances --instance-ids "${ids[@]}" >/dev/null 2>&1 || true
            aws ec2 wait instance-terminated --instance-ids "${ids[@]}" 2>/dev/null || true
        }
        aws ec2 delete-key-pair --key-name "$test_tag" >/dev/null 2>&1 || true
        [ -z "$sg" ] || aws ec2 delete-security-group --group-id "$sg" >/dev/null 2>&1 || true
        rm -rf "$test_work"
    }
    trap cleanup EXIT
    fail() {
        echo "image test failed: $*" >&2
        exit 1
    }

    aws ec2 create-key-pair --key-name "$tag" --key-type ed25519 \
        --query KeyMaterial --output text >"$key"
    chmod 600 "$key"
    me="$(curl -sf https://checkip.amazonaws.com)"
    local vpc=() net=(--security-group-ids)
    if [ -n "$subnet" ]; then
        vpc=(--vpc-id "$(aws ec2 describe-subnets --subnet-ids "$subnet" --query 'Subnets[0].VpcId' --output text)")
    fi
    sg="$(aws ec2 create-security-group --group-name "$tag" "${vpc[@]}" \
        --description "OmniMem image test, removed when it ends" --query GroupId --output text)"
    net+=("$sg")
    [ -z "$subnet" ] || net=(--network-interfaces "DeviceIndex=0,SubnetId=$subnet,AssociatePublicIpAddress=true,Groups=$sg")
    for port in 22 443 8765; do
        aws ec2 authorize-security-group-ingress --group-id "$sg" --protocol tcp \
            --port "$port" --cidr "$me/32" >/dev/null
    done

    launch() {
        aws ec2 run-instances --image-id "$ami" --instance-type "$type" --key-name "$tag" \
            "${net[@]}" \
            --tag-specifications "ResourceType=instance,Tags=[{Key=Name,Value=$tag}]" \
            --query 'Instances[0].InstanceId' --output text
    }
    # Signs in once sshd is up, as Debian's `admin`.
    on() {
        local host="$1"
        shift
        ssh -i "$key" -o StrictHostKeyChecking=no -o UserKnownHostsFile=/dev/null \
            -o LogLevel=ERROR -o ConnectTimeout=5 "admin@$host" "$@"
    }
    address() {
        aws ec2 wait instance-running --instance-ids "$1"
        # The public name, or the address in a VPC that gives no names.
        aws ec2 describe-instances --instance-ids "$1" --output text \
            --query 'Reservations[0].Instances[0].[PublicDnsName,PublicIpAddress]' |
            tr '\t' '\n' | grep -v -e '^$' -e '^None$' | head -n 1
    }
    token_of() {
        local host="$1" token=""
        for _ in $(seq 1 60); do
            token="$(on "$host" "sudo sed -n 's/^MCP_AUTH_TOKEN=//p' /etc/omnimem/omnimem.env" 2>/dev/null)" && [ -n "$token" ] && break
            sleep 5
        done
        printf %s "$token"
    }

    ids+=("$(launch)")
    ids+=("$(launch)")
    local host other token second
    host="$(address "${ids[0]}")"
    other="$(address "${ids[1]}")"
    token="$(token_of "$host")"
    [[ "$token" =~ ^[0-9a-f]{64}$ ]] || fail "no token was made on first boot"
    second="$(token_of "$other")"
    [[ "$second" =~ ^[0-9a-f]{64}$ ]] || fail "the second instance made no token"
    [ "$token" != "$second" ] || fail "two instances have the same token"

    for _ in $(seq 1 40); do
        [ "$(curl -s -m 5 "http://$host:8765/healthz")" = '{"status": "ok"}' ] && break
        sleep 3
    done
    [ "$(curl -s -m 5 "http://$host:8765/healthz")" = '{"status": "ok"}' ] ||
        fail "/healthz at the public address: $(on "$host" 'sudo journalctl -u omnimem -n 20 --no-pager' 2>&1 | tail -n 20)"
    local status reply initialize
    status="$(curl -s -o /dev/null -w '%{http_code}' -X POST "http://$host:8765/mcp")"
    [ "$status" = 401 ] || fail "/mcp without the token answered $status"
    initialize='{"jsonrpc":"2.0","id":1,"method":"initialize","params":{"protocolVersion":"2025-06-18","capabilities":{},"clientInfo":{"name":"image-test","version":"1"}}}'
    reply="$(curl -sf -X POST "http://$host:8765/mcp" -H "Authorization: Bearer $token" \
        -H 'Content-Type: application/json' -H 'Accept: application/json, text/event-stream' \
        -d "$initialize")" || fail "MCP initialize with the token"
    printf %s "$reply" | grep -q '"serverInfo"' || fail "MCP initialize answered: $reply"

    [ "$(on "$host" omnimem --version)" = "omnimem $version" ] || fail "wrong version"
    [ "$(on "$host" "sudo cat /root/.ssh/authorized_keys /home/admin/.ssh/authorized_keys 2>/dev/null | grep -c .")" -le 2 ] ||
        fail "a key other than the launch key can sign in"
    on "$host" "sudo omnimem-info" | grep -q "http://$host:8765/mcp" || fail "omnimem-info doesn't give the public address"
    # The token must not be in anything readable without signing in.
    aws ec2 get-console-output --instance-id "${ids[0]}" --latest --query Output --output text 2>/dev/null |
        grep -q "$token" && fail "the token is in the console output"
    on "$host" "sudo journalctl -b --no-pager" | grep -q "$token" && fail "the token is in the journal"
    on "$host" "sudo journalctl -u omnimem -b --no-pager" | grep -qi 'download' &&
        fail "the model was downloaded at first start, not baked in"

    # HTTPS on port 443, on the second instance: the image lets the service
    # bind it, which is what `omnimem-https` relies on. A certificate from
    # Let's Encrypt needs a DNS name, so this one is self-signed on the
    # instance and given as two files; the listener and the port are the same.
    # One sign-in that fails on the way there shouldn't fail the image.
    for _ in $(seq 1 10); do
        on "$other" true 2>/dev/null && break
        sleep 3
    done
    on "$other" 'sudo sh -eu' <<'REMOTE' || fail "setting up HTTPS on the second instance"
install -d -o omnimem -g omnimem -m 700 /etc/omnimem/tls
openssl req -x509 -newkey ec -pkeyopt ec_paramgen_curve:prime256v1 -nodes -days 1 \
    -subj /CN=image-test -keyout /etc/omnimem/tls/key.pem -out /etc/omnimem/tls/cert.pem 2>/dev/null
chown omnimem:omnimem /etc/omnimem/tls/key.pem /etc/omnimem/tls/cert.pem
chmod 600 /etc/omnimem/tls/key.pem
sed -i '/^MCP_PORT=/d' /etc/omnimem/omnimem.env
printf 'MCP_PORT=443\nMCP_TLS_CERT=/etc/omnimem/tls/cert.pem\nMCP_TLS_KEY=/etc/omnimem/tls/key.pem\n' >>/etc/omnimem/omnimem.env
systemctl restart omnimem
REMOTE
    for _ in $(seq 1 20); do
        [ "$(curl -sk -m 5 "https://$other/healthz")" = '{"status": "ok"}' ] && break
        sleep 3
    done
    [ "$(curl -sk -m 5 "https://$other/healthz")" = '{"status": "ok"}' ] ||
        fail "HTTPS on port 443: $(on "$other" 'sudo journalctl -u omnimem -n 20 --no-pager' 2>&1 | tail -n 20)"
    status="$(curl -sk -o /dev/null -w '%{http_code}' -X POST "https://$other/mcp")"
    [ "$status" = 401 ] || fail "/mcp over HTTPS without the token answered $status"
    curl -sk -m 5 -X POST "https://$other/mcp" -H "Authorization: Bearer $second" \
        -H 'Content-Type: application/json' -H 'Accept: application/json, text/event-stream' \
        -d "$initialize" | grep -q '"serverInfo"' || fail "MCP initialize over HTTPS"
    # The helper's own part, without asking Let's Encrypt for anything: the
    # settings it writes, and that it takes them out again.
    on "$other" 'sudo sh -eu' <<'REMOTE' || fail "omnimem-https does not write the settings it should"
sed -i -e '/^MCP_TLS_/d' /etc/omnimem/omnimem.env
OMNIMEM_NO_RESTART=1 omnimem-https image-test.example.com >/dev/null
grep -qx 'MCP_ACME_DOMAIN=image-test.example.com' /etc/omnimem/omnimem.env
grep -qx 'MCP_PORT=443' /etc/omnimem/omnimem.env
OMNIMEM_NO_RESTART=1 omnimem-https --off >/dev/null
! grep -q '^MCP_ACME_DOMAIN=' /etc/omnimem/omnimem.env
grep -qx 'MCP_PORT=8765' /etc/omnimem/omnimem.env
REMOTE
    echo "The image ($ami, $arch) gives each instance its own token, serves MCP with it, and can answer HTTPS on port 443"
}

if [ "${1:-}" = --test ]; then
    test_image "${2:?usage: ami-package.sh --test AMI_ID}"
    exit 0
fi

case "${1:-$(uname -m)}" in
    x86_64 | amd64) arch=amd64 ;;
    aarch64 | arm64) arch=arm64 ;;
    *)
        echo "no image for ${1:-$(uname -m)}" >&2
        exit 1
        ;;
esac
deb="$dist/omnimem_${pkgver}_${arch}.deb"
[ -f "$deb" ] || {
    echo "no $deb: run scripts/linux-package.sh first" >&2
    exit 1
}

out="$repo/dist/aws"
mkdir -p "$out"
packer() {
    docker run --rm \
        -v "$repo/packaging:/packaging:ro" -v "$deb:/omnimem.deb:ro" -v "$out:/out" \
        -v "${AWS_SHARED_CREDENTIALS_DIR:-$HOME/.aws}:/root/.aws:ro" \
        -v omnimem-packer-plugins:/root/.config/packer \
        -e AWS_REGION -e AWS_PROFILE -e AWS_ACCESS_KEY_ID -e AWS_SECRET_ACCESS_KEY -e AWS_SESSION_TOKEN \
        hashicorp/packer:1.11 "$@"
}
packer init /packaging/aws/omnimem.pkr.hcl >/dev/null
packer build -color=false -machine-readable \
    -var "version=$version" -var "arch=$arch" -var "region=$region" \
    -var deb=/omnimem.deb -var cloud_dir=/packaging/cloud -var "subnet=$subnet" \
    /packaging/aws/omnimem.pkr.hcl | tee "$out/packer-$arch.log" |
    awk -F, '$3 == "ui" { gsub(/%!\(PACKER_COMMA\)/, ",", $5); print $5 }' | tail -n +1
ami="$(awk -F, '$3 == "artifact" && $5 == "id" { split($6, a, ":"); print a[2] }' "$out/packer-$arch.log" | tail -n 1)"
[ -n "$ami" ] || {
    echo "Packer registered no image" >&2
    exit 1
}
echo "$ami" >"$out/ami-$arch.txt"
echo "Built $ami in $region"
test_image "$ami"
