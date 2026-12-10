#!/usr/bin/env bash
# OmniMem's Google Compute Engine image, for this machine's architecture or
# the one named, from the server .deb that scripts/linux-package.sh left in
# $OMNIMEM_DIST (default dist/linux). It is scripts/ami-package.sh for
# Google, and checks the same promises:
#
#   scripts/gce-package.sh [arm64|amd64]     build it and test it
#   scripts/gce-package.sh --test IMAGE      test an image already built
#   scripts/gce-package.sh --boots IMAGE     the short check
#
# Needs Docker (Packer runs in its own container, and so does gcloud on a
# machine without one), ssh and ssh-keygen, and Google credentials: a
# service account's key file named in $GOOGLE_APPLICATION_CREDENTIALS, or a
# gcloud that is already signed in (with `gcloud auth application-default
# login` as well, for Packer). packaging/gcp/README.md lists what the
# account must be allowed to do.
#
#   GCP_PROJECT           the project the image is made in (default: gcloud's)
#   GCE_ZONE              where the build and test instances run (default
#                         europe-west4-a, which has both machine types)
#   OMNIMEM_GCE_NETWORK   a network and subnetwork for a project with no
#   OMNIMEM_GCE_SUBNET    default network
#   OMNIMEM_GCE_SOURCES   who the test's firewall rule lets in, if not this
#                         machine's public address (comma-separated ranges)
#
# An image is one resource for the whole world, so there is nothing to copy
# to other regions. It joins the family omnimem-<arch> when the version is a
# release and omnimem-dev-<arch> when it has a `-` in it, and it is private
# to the project: sharing it is a separate step. Images are kept until
# someone deletes them.
#
# The test launches one instance from the image, behind a firewall rule
# that lets this machine in to instances carrying the test's tag, and
# checks what the image promises: a token of its own made on first boot and
# printed nowhere, MCP refused without it and answered with it over SSH to
# the loopback listener, no key but the launch key and no account left from
# the build, the embedding model already there, and the enrolment watcher
# running with nothing to do. A second instance checks its token differs,
# then answers HTTPS on port 443 with a certificate made on the spot. Then
# it removes everything it made.
#
# The short check starts one instance with no key, no address of its own
# and no inbound ports, whose startup script checks its own loopback
# /healthz and refusal of MCP without a token, and reads the result from
# the serial console.
set -euo pipefail

repo="$(cd "$(dirname "$0")/.." && pwd)"
dist="${OMNIMEM_DIST:-$repo/dist/linux}"
version="$(sed -n 's/^version = "\(.*\)"$/\1/p' "$repo/Cargo.toml" | head -n 1)"
pkgver="$(printf %s "$version" | tr - \~)"
zone="${GCE_ZONE:-europe-west4-a}"
network="${OMNIMEM_GCE_NETWORK:-}"
subnet="${OMNIMEM_GCE_SUBNET:-}"
key_file="${GOOGLE_APPLICATION_CREDENTIALS:-}"
# Files gcloud is handed by name, in a folder a container can be given too.
work="$(mktemp -d)"

if command -v gcloud >/dev/null 2>&1; then
    [ -z "$key_file" ] || export CLOUDSDK_AUTH_CREDENTIAL_FILE_OVERRIDE="$key_file"
else
    # A CI runner has Docker and little else.
    gcloud() {
        local as=()
        if [ -n "$key_file" ]; then
            as=(-v "$key_file:/key.json:ro" -e CLOUDSDK_AUTH_CREDENTIAL_FILE_OVERRIDE=/key.json)
        elif [ -d "${CLOUDSDK_CONFIG:-$HOME/.config/gcloud}" ]; then
            as=(-v "${CLOUDSDK_CONFIG:-$HOME/.config/gcloud}:/root/.config/gcloud")
        fi
        docker run --rm ${as[@]+"${as[@]}"} -v "$work:$work" \
            -e CLOUDSDK_CORE_PROJECT -e CLOUDSDK_COMPUTE_ZONE -e CLOUDSDK_CORE_DISABLE_PROMPTS \
            google/cloud-sdk:513.0.0-slim gcloud "$@"
    }
