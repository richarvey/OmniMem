#!/usr/bin/env bash
# OmniMem's Amazon Machine Image, for this machine's architecture or the one
# named, from the server .deb that scripts/linux-package.sh left in
# $OMNIMEM_DIST (default dist/linux):
#
#   scripts/ami-package.sh [arm64|amd64]     build it and test it
#   scripts/ami-package.sh --test AMI_ID     test an image already built
#   scripts/ami-package.sh --copy AMI_ID     copy it to every other region
#   scripts/ami-package.sh --boots AMI_ID    the short check, in $AWS_REGION
#
# Needs Docker (Packer runs in its own container, and so does the AWS CLI on
# a machine without one) and AWS credentials in the environment or ~/.aws,
# for an account that may run instances and register images in $AWS_REGION
# (default: the profile's region). An account with no default VPC there names
# a public subnet in $OMNIMEM_AMI_SUBNET. The image is private to that
# account; publishing it to AWS Marketplace is a separate step.
#
# The test launches one instance from the image, behind a security group
# that lets in this machine's address and the group's own VPC, and checks what the image
# promises: a token of its own made on first boot and printed nowhere, MCP
# refused without it and answered with it at the instance's public address,
# no key but the launch key, and the embedding model already there. A second
# instance checks its token differs, then answers HTTPS on port 443 with a
# certificate made on the spot. Then it removes everything it made.
#
# An image exists in one region only, so --copy takes the one built in
# $AWS_REGION to every region the account has switched on, or to those named
# in $OMNIMEM_AMI_REGIONS (never me-south-1), under the same name, and leaves the list in
# dist/aws/images-<arch>.txt, a region and its image a line. A region that
# already has an image of that name is not copied to again. A copy is the
# same disk, so each one gets the short check and not the whole test: one
# instance, with no key to sign in with, has to start, answer /healthz at
# its public address (which it only does once first boot has made a token)
# and refuse MCP without it. A region with no default VPC is checked only if
# $OMNIMEM_AMI_SUBNETS names a public subnet for it, as region=subnet pairs
# with spaces between; otherwise the copy is made and the list says it was
# not started there. A region whose EC2 API doesn't answer at all is listed as
# not reached, without failing the run.
set -euo pipefail

repo="$(cd "$(dirname "$0")/.." && pwd)"
dist="${OMNIMEM_DIST:-$repo/dist/linux}"
version="$(sed -n 's/^version = "\(.*\)"$/\1/p' "$repo/Cargo.toml" | head -n 1)"
pkgver="$(printf %s "$version" | tr - \~)"
region="${AWS_REGION:-$(command -v aws >/dev/null 2>&1 && aws configure get region || true)}"
export AWS_REGION="$region" AWS_DEFAULT_REGION="$region" AWS_PAGER=""
subnet="${OMNIMEM_AMI_SUBNET:-}"

if ! command -v aws >/dev/null 2>&1; then
    # A CI runner has Docker and little else.
    aws() {
        local home=()
        [ ! -d "${AWS_SHARED_CREDENTIALS_DIR:-$HOME/.aws}" ] ||
            home=(-v "${AWS_SHARED_CREDENTIALS_DIR:-$HOME/.aws}:/root/.aws:ro")
        docker run --rm "${home[@]}" \
            -e AWS_REGION -e AWS_DEFAULT_REGION -e AWS_PROFILE -e AWS_PAGER \
            -e AWS_ACCESS_KEY_ID -e AWS_SECRET_ACCESS_KEY -e AWS_SESSION_TOKEN \
            amazon/aws-cli:2.17.0 "$@"
    }
    [ -n "$region" ] || region="$(aws configure get region)"
    export AWS_REGION="$region" AWS_DEFAULT_REGION="$region"
fi

# Lets this machine in to a test's security group on the ports named: from
# its public address, and from inside the group's own VPC. A CI runner that
# lives in that VPC is given an instance's private address when it looks up
# the public name, and arrives from a private one (through NAT64, if it has
# IPv6 only), which a rule for the public address alone turns away.
let_in() {
    local group="$1" vpc range port
    shift
    vpc="$(aws ec2 describe-security-groups --group-ids "$group" --query 'SecurityGroups[0].VpcId' --output text)"
    for range in "$(curl -sf https://checkip.amazonaws.com)/32" \
        $(aws ec2 describe-vpcs --vpc-ids "$vpc" --query 'Vpcs[0].CidrBlockAssociationSet[].CidrBlock' --output text); do
        for port in "$@"; do
            aws ec2 authorize-security-group-ingress --group-id "$group" --protocol tcp \
                --port "$port" --cidr "$range" >/dev/null
        done
    done
}

