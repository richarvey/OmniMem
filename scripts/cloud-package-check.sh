#!/usr/bin/env bash
# Offline checks for onboarding, restart-time host lists, enrolment from a
# launch code and regional results.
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

# On Google the same start asks Google's metadata server, with its header.
cat >"$work/bin/curl" <<'STUB'
#!/bin/sh
case "$*" in
    *latest/api/token*) echo fixture ;;
    *public-hostname*) printf metadata.example ;;
    *computeMetadata*)
        case "$*" in *'Metadata-Flavor: Google'*) ;; *) exit 22 ;; esac
        case "$*" in
            *instance/hostname) printf vm.c.project.internal ;;
            *access-configs/0/external-ip) printf 203.0.113.9 ;;
            *attributes/omnimem-enrol-code)
                [ ! -e "$STUB/metadata-down" ] || exit 7
                [ -s "$STUB/metadata-code" ] || exit 22
                cat "$STUB/metadata-code"
                ;;
            *) exit 22 ;;
        esac
        ;;
esac
STUB
export STUB="$work/stub"
mkdir "$STUB"
test "$(OMNIMEM_GCE_METADATA=http://metadata.test "$cloud/instance-setup" printenv MCP_ALLOWED_HOSTS)" = \
    new.example,metadata.example,vm.c.project.internal,203.0.113.9

# Enrolling from a launch code: packaging/cloud/enrol against an omnimem that
# answers as $STUB/says tells it to, and counts how often it was asked.
cat >"$work/bin/omnimem" <<'STUB'
#!/bin/sh
[ "$1 $2 $3" = "cloud enrol --" ] || { echo OmniMem; exit 0; }
echo call >>"$STUB/calls"
printf '%s\n' "$4" >"$STUB/code-given"
says="$(cat "$STUB/says")"
case "$says" in
    down-*)
        left="${says#down-}"
        if [ "$left" -gt 0 ]; then
            echo "down-$((left - 1))" >"$STUB/says"
            echo "Error: could not reach https://cloud.example" >&2
            exit 1
        fi
        says=ok
        ;;
esac
case "$says" in
    ok)
        mkdir -p "$STUB/data/cloud"
        echo '{"instance_id": "inst_1"}' >"$STUB/data/cloud/instance.json"
        echo "Enrolled with https://cloud.example as inst_1."
        ;;
    refused)
        # A message that repeats the code must not reach the journal.
        echo "Error: OmniMem Cloud said: that code isn't valid: it may have been used, or have run out ($4)" >&2
        exit 1
        ;;
    busy) echo "Error: OmniMem Cloud said: too many attempts from this address: try again in a minute" >&2; exit 1 ;;
    *) echo "Error: /nowhere belongs to nobody" >&2; exit 1 ;;
esac
STUB
echo "OMNIMEM_DB=$STUB/data/omnimem.db" >>"$OMNIMEM_ENV_FILE"
export OMNIMEM_ENROL_FILE="$work/enrol.env" OMNIMEM_ENROL_ANSWERED="$work/enrol.answered"
export OMNIMEM_ENROL_TRIES=3 OMNIMEM_ENROL_PAUSE=0
unset OMNIMEM_GCE_METADATA
code=7KQM-2XWP-9HRT
calls() { cat "$STUB/calls" 2>/dev/null | wc -l | tr -d ' '; }
# Starts again as an instance that has never enrolled, with $1 as omnimem's answer.
fresh() {
    rm -rf "$STUB/data" "$STUB/calls" "$STUB/code-given" "$STUB/metadata-code" "$STUB/metadata-down" \
        "$OMNIMEM_ENROL_FILE" "$OMNIMEM_ENROL_ANSWERED"
    mkdir -p "$STUB/data"
    echo "$1" >"$STUB/says"
}
# Runs it, and fails if it ended badly or said the code.
enrol() {
    "$cloud/enrol" >"$work/said" 2>&1 || {
        echo "enrol ended badly: $(cat "$work/said")" >&2
        exit 1
    }
    if grep -q "$code" "$work/said"; then
        echo "enrol printed the code" >&2
        exit 1
    fi
}
launch_code() { (umask 077 && printf '%s\n' "$@" >"$OMNIMEM_ENROL_FILE"); }

# No code: nothing is run and nothing is said.
fresh ok
enrol
test "$(calls)" = 0
test ! -s "$work/said"

# A code in the file: enrolled as the dashboard gave it, and the file goes.
fresh ok
launch_code "OMNIMEM_ENROL_CODE=$code"
enrol
test "$(cat "$STUB/code-given")" = "$code"
test -s "$STUB/data/cloud/instance.json"
test ! -e "$OMNIMEM_ENROL_FILE"
grep -q '^Enrolled with https://cloud.example as inst_1\.$' "$work/said"
# Every later start does nothing.
enrol
test "$(calls)" = 1
test ! -s "$work/said"
# A code that turns up on an enrolled instance is taken out unused, and
# whatever else the file holds stays, still root's alone.
launch_code '# from the launch' "export OMNIMEM_ENROL_CODE = \"$code\"" 'OTHER=kept'
enrol
test "$(calls)" = 1
test "$(cat "$OMNIMEM_ENROL_FILE")" = "# from the launch
OTHER=kept"
test "$(stat -c %a "$OMNIMEM_ENROL_FILE")" = 600

# The quoted and exported spellings are read as the settings file's are.
fresh ok
launch_code "export OMNIMEM_ENROL_CODE=\"$code\" # single use"
enrol
test "$(cat "$STUB/code-given")" = "$code"

