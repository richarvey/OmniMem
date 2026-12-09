#!/bin/sh
# Install OmniMem's server from this folder, on a Linux machine without the
# .deb or .rpm: the binary to /usr/local/bin (and the cloud image's helpers
# to /usr/lib/omnimem/cloud), its settings file
# /etc/omnimem/omnimem.env (yours is kept if it's already there), its data
# folder /var/lib/omnimem and, with systemd, the omnimem service, started.
#
#   sudo ./install.sh
#
# Needs glibc 2.38 or newer (Debian 13, Ubuntu 24.04, Fedora 39 and later).
set -eu

here="$(cd "$(dirname "$0")" && pwd)"
if [ "$(id -u)" -ne 0 ]; then
    echo "Run it as root: sudo $0" >&2
    exit 1
fi

install -m 0755 "$here/omnimem" /usr/local/bin/omnimem
# The helpers the packages carry.
rm -rf /usr/lib/omnimem/cloud
mkdir -p /usr/lib/omnimem
cp -R "$here/cloud" /usr/lib/omnimem/cloud
# 7.2.0's release candidates linked a WireGuard helper here, now gone.
if [ -L /usr/local/bin/omnimem-tunnel ]; then rm -f /usr/local/bin/omnimem-tunnel; fi
sh "$here/preinst.sh" install
su -s /bin/sh omnimem -c "$(cat "$here/setup-settings.sh")" <"$here/omnimem.env"
if [ ! -L /etc/omnimem/omnimem.env ]; then
    ln -sT /var/lib/omnimem/settings/omnimem.env /etc/omnimem/omnimem.env
fi

if [ -d /run/systemd/system ]; then
    sed 's|/usr/bin/omnimem|/usr/local/bin/omnimem|' "$here/omnimem.service" \
        >/etc/systemd/system/omnimem.service
    systemctl daemon-reload
    systemctl enable omnimem.service >/dev/null 2>&1
    systemctl restart omnimem.service
    echo "OmniMem is running at http://127.0.0.1:8765/mcp"
    echo "Settings: /etc/omnimem/omnimem.env, then: sudo systemctl restart omnimem"
    echo "Log: journalctl -u omnimem -f"
else
    echo "Installed. Without systemd, start it as the omnimem user; it reads /etc/omnimem/omnimem.env:"
    echo "  sudo -u omnimem env OMNIMEM_ENV_FILE=/var/lib/omnimem/settings/omnimem.env /usr/local/bin/omnimem serve"
fi