instance_type() {
    case "$(aws ec2 describe-images --image-ids "$1" --query 'Images[0].Architecture' --output text)" in
        arm64) echo t4g.small ;;
        *) echo t3.small ;;
    esac
}

# The short check, in $AWS_REGION. Exit status 3 says the region has nowhere
# to start an instance, which is not the image's fault.
boots() (
    ami="$1" id="" sg=""
    here="$AWS_REGION"
    tag="omnimem-ami-boots-$$-$here"
    net=""
    for pair in ${OMNIMEM_AMI_SUBNETS:-}; do
        [ "${pair%%=*}" != "$here" ] || net="${pair#*=}"
    done
    [ -n "$net" ] || [ "$here" != "$region" ] || net="$subnet"
    vpc="$(aws ec2 describe-vpcs --filters Name=is-default,Values=true --query 'Vpcs[0].VpcId' --output text)"
    if [ -n "$net" ]; then
        vpc="$(aws ec2 describe-subnets --subnet-ids "$net" --query 'Subnets[0].VpcId' --output text)"
    elif [ "$vpc" = None ] || [ -z "$vpc" ]; then
        echo "no default VPC in $here, and no subnet for it in OMNIMEM_AMI_SUBNETS" >&2
        exit 3
    else
        # Any of the default VPC's subnets that has this instance type.
        type="$(instance_type "$ami")"
        zones="$(aws ec2 describe-instance-type-offerings --location-type availability-zone \
            --filters "Name=instance-type,Values=$type" --query 'InstanceTypeOfferings[].Location' --output text | tr '\t' ',')"
        net="$(aws ec2 describe-subnets --filters "Name=vpc-id,Values=$vpc" "Name=availability-zone,Values=$zones" \
            Name=default-for-az,Values=true --query 'Subnets[0].SubnetId' --output text)"
        [ "$net" != None ] && [ -n "$net" ] || {
            echo "no default subnet in $here has a $type" >&2
            exit 3
        }
    fi
    cleanup() {
        [ -z "$id" ] || {
            aws ec2 terminate-instances --instance-ids "$id" >/dev/null 2>&1 || true
            aws ec2 wait instance-terminated --instance-ids "$id" 2>/dev/null || true
        }
        [ -z "$sg" ] || aws ec2 delete-security-group --group-id "$sg" >/dev/null 2>&1 || true
    }
    trap cleanup EXIT
    sg="$(aws ec2 create-security-group --group-name "$tag" --vpc-id "$vpc" \
        --description "OmniMem image check, removed when it ends" --query GroupId --output text)"
    let_in "$sg" 8765
    id="$(aws ec2 run-instances --image-id "$ami" --instance-type "$(instance_type "$ami")" \
        --network-interfaces "DeviceIndex=0,SubnetId=$net,AssociatePublicIpAddress=true,Groups=$sg" \
        --tag-specifications "ResourceType=instance,Tags=[{Key=Name,Value=$tag}]" \
        --query 'Instances[0].InstanceId' --output text)"
    aws ec2 wait instance-running --instance-ids "$id"
    # The public name, or the address in a VPC that gives no names: a
    # machine with IPv6 only reaches a name through DNS64, never an address.
    host="$(aws ec2 describe-instances --instance-ids "$id" --output text \
        --query 'Reservations[0].Instances[0].[PublicDnsName,PublicIpAddress]' |
        tr '\t' '\n' | grep -v -e '^$' -e '^None$' | head -n 1)"
    for _ in $(seq 1 60); do
        [ "$(curl -s -m 5 "http://$host:8765/healthz")" = '{"status": "ok"}' ] && break
        sleep 5
    done
    [ "$(curl -s -m 5 "http://$host:8765/healthz")" = '{"status": "ok"}' ] || {
        echo "$ami in $here started and never answered /healthz" >&2
        exit 1
    }
    status="$(curl -s -o /dev/null -w '%{http_code}' -m 5 -X POST "http://$host:8765/mcp")"
    [ "$status" = 401 ] || {
        echo "$ami in $here answered /mcp without a token with $status" >&2
        exit 1
    }
)

