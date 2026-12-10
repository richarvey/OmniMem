#!/bin/sh
# Run as root on the instance Packer builds the Google image from, with the
# .deb in /tmp/omnimem-image. It is packaging/aws/provision.sh for Google's
# Debian, which has no cloud-init: Google's guest agent makes the sign-in
# users and the SSH host keys from the instance's metadata. It ends by
# removing everything that must differ between two instances of the image:
# the database, any token, SSH host keys and sign-in keys, the user Packer
# signed in as, the machine id and the logs.
set -eu
here=/tmp/omnimem-image
# The sign-in user's home is one the omnimem user may not enter, and find,
# run as omnimem below, fails when it can't go back to where it started.
cd /
export DEBIAN_FRONTEND=noninteractive
# A new instance may be running its own apt job when Packer signs in.
apt="apt-get -q -o DPkg::Lock::Timeout=300"

$apt update
$apt -y upgrade
# curl asks the metadata server; unattended-upgrades keeps taking Debian's
# security updates after launch.
$apt -y install --no-install-recommends curl unattended-upgrades "$here/omnimem.deb"

# The package starts the service. Stop it, then fetch the embedding model
# (about 90 MB) so an instance needs no way out to the internet to start.
systemctl stop omnimem.service
sudo -u omnimem omnimem embed "warm the cache" >/dev/null
[ -d /var/lib/omnimem/huggingface ] || {
    echo "the embedding model was not downloaded" >&2
    exit 1
}
# Everything else the service made belongs to one instance: the database
# holds its keys and sign-in sessions.
sudo -u omnimem find /var/lib/omnimem -mindepth 1 -maxdepth 1 ! -name huggingface ! -name settings -exec rm -rf {} +

sh /usr/lib/omnimem/cloud/install
systemctl daemon-reload
systemctl enable omnimem-instance.service omnimem.service >/dev/null 2>&1

if sudo -u omnimem grep -q '^[[:space:]]*MCP_AUTH_TOKEN=' /etc/omnimem/omnimem.env; then
    echo "the image's settings file has a token in it" >&2
    exit 1
fi

# What any shared image should do.
$apt -y autoremove --purge
apt-get clean
rm -rf /var/lib/apt/lists/* "$here"
rm -f /etc/ssh/ssh_host_* /etc/omnimem/enrol.env /etc/omnimem/enrol.answered
# The guest agent would put Packer's key straight back, so it stops first.
# It starts again with the image's first instance, makes host keys of each
# kind it is set to (it has none to copy the kinds from) and reads that
# instance's metadata for who may sign in.
systemctl stop google-guest-agent.service google-guest-agent-manager.service >/dev/null 2>&1 || true
find /root /home -name authorized_keys -delete
find /root /home -name '.*_history' -delete
# The agent's list of the users it made: Packer's is about to go.
rm -f /var/lib/google/google_users
journalctl --rotate >/dev/null 2>&1 || true
journalctl --vacuum-time=1s >/dev/null 2>&1 || true
find /var/log -type f -exec truncate -s 0 {} +
truncate -s 0 /etc/machine-id
rm -f /var/lib/dbus/machine-id
# Last, the user this was run by: an image shouldn't carry an account nobody
# asked for. It is still signed in, which is why this is forced, and why
# nothing may come after it but the end of the script.
builder="${SUDO_USER:-}"
if [ -n "$builder" ] && [ "$builder" != root ]; then
    userdel --force --remove "$builder" >/dev/null 2>&1 || echo "could not remove the $builder user" >&2
fi
sync
echo "provisioned"
