#!/bin/sh
# Run as root on the instance Packer builds the image from, with the .deb and
# packaging/cloud in /tmp/omnimem-ami. It ends by removing everything that
# must differ between two instances of the image: the database, any token,
# SSH host keys and sign-in keys, the machine id and the logs.
set -eu
here=/tmp/omnimem-ami
export DEBIAN_FRONTEND=noninteractive

# cloud-init is still setting the machine up when Packer first signs in.
cloud-init status --wait >/dev/null 2>&1 || true

apt-get -q update
apt-get -q -y upgrade
# curl asks the metadata service; unattended-upgrades keeps taking Debian's
# security updates after launch.
apt-get -q -y install --no-install-recommends curl unattended-upgrades "$here/omnimem.deb"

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
find /var/lib/omnimem -mindepth 1 -maxdepth 1 ! -name huggingface -exec rm -rf {} +

install -d /usr/lib/omnimem /etc/systemd/system/omnimem.service.d
install -m 0755 "$here/cloud/instance-setup" /usr/lib/omnimem/instance-setup
install -m 0755 "$here/cloud/omnimem-info" /usr/bin/omnimem-info
install -m 0755 "$here/cloud/omnimem-https" /usr/bin/omnimem-https
install -m 0755 "$here/cloud/motd" /etc/update-motd.d/60-omnimem
install -m 0644 "$here/cloud/omnimem-instance.service" /etc/systemd/system/omnimem-instance.service
install -m 0644 "$here/cloud/omnimem.service.d-cloud.conf" /etc/systemd/system/omnimem.service.d/cloud.conf
systemctl daemon-reload
systemctl enable omnimem-instance.service omnimem.service >/dev/null 2>&1

if grep -q '^[[:space:]]*MCP_AUTH_TOKEN=' /etc/omnimem/omnimem.env; then
    echo "the image's settings file has a token in it" >&2
    exit 1
fi

# What AWS Marketplace asks of an image, and what any shared image should do.
apt-get -q -y autoremove --purge
apt-get clean
rm -rf /var/lib/apt/lists/* "$here"
rm -f /etc/ssh/ssh_host_*
find /root /home -name authorized_keys -delete
find /root /home -name '.*_history' -delete
cloud-init clean --logs --seed >/dev/null 2>&1 || true
journalctl --rotate >/dev/null 2>&1 || true
journalctl --vacuum-time=1s >/dev/null 2>&1 || true
find /var/log -type f -exec truncate -s 0 {} +
truncate -s 0 /etc/machine-id
rm -f /var/lib/dbus/machine-id
sync
echo "provisioned"