copy_image() {
    local source="$1" name arch description regions out copies=() checks
    read -r arch name < <(aws ec2 describe-images --image-ids "$source" \
        --query 'Images[0].[Architecture,Name]' --output text)
    description="$(aws ec2 describe-images --image-ids "$source" --query 'Images[0].Description' --output text)"
    [ -n "$name" ] && [ "$name" != None ] || {
        echo "no image $source in $region" >&2
        exit 1
    }
    case "$arch" in x86_64) arch=amd64 ;; esac
    regions="${OMNIMEM_AMI_REGIONS:-$(aws ec2 describe-regions --query 'Regions[].RegionName' --output text)}"
    # Left out on purpose (Ric, 27 November 2026): its EC2 API doesn't answer.
    regions="$(printf '%s\n' $regions | grep -vx 'me-south-1' || true)"
    out="$repo/dist/aws"
    checks="$(mktemp -d)"
    mkdir -p "$out"

    local to copy
    for to in $(printf '%s\n' $regions | sort); do
        [ "$to" != "$region" ] || continue
        # A name is one image in a region, so a second run copies nothing twice.
        # A region whose API doesn't answer is its trouble, not the image's:
        # it is listed as not reached, and a later run fills it in.
        copy="$(aws ec2 describe-images --region "$to" --owners self --filters "Name=name,Values=$name" \
            --cli-connect-timeout 10 --query 'Images[0].ImageId' --output text 2>"$checks/$to.said")" || {
            if grep -Eiq 'timed? ?out|could not connect|connection' "$checks/$to.said"; then
                echo "$to: EC2 there did not answer" >&2
                echo "not reached: EC2 in $to did not answer" >"$checks/$to"
                copies+=("$to:none")
            else
                cat "$checks/$to.said" >&2
                echo "FAILED: its images could not be listed" >"$checks/$to"
                copies+=("$to:failed")
            fi
            continue
        }
        if [ -z "$copy" ] || [ "$copy" = None ]; then
            copy="$(aws ec2 copy-image --region "$to" --source-region "$region" --source-image-id "$source" \
                --name "$name" --description "$description" --copy-image-tags \
                --query ImageId --output text)" || {
                echo "$to: the copy could not be started" >&2
                copies+=("$to:failed")
                continue
            }
        fi
        copies+=("$to:$copy")
    done

    # Every region copies at once, and each is checked as soon as it is ready.
    local pair
    for pair in "${copies[@]}"; do
        to="${pair%%:*}" copy="${pair#*:}"
        case "$copy" in failed | none) continue ;; esac
        (
            export AWS_REGION="$to" AWS_DEFAULT_REGION="$to"
            # The waiter gives up after ten minutes; a copy across the world can take longer.
            for _ in 1 2 3 4; do
                aws ec2 wait image-available --image-ids "$copy" 2>/dev/null && break
            done
            [ "$(aws ec2 describe-images --image-ids "$copy" --query 'Images[0].State' --output text)" = available ] || {
                echo "the copy never became available" >"$checks/$to"
                exit 0
            }
            set +e
            said="$(boots "$copy" 2>&1)"
            case $? in
                0) echo ok >"$checks/$to" ;;
                3) echo "not started: ${said##*$'\n'}" >"$checks/$to" ;;
                *) echo "FAILED: ${said##*$'\n'}" >"$checks/$to" ;;
            esac
        ) &
    done
    wait

    local failed=0 said
    {
        echo "$region $source built"
        for pair in "${copies[@]}"; do
            to="${pair%%:*}" copy="${pair#*:}"
            said="$(cat "$checks/$to" 2>/dev/null || echo "FAILED: the copy could not be started")"
            echo "$to $copy $said"
        done
    } | tee "$out/images-$arch.txt"
    rm -rf "$checks"
    ! grep -q FAILED "$out/images-$arch.txt" || failed=1
    echo "$name is in $(grep -c ' ami-' "$out/images-$arch.txt") regions: $out/images-$arch.txt"
    return "$failed"
}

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
        rm -rf "$test_work" /tmp/omnimem-ami-$$-*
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
    let_in "$sg" 22 443 8765

    launch() {
        aws ec2 run-instances --image-id "$ami" --instance-type "$type" --key-name "$tag" \
            "${net[@]}" \
            --tag-specifications "ResourceType=instance,Tags=[{Key=Name,Value=$tag}]" \
            --query 'Instances[0].InstanceId' --output text
    }
    # Signs in once sshd is up, as Debian's `admin`.
    # One connection to each instance, kept and shared by every command: a
    # runner a long way from the region drops the odd new connection, and a
    # check that failed for that would say the image was at fault. The first
    # command to a host makes it, trying three times; what a command is given
    # on its input is only read once the connection is there.
    on() {
        local host="$1" options
        shift
        options=(-i "$key" -o StrictHostKeyChecking=no -o UserKnownHostsFile=/dev/null
            -o LogLevel=ERROR -o ConnectTimeout=8 -o ServerAliveInterval=15
            -o ControlMaster=auto -o "ControlPath=/tmp/omnimem-ami-$$-%C" -o ControlPersist=300)
        for _ in 1 2 3; do
            ssh "${options[@]}" "admin@$host" true </dev/null && break
        done
        ssh "${options[@]}" "admin@$host" "$@"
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
    # Nearly always that this machine couldn't sign in at all, so say what
    # signing in said, and from where.
    [[ "$token" =~ ^[0-9a-f]{64}$ ]] ||
        fail "no token was made on first boot (signing in to $host, let in from $me, said: $(on "$host" true 2>&1 | tail -n 1); ssh is $(command -v ssh || echo missing))"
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
    # Read to the end and searched afterwards, here and below: `grep -q` stops
    # at its first match, the other end of the pipe dies of it, and under
    # pipefail a search that found what it was after then counts as failed.
    local info
    info="$(on "$host" "sudo omnimem-info")" || fail "omnimem-info could not be run"
    case "$info" in
        *"http://$host:8765/mcp"*) ;;
        *) fail "omnimem-info doesn't give the public address, http://$host:8765/mcp: $(printf %s "$info" | grep -v "$token" | grep -i 'http' | head -n 3)" ;;
    esac
    # The token must not be in anything readable without signing in.
    aws ec2 get-console-output --instance-id "${ids[0]}" --latest --query Output --output text 2>/dev/null |
        grep "$token" >/dev/null && fail "the token is in the console output"
    on "$host" "sudo journalctl -b --no-pager" | grep "$token" >/dev/null && fail "the token is in the journal"
    on "$host" "sudo journalctl -u omnimem -b --no-pager" | grep -i 'download' >/dev/null &&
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
        -d "$initialize" | grep '"serverInfo"' >/dev/null || fail "MCP initialize over HTTPS"
    # The helper's own part, without asking Let's Encrypt for anything: the
    # settings it writes, and that it takes them out again.
    # Traced, so a failure says which line it was. Nothing here touches the token.
    local said
    said="$(on "$other" 'sudo sh -eux' 2>&1 <<'REMOTE'