# Refused: the reason is logged without the code, the code is dropped, the
# run still ends well and nothing is sent again.
fresh refused
launch_code "OMNIMEM_ENROL_CODE=$code"
enrol
grep -q "that code isn't valid" "$work/said"
grep -q 'refused the enrolment code' "$work/said"
test ! -e "$OMNIMEM_ENROL_FILE"
enrol
test "$(calls)" = 1

# The network not being up yet is tried again, as is being told to wait.
fresh down-2
launch_code "OMNIMEM_ENROL_CODE=$code"
enrol
test "$(calls)" = 3
test -s "$STUB/data/cloud/instance.json"
test ! -e "$OMNIMEM_ENROL_FILE"
# Only so often; then the code is kept for the next start.
for says in down-9 busy; do
    fresh "$says"
    launch_code "OMNIMEM_ENROL_CODE=$code"
    enrol
    test "$(calls)" = 3
    grep -q 'Not enrolled after 3 tries' "$work/said"
    grep -qx "OMNIMEM_ENROL_CODE=$code" "$OMNIMEM_ENROL_FILE"
done
# omnimem failing for a reason of its own keeps the code too, without retrying.
fresh broken
launch_code "OMNIMEM_ENROL_CODE=$code"
enrol
test "$(calls)" = 1
grep -q 'belongs to nobody' "$work/said"
grep -qx "OMNIMEM_ENROL_CODE=$code" "$OMNIMEM_ENROL_FILE"

# Something that isn't a code is never handed to omnimem as an argument.
for bad in '--label=x' 'a b' '$(id)' 'x'; do
    fresh ok
    launch_code "OMNIMEM_ENROL_CODE='$bad'"
    enrol
    test "$(calls)" = 0
    test ! -e "$OMNIMEM_ENROL_FILE"
    grep -q 'is not an enrolment code' "$work/said"
done

# Google: the code is the instance's omnimem-enrol-code metadata attribute.
export OMNIMEM_GCE_METADATA=http://metadata.test
fresh ok
enrol
test "$(calls)" = 0
printf '%s\n' "$code" >"$STUB/metadata-code"
enrol
test "$(cat "$STUB/code-given")" = "$code"
test -s "$STUB/data/cloud/instance.json"
# The attribute can't be taken away from here, so the code is remembered by
# its hash and not sent again, even after `omnimem cloud leave`.
if grep -q "$code" "$OMNIMEM_ENROL_ANSWERED"; then exit 1; fi
rm -rf "$STUB/data/cloud"
enrol
test "$(calls)" = 1
# A refused one is remembered the same way.
fresh refused
printf '%s\n' "$code" >"$STUB/metadata-code"
enrol
enrol
test "$(calls)" = 1
# The file comes first.
fresh ok
printf 'AAAA-BBBB-CCCC\n' >"$STUB/metadata-code"
launch_code "OMNIMEM_ENROL_CODE=$code"
enrol
test "$(cat "$STUB/code-given")" = "$code"
# A metadata server that doesn't answer is waited for, then left.
fresh ok
touch "$STUB/metadata-down"
enrol
test "$(calls)" = 0
grep -q 'could not reach the metadata server' "$work/said"
unset OMNIMEM_GCE_METADATA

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

# The Google image's short check, with a gcloud that knows just what it is
# asked: one instance of the image's own architecture, with no address and
# no service account, judged by its serial console and deleted afterwards.
cp "$repo/scripts/gce-package.sh" "$work/scripts/"
cat >"$work/bin/gcloud" <<'STUB'
#!/bin/sh
echo "$*" >>"$STUB/gcloud"
case "$*" in
    'compute images describe image-arm --format value(architecture)') echo ARM64 ;;
    'compute images describe image-x86 --format value(architecture)') echo X86_64 ;;
    'compute instances create '*) ;;
    'compute instances get-serial-port-output '*) echo 'startup-script: OmniMem loopback check passed' ;;
    'compute instances delete '*) ;;
    *) echo "unexpected fixture request: $*" >&2; exit 1 ;;
esac
STUB
chmod +x "$work/bin/gcloud"
unset GOOGLE_APPLICATION_CREDENTIALS OMNIMEM_GCE_NETWORK OMNIMEM_GCE_SUBNET GCE_ZONE
GCP_PROJECT=fixture bash "$work/scripts/gce-package.sh" --boots image-arm >"$work/result" 2>&1
grep -q '^image-arm starts in europe-west4-a' "$work/result"
grep 'instances create' "$STUB/gcloud" >"$work/created"
grep -Fq -- '--machine-type t2a-standard-1 --no-address --no-service-account --no-scopes' "$work/created"
grep -q 'instances delete omnimem-image-boots-arm64-' "$STUB/gcloud"
rm "$STUB/gcloud"
OMNIMEM_GCE_NETWORK=own OMNIMEM_GCE_SUBNET=own-west GCP_PROJECT=fixture \
    bash "$work/scripts/gce-package.sh" --boots image-x86 >"$work/result" 2>&1
grep 'instances create' "$STUB/gcloud" >"$work/created"
grep -Fq -- '--machine-type e2-small --no-address --no-service-account --no-scopes --network own --subnet own-west' "$work/created"
if GCP_PROJECT=fixture bash "$work/scripts/gce-package.sh" --boots image-missing >"$work/result" 2>&1; then
    echo "An image Google doesn't have was reported as starting." >&2
    exit 1
fi
echo "Cloud onboarding, host list refresh, enrolment from a launch code, regional copy results and the Google image's short check passed offline."
