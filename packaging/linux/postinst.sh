#!/bin/sh
# After installing the omnimem package (.deb postinst, .rpm %post): the
# service's user and data folder, a settings file only root and the omnimem
# account can read, and the service enabled and started where systemd runs. dpkg passes "configure"; rpm passes
# the number of installed copies.
set -e

case "${1:-}" in
    configure | [0-9]*) ;;
    *) exit 0 ;;
esac

su -s /bin/sh omnimem -c '/bin/sh /usr/lib/omnimem/setup-settings' </usr/share/omnimem/omnimem.env
# rpm may have removed the old package's now-empty directory during erase.
install -d -o root -g omnimem -m 0750 /etc/omnimem
if [ ! -L /etc/omnimem/omnimem.env ]; then
    ln -sT /var/lib/omnimem/settings/omnimem.env /etc/omnimem/omnimem.env
fi
# Earlier AMIs got these files from Packer rather than from the package.
if [ -f /etc/systemd/system/omnimem.service.d/cloud.conf ] && [ -f /usr/lib/omnimem/instance-setup ]; then
    /bin/sh /usr/lib/omnimem/cloud/install
fi

if [ -d /run/systemd/system ]; then
    systemctl daemon-reload
    systemctl enable omnimem.service >/dev/null 2>&1 || true
    systemctl restart omnimem.service || true
    echo "The omnimem service is running. Settings: /etc/omnimem/omnimem.env; log: journalctl -u omnimem"
fi
exit 0
