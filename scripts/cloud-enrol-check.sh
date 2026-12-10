#!/usr/bin/env bash
# The cloud image's enrolment units under a real systemd, which the offline
# check (scripts/cloud-package-check.sh) can't give them: a Debian 13
# container booted with systemd as its init, packaging/cloud installed the
# way the package and Packer install it, and an `omnimem` that stands in for
# the real one and for OmniMem Cloud. Nothing leaves the machine.
#
#   scripts/cloud-enrol-check.sh
#
# Needs Docker and a privileged container, so it is run by hand and not by
# the build. It checks what only systemd decides:
#
# - a code written before the boot (cloud-init's write_files) is used, and
#   the boot reaches multi-user.target while enrolling is still going on;
# - a code written after it (a user data script, which cloud-init runs last)
#   is picked up by the path unit;
# - a refusal leaves the unit succeeded, not failed, and is logged;
# - the unit's sandbox lets the script read the file as root, run omnimem as
#   the omnimem user and take the code out again;
# - the code is nowhere in the journal.
set -euo pipefail

repo="$(cd "$(dirname "$0")/.." && pwd)"
image=omnimem-enrol-check
name="omnimem-enrol-check-$$"
code=7KQM-2XWP-9HRT

docker build -q -t "$image" - >/dev/null <<'DOCKERFILE'
FROM debian:13-slim
RUN apt-get -q update && \
    apt-get -q -y install --no-install-recommends systemd systemd-sysv curl util-linux >/dev/null && \
    rm -rf /var/lib/apt/lists/*
STOPSIGNAL SIGRTMIN+3
CMD ["/sbin/init"]
DOCKERFILE

trap 'docker rm -f "$name" >/dev/null 2>&1 || true' EXIT
docker run -d --name "$name" --privileged --tmpfs /run --tmpfs /tmp \
    -v "$repo/packaging:/packaging:ro" "$image" >/dev/null

on() { docker exec -i "$name" "$@"; }
fail() {
    echo "enrolment check failed: $*" >&2
    on journalctl -b --no-pager -u omnimem-enrol.service -u omnimem-enrol.path -u omnimem.service -n 40 >&2 || true
    exit 1
}
# Waits up to a minute for a command in the container to succeed.
until_true() {
    for _ in $(seq 1 60); do
        if on sh -c "$1" >/dev/null 2>&1; then return 0; fi
        sleep 1
    done
    return 1
}
booted() { until_true 'systemctl is-active multi-user.target' || fail "the container did not boot"; }

booted
on sh -eu <<'SETUP'
useradd --system --user-group --home-dir /var/lib/omnimem --no-create-home omnimem
install -d -o omnimem -g omnimem -m 0750 /var/lib/omnimem
install -d -o omnimem -g omnimem -m 0700 /var/lib/omnimem/settings
install -d -o root -g omnimem -m 0750 /etc/omnimem
install -o omnimem -g omnimem -m 0600 /dev/null /var/lib/omnimem/settings/omnimem.env
echo OMNIMEM_DB=/var/lib/omnimem/omnimem.db >/var/lib/omnimem/settings/omnimem.env
ln -sT /var/lib/omnimem/settings/omnimem.env /etc/omnimem/omnimem.env
install -d /usr/lib/omnimem
cp -R /packaging/cloud /usr/lib/omnimem/cloud
install -m 0644 /packaging/linux/omnimem.service /usr/lib/systemd/system/omnimem.service
# Stands in for omnimem and for OmniMem Cloud: /var/lib/omnimem/says decides
# how an enrolment goes.
cat >/usr/bin/omnimem <<'FAKE'
#!/bin/sh
case "${1:-}" in
    serve) exec sleep infinity ;;
    cloud) ;;
    *) echo "omnimem 0"; exit 0 ;;
esac
[ "$2 $3" = "enrol --" ] || exit 0
[ "$(id -un)" = omnimem ] || { echo "Error: not run as omnimem" >&2; exit 1; }
says="$(cat /var/lib/omnimem/says 2>/dev/null || echo ok)"
case "$says" in
    refused)
        echo "Error: OmniMem Cloud said: that code isn't valid: it may have been used, or have run out ($4)" >&2
        exit 1
        ;;
    slow) sleep 15 ;;
esac
mkdir -p /var/lib/omnimem/cloud
echo "{\"code_seen\": \"$4\"}" >/var/lib/omnimem/cloud/instance.json
echo "Enrolled with https://cloud.example as inst_1."
FAKE
chmod 0755 /usr/bin/omnimem
sh /usr/lib/omnimem/cloud/install
systemctl daemon-reload
systemctl enable omnimem-instance.service omnimem.service >/dev/null 2>&1
systemd-analyze verify /etc/systemd/system/omnimem-enrol.service /etc/systemd/system/omnimem-enrol.path
SETUP

launch_code() {
    on sh -c "umask 077 && echo OMNIMEM_ENROL_CODE=$code >/etc/omnimem/enrol.new && mv /etc/omnimem/enrol.new /etc/omnimem/enrol.env"
}
result() { on systemctl show -p Result --value omnimem-enrol.service; }
enrolled_with_the_code() {
    until_true "grep -q $code /var/lib/omnimem/cloud/instance.json" || fail "$1: not enrolled"
    until_true 'test ! -e /etc/omnimem/enrol.env' || fail "$1: the code is still in the file"
    until_true '! systemctl is-active omnimem-enrol.service | grep -q activating' || fail "$1: the unit never finished"
    [ "$(result)" = success ] || fail "$1: the unit ended as $(result)"
    [ "$(on stat -c %U /var/lib/omnimem/cloud/instance.json)" = omnimem ] || fail "$1: the enrolment isn't omnimem's"
}

# A code that is there before the boot, and a control plane that is slow:
# the machine is up, with OmniMem running, before enrolling has finished.
launch_code
on sh -c 'echo slow >/var/lib/omnimem/says'
docker restart "$name" >/dev/null
booted
[ "$(on systemctl is-active omnimem.service)" = active ] || fail "OmniMem did not start"
[ "$(on systemctl is-active omnimem-enrol.service)" = activating ] ||
    fail "the boot waited for enrolling to finish (omnimem-enrol.service is $(on systemctl is-active omnimem-enrol.service || true))"
enrolled_with_the_code "a code written before the boot"

# A code written once the machine is up, and refused.
on sh -c 'rm -rf /var/lib/omnimem/cloud && echo refused >/var/lib/omnimem/says'
launch_code
until_true 'test ! -e /etc/omnimem/enrol.env' || fail "a refused code was left in the file"
until_true 'journalctl -b -u omnimem-enrol.service --no-pager | grep -q "refused the enrolment code"' ||
    fail "a refusal was not logged"
[ "$(result)" = success ] || fail "a refusal left the unit as $(result)"
[ "$(on systemctl is-failed omnimem-enrol.service || true)" != failed ] || fail "a refusal failed the unit"
on test ! -e /var/lib/omnimem/cloud/instance.json || fail "a refused code enrolled"

# And one that is accepted, with nothing started by hand.
on sh -c 'echo ok >/var/lib/omnimem/says'
launch_code
enrolled_with_the_code "a code written after the boot"

# Read to the end and searched afterwards: under pipefail, a `grep -q` that
# found the code and stopped early could count as not having found it.
journal="$(on journalctl --no-pager)"
case "$journal" in *"$code"*) fail "the code is in the journal" ;; esac
case "$journal" in *"Enrolled with https://cloud.example"*) ;; *) fail "the journal doesn't say the instance enrolled" ;; esac

echo "Under systemd: a launch code enrols the instance before or after the boot, a refusal is logged and fails nothing, and the code stays out of the journal."