fi
project="${GCP_PROJECT:-$(gcloud config get-value project 2>/dev/null || true)}"
[ -n "$project" ] || {
    echo "no project: set GCP_PROJECT" >&2
    exit 1
}
export CLOUDSDK_CORE_PROJECT="$project" CLOUDSDK_COMPUTE_ZONE="$zone" CLOUDSDK_CORE_DISABLE_PROMPTS=1

# What every exit removes: instances, a firewall rule, the work folder.
instances=() rule=""
cleanup() {
    [ "${#instances[@]}" -eq 0 ] ||
        gcloud compute instances delete "${instances[@]}" --zone "$zone" --quiet >/dev/null 2>&1 || true
    [ -z "$rule" ] || gcloud compute firewall-rules delete "$rule" --quiet >/dev/null 2>&1 || true
    rm -rf "$work" /tmp/omnimem-gce-$$-*
}
trap cleanup EXIT

# Lets this machine in to instances carrying the tag, on the ports named.
# The rule has the tag's name, and goes when the script ends.
let_in() {
    local tag="$1" ports="$2" from
    from="${OMNIMEM_GCE_SOURCES:-$(curl -sf https://checkip.amazonaws.com)/32}"
    rule="$tag"
    gcloud compute firewall-rules create "$tag" --network "${network:-default}" \
        --direction INGRESS --action ALLOW --rules "$ports" \
        --source-ranges "$from" --target-tags "$tag" \
        --description "OmniMem image build or test, removed when it ends" >/dev/null
}

# Where an instance is put, when the project has no default network.
where=()
[ -z "$network" ] || where+=(--network "$network")
[ -z "$subnet" ] || where+=(--subnet "$subnet")

describe() { gcloud compute images describe "$1" --format "value($2)"; }

# arm64 or amd64, from what Google says the image is.
arch_of() {
    case "$(describe "$1" architecture)" in
        ARM64) echo arm64 ;;
        X86_64) echo amd64 ;;
        *)
            echo "$1 is not an image in $project, or has no architecture" >&2
            return 1
            ;;
    esac
}
machine_type() {
    case "$1" in arm64) echo t2a-standard-1 ;; *) echo e2-small ;; esac
}

# The short check.
boots() {
    local image="$1" arch name
    arch="$(arch_of "$image")"
    name="omnimem-image-boots-$arch-$$"
    # The guest agent runs this as root once the network is up, and copies
    # what it prints to the serial console: a marker, never a response body
    # or a token.
    cat >"$work/probe" <<'PROBE'
#!/bin/sh
for i in $(seq 1 60); do
    if [ "$(curl -fsS -m 3 http://127.0.0.1:8765/healthz 2>/dev/null)" = '{"status": "ok"}' ] &&
       [ "$(curl -s -m 3 -o /dev/null -w "%{http_code}" -X POST http://127.0.0.1:8765/mcp)" = 401 ]; then
        echo "OmniMem loopback check passed" | tee /dev/console
        exit 0
    fi
    sleep 3
done
exit 1
PROBE
    instances+=("$name")
    gcloud compute instances create "$name" --zone "$zone" --image "$image" \
        --machine-type "$(machine_type "$arch")" --no-address \
        --no-service-account --no-scopes ${where[@]+"${where[@]}"} \
        --metadata enable-oslogin=FALSE,block-project-ssh-keys=TRUE \
        --metadata-from-file "startup-script=$work/probe" \
        --labels purpose=omnimem-image-test >/dev/null
    for _ in $(seq 1 60); do
        if gcloud compute instances get-serial-port-output "$name" --zone "$zone" 2>/dev/null |
            grep -F 'OmniMem loopback check passed' >/dev/null; then
            return 0
        fi
        sleep 5
    done
    echo "$image did not report a successful loopback check" >&2
    return 1
}

