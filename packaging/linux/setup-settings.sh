#!/bin/sh
# Run as omnimem, with the packaged defaults on stdin. A later install
# keeps the live file, including changes made by the settings panel.
set -eu
umask 077
cd /var/lib/omnimem
mkdir -p settings
cd settings
has_setting() { grep -Eq "^[[:space:]]*(export[[:space:]]+)?$1[[:space:]]*=" "$2"; }
if [ -f omnimem.env ] && has_setting OMNIMEM_DB omnimem.env && has_setting HF_HOME omnimem.env; then
    exit 0
fi
new=$(mktemp install.XXXXXX)
trap 'rm -f "$new"' EXIT
if [ -f omnimem.env ]; then
    cat omnimem.env >"$new"
else
    cat >"$new"
fi
# Before 7.0.4 the unit set these, and the old conffile needn't have them.
for pair in OMNIMEM_DB=/var/lib/omnimem/omnimem.db HF_HOME=/var/lib/omnimem/huggingface; do
    if ! has_setting "${pair%%=*}" "$new"; then
        printf '\n# Added on upgrade: the service unit used to set this.\n%s\n' "$pair" >>"$new"
    fi
done
mv -T "$new" omnimem.env