sed -i -e '/^MCP_TLS_/d' /etc/omnimem/omnimem.env
OMNIMEM_NO_RESTART=1 omnimem-https image-test.example.com >/dev/null
grep -qx 'MCP_ACME_DOMAIN=image-test.example.com' /etc/omnimem/omnimem.env
grep -qx 'MCP_PORT=443' /etc/omnimem/omnimem.env
OMNIMEM_NO_RESTART=1 omnimem-https --off >/dev/null
! grep -q '^MCP_ACME_DOMAIN=' /etc/omnimem/omnimem.env
grep -qx 'MCP_PORT=8765' /etc/omnimem/omnimem.env
REMOTE
    )" || fail "omnimem-https does not write the settings it should: $(printf %s "$said" | tail -n 4 | tr '\n' ' ')"
    echo "The image ($ami, $arch) gives each instance its own token, serves MCP with it, and can answer HTTPS on port 443"
}

case "${1:-}" in
    --test)
        test_image "${2:?usage: ami-package.sh --test AMI_ID}"
        exit 0
        ;;
    --copy)
        copy_image "${2:?usage: ami-package.sh --copy AMI_ID}"
        exit
        ;;
    --boots)
        boots "${2:?usage: ami-package.sh --boots AMI_ID}"
        echo "$2 starts in $region, answers /healthz and refuses MCP without its token"
        exit 0
        ;;
esac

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