test_image() {
    local image="$1" arch type tag key me
    arch="$(arch_of "$image")"
    type="$(machine_type "$arch")"
    tag="omnimem-image-test-$arch-$$"
    key="$work/key"
    fail() {
        echo "image test failed: $*" >&2
        exit 1
    }

    # The launch key: the guest agent makes the user named before the colon
    # and lets it use sudo, as it does for anyone's key in metadata.
    ssh-keygen -q -t ed25519 -N '' -C image-test -f "$key"
    me="${OMNIMEM_GCE_SOURCES:-$(curl -sf https://checkip.amazonaws.com)}"
    let_in "$tag" tcp:22,tcp:443

    launch() {
        instances+=("$1")
        gcloud compute instances create "$1" --zone "$zone" --image "$image" \
            --machine-type "$type" --tags "$tag" --no-service-account --no-scopes ${where[@]+"${where[@]}"} \
            --metadata "enable-oslogin=FALSE,block-project-ssh-keys=TRUE,ssh-keys=tester:$(cat "$key.pub")" \
            --labels purpose=omnimem-image-test >/dev/null
    }
    # One connection to each instance, kept and shared by every command, as
    # in the AMI's test: a runner a long way from the zone drops the odd new
    # connection, and a check that failed for that would say the image was
    # at fault.
    on() {
        local host="$1" options
        shift
        options=(-i "$key" -o IdentitiesOnly=yes -o StrictHostKeyChecking=accept-new
            -o "UserKnownHostsFile=$work/known_hosts"
            -o LogLevel=ERROR -o ConnectTimeout=8 -o ServerAliveInterval=15
            -o ControlMaster=auto -o "ControlPath=/tmp/omnimem-gce-$$-%C" -o ControlPersist=300)
        for _ in 1 2 3; do
            ssh "${options[@]}" "tester@$host" true </dev/null && break
        done
        ssh "${options[@]}" "tester@$host" "$@"
    }
    address() {
        gcloud compute instances describe "$1" --zone "$zone" \
            --format 'value(networkInterfaces[0].accessConfigs[0].natIP)'
    }
    token_of() {
        local host="$1" token=""
        for _ in $(seq 1 60); do
            token="$(on "$host" "sudo -u omnimem sed -n 's/^MCP_AUTH_TOKEN=//p' /etc/omnimem/omnimem.env" 2>/dev/null)" && [ -n "$token" ] && break
            sleep 5
        done
        printf %s "$token"
    }

    launch "$tag-a"
    launch "$tag-b"
    local host other token second
    host="$(address "$tag-a")"
    other="$(address "$tag-b")"
    [ -n "$host" ] && [ -n "$other" ] || fail "an instance has no public address to sign in at"
    token="$(token_of "$host")"
    # Nearly always that this machine couldn't sign in at all, so say what
    # signing in said, and from where.
    [[ "$token" =~ ^[0-9a-f]{64}$ ]] ||
        fail "no token was made on first boot (signing in to $host, let in from $me, said: $(on "$host" true 2>&1 | tail -n 1); ssh is $(command -v ssh || echo missing))"
    second="$(token_of "$other")"
    [[ "$second" =~ ^[0-9a-f]{64}$ ]] || fail "the second instance made no token"
    [ "$token" != "$second" ] || fail "two instances have the same token"

    for _ in $(seq 1 40); do
        [ "$(on "$host" curl -s -m 5 http://127.0.0.1:8765/healthz)" = '{"status": "ok"}' ] && break
        sleep 3
    done
    [ "$(on "$host" curl -s -m 5 http://127.0.0.1:8765/healthz)" = '{"status": "ok"}' ] ||
        fail "/healthz on loopback"
    local status reply initialize
    status="$(on "$host" "curl -s -o /dev/null -w '%{http_code}' -X POST http://127.0.0.1:8765/mcp")"
    [ "$status" = 401 ] || fail "/mcp without the token answered $status"
    initialize='{"jsonrpc":"2.0","id":1,"method":"initialize","params":{"protocolVersion":"2025-06-18","capabilities":{},"clientInfo":{"name":"image-test","version":"1"}}}'
    reply="$(on "$host" "sudo -u omnimem sh -s" <<'REMOTE'
token=$(sed -n 's/^MCP_AUTH_TOKEN=//p' /etc/omnimem/omnimem.env)
printf 'Authorization: Bearer %s\n' "$token" | curl -sf http://127.0.0.1:8765/mcp -H @- \
    -H 'Content-Type: application/json' -H 'Accept: application/json, text/event-stream' \
    -d '{"jsonrpc":"2.0","id":1,"method":"initialize","params":{"protocolVersion":"2025-06-18","capabilities":{},"clientInfo":{"name":"image-test","version":"1"}}}'
REMOTE
    )" || fail "MCP initialize over SSH"
    # Searched in a variable, here and below: `grep -q` on a pipe stops at
    # its first match, and under pipefail a search that found what it was
    # after can then count as failed.
    case "$reply" in *'"serverInfo"'*) ;; *) fail "MCP initialize answered: $reply" ;; esac

    [ "$(on "$host" omnimem --version)" = "omnimem $version" ] || fail "wrong version"
    # One key, the launch key, and nobody from the build.
    local keys
    keys="$(on "$host" "sudo sh -c 'cat /root/.ssh/authorized_keys /home/*/.ssh/authorized_keys 2>/dev/null'" | grep -c '^[a-z]' || true)"
    [ "$keys" = 1 ] || fail "$keys keys can sign in, where only the launch key should"
    [ -z "$(on "$host" "getent passwd packer || true")" ] || fail "the image still has the build's packer user"
    local info
    info="$(on "$host" "sudo omnimem-info")" || fail "omnimem-info could not be run"
    case "$info" in
        *"ExitOnForwardFailure=yes -N -L 127.0.0.1:8765:127.0.0.1:8765"*"http://127.0.0.1:8765/mcp"*) ;;
        *) fail "omnimem-info doesn't give the SSH tunnel and loopback endpoint" ;;
    esac
    # Enrolling from a launch code: the file is watched, and with no code
    # the unit ran at this start and ended well, having sent nothing.
    [ "$(on "$host" "systemctl is-active omnimem-enrol.path")" = active ] ||
        fail "nothing is watching for an enrolment code"
    [ "$(on "$host" "systemctl show -p Result --value omnimem-enrol.service")" = success ] ||
        fail "omnimem-enrol.service did not end well on an instance with no code"
    [ "$(on "$host" "sudo -u omnimem omnimem cloud status")" = "Not enrolled. Nothing is sent to OmniMem Cloud." ] ||
        fail "an instance launched without a code is enrolled"
    # The token must not be in anything readable without signing in.
    local console journal
    console="$(gcloud compute instances get-serial-port-output "$tag-a" --zone "$zone" 2>/dev/null || true)"
    case "$console" in *"$token"*) fail "the token is in the serial console output" ;; esac
    journal="$(on "$host" "sudo journalctl -b --no-pager")"
    case "$journal" in *"$token"*) fail "the token is in the journal" ;; esac
    journal="$(on "$host" "sudo journalctl -u omnimem -b --no-pager")"
    case "$journal" in *[Dd]ownload*) fail "the model was downloaded at first start, not baked in" ;; esac

    # HTTPS on port 443, on the second instance: the image lets the service
    # bind it, which is what `omnimem-https` relies on. A certificate from
    # Let's Encrypt needs a DNS name, so this one is self-signed on the
    # instance and given as two files; the listener and the port are the
    # same. The instance's own address is an allowed Host only because
    # instance-setup asked Google's metadata server for it.
    for _ in $(seq 1 10); do
        on "$other" true 2>/dev/null && break
        sleep 3
    done
    on "$other" 'sudo sh -eu' <<'REMOTE' || fail "setting up HTTPS on the second instance"
