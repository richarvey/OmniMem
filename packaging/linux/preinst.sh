#!/bin/sh
# Run before dpkg/rpm unpack, and before a tarball install. Older packages
# owned a conffile inside a directory the service could write. Retire that
# conffile before the package manager handles obsolete files.
set -eu
case "${1:-}" in install | upgrade | [0-9]*) ;; *) exit 0 ;; esac

dir=/etc/omnimem
old=$dir/omnimem.env
data=/var/lib/omnimem
settings=$data/settings/omnimem.env

# Both parents (/etc and /var/lib) are administrator-owned. Don't follow a
# redirected directory as root. Nothing below the data directory is opened
# for writing by the installer itself.
for path in "$dir" "$data"; do
    if [ -L "$path" ]; then
        echo "Cannot install: $path is a symbolic link." >&2
        exit 1
    fi
done
if ! id omnimem >/dev/null 2>&1; then
    useradd --system --user-group --home-dir "$data" --no-create-home \
        --shell /usr/sbin/nologin --comment "OmniMem" omnimem
fi
install -d -o root -g omnimem -m 0750 "$dir"
install -d -o omnimem -g omnimem -m 0750 "$data"
if [ -L "$old" ]; then
    [ "$(readlink "$old")" = "$settings" ] || {
        echo "Unexpected link at $old. Restore the settings as a regular file before upgrading." >&2
        exit 1
    }
elif [ -e "$old" ]; then
    # The directory is now locked. Don't import a device or a file also
    # named somewhere else. A root-only legacy config is a valid input.
    if [ ! -f "$old" ] || [ "$(stat -c %h "$old")" != 1 ]; then
        echo "Expected a regular settings file with one link at $old." >&2
        exit 1
    fi
    su -s /bin/sh omnimem -c '
        set -eu
        umask 077
        cd /var/lib/omnimem
        mkdir -p settings
        new=$(mktemp settings/upgrade.XXXXXX)
        trap '\''rm -f "$new"'\'' EXIT
        cat >"$new"
        mv -T "$new" settings/omnimem.env
    ' <"$old"
    rm "$old"
fi