install -d -o root -g omnimem -m 0750 /etc/omnimem/image-test-tls
cd /etc/omnimem/image-test-tls
openssl req -x509 -newkey ec -pkeyopt ec_paramgen_curve:prime256v1 -nodes -days 1 \
    -subj /CN=image-test -addext subjectAltName=DNS:image-test -keyout key.pem -out cert.pem 2>/dev/null
chgrp omnimem key.pem
chmod 0640 key.pem
runuser -u omnimem -- sh /usr/lib/omnimem/cloud/write-settings /var/lib/omnimem/settings/omnimem.env \
    MCP_PORT=443 MCP_HOST=0.0.0.0 MCP_ALLOWED_HOSTS=image-test \
    MCP_TLS_CERT=/etc/omnimem/image-test-tls/cert.pem MCP_TLS_KEY=/etc/omnimem/image-test-tls/key.pem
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
    on "$other" "sudo cat /etc/omnimem/image-test-tls/cert.pem" >"$work/cert.pem"
    reply="$(curl -sf --cacert "$work/cert.pem" --connect-to "image-test:443:$other:443" \
        -m 5 -X POST "https://image-test/mcp" -H "Authorization: Bearer $second" \
        -H 'Content-Type: application/json' -H 'Accept: application/json, text/event-stream' \
        -d "$initialize")" || fail "MCP initialize over HTTPS"
    case "$reply" in *'"serverInfo"'*) ;; *) fail "MCP initialize over HTTPS answered: $reply" ;; esac
    # The helper's own part, without asking Let's Encrypt for anything: the
    # settings it writes, and that it takes them out again.
    # Traced, so a failure says which line it was. Nothing here touches the token.
    local said
    said="$(on "$other" 'sudo sh -eux' 2>&1 <<'REMOTE'

runuser -u omnimem -- sh /usr/lib/omnimem/cloud/write-settings /var/lib/omnimem/settings/omnimem.env MCP_TLS_CERT= MCP_TLS_KEY=
OMNIMEM_NO_RESTART=1 omnimem-https image-test.example.com >/dev/null
grep -qx 'MCP_ACME_DOMAIN=image-test.example.com' /etc/omnimem/omnimem.env
grep -qx 'MCP_PORT=443' /etc/omnimem/omnimem.env
OMNIMEM_NO_RESTART=1 omnimem-https --off >/dev/null
! grep -q '^MCP_ACME_DOMAIN=' /etc/omnimem/omnimem.env
grep -qx 'MCP_PORT=8765' /etc/omnimem/omnimem.env
REMOTE
    )" || fail "omnimem-https does not write the settings it should: $(printf %s "$said" | tail -n 4 | tr '\n' ' ')"
    echo "The image ($image, $arch) gives each instance its own token, serves MCP with it, and can answer HTTPS on port 443"
}

case "${1:-}" in
    --test)
        test_image "${2:?usage: gce-package.sh --test IMAGE}"
        exit 0
        ;;
    --boots)
        boots "${2:?usage: gce-package.sh --boots IMAGE}"
        echo "$2 starts in $zone, answers /healthz and refuses MCP without its token"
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
# `--image-family omnimem-<arch>` is the newest release, so a build that
# isn't one stays out of it, as only a release moves Docker's `latest`.
case "$version" in
    *-*) family="omnimem-dev-$arch" ;;
    *) family="omnimem-$arch" ;;
esac

out="$repo/dist/gcp"
mkdir -p "$out"
packer() {
    local as=()
    if [ -n "$key_file" ]; then
        as=(-v "$key_file:/key.json:ro" -e GOOGLE_APPLICATION_CREDENTIALS=/key.json)
    else
        as=(-v "${CLOUDSDK_CONFIG:-$HOME/.config/gcloud}:/root/.config/gcloud:ro")
    fi
    docker run --rm ${as[@]+"${as[@]}"} \
        -v "$repo/packaging:/packaging:ro" -v "$deb:/omnimem.deb:ro" -v "$out:/out" \
        -v omnimem-packer-plugins:/root/.config/packer \
        hashicorp/packer:1.11 "$@"
}
build_tag="omnimem-image-build-$arch-$$"
let_in "$build_tag" tcp:22
packer init /packaging/gcp/omnimem.pkr.hcl >/dev/null
packer build -color=false -machine-readable \
    -var "version=$version" -var "arch=$arch" -var "project=$project" -var "zone=$zone" \
    -var "family=$family" -var "tag=$build_tag" -var deb=/omnimem.deb \
    -var "network=$network" -var "subnetwork=$subnet" \
    /packaging/gcp/omnimem.pkr.hcl | tee "$out/packer-$arch.log" |
    awk -F, '$3 == "ui" { gsub(/%!\(PACKER_COMMA\)/, ",", $5); print $5 }' | tail -n +1
gcloud compute firewall-rules delete "$rule" --quiet >/dev/null 2>&1 || true
rule=""
image="$(awk -F, '$3 == "artifact" && $5 == "id" { print $6 }' "$out/packer-$arch.log" | tail -n 1)"
[ -n "$image" ] || {
    echo "Packer made no image" >&2
    exit 1
}
[ "$(arch_of "$image")" = "$arch" ] || {
    echo "$image is not an $arch image" >&2
    exit 1
}
echo "$image" >"$out/image-$arch.txt"
# What a release's notes need: where it is and how to name it.
echo "$project $image $family $(describe "$image" 'guestOsFeatures[].type')" >"$out/images-$arch.txt"
echo "Built $image in $project, in the family $family"
test_image "$image"
