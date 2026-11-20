#!/usr/bin/env bash
# The scrub gate as WebAssembly, for the settings panel's Logs page.
#
#   scripts/scrub-wasm.sh           build target/…/omnimem_scrub_wasm.wasm
#   scripts/scrub-wasm.sh --install build it and copy it to the settings
#                                   panel's static files, where it is embedded
#                                   in the binary and served to the Logs page.
#                                   Run this after changing the gate or its
#                                   rules, and commit the result
#   scripts/scrub-wasm.sh --check   build it, then scan the test corpora with
#                                   the native build and with the .wasm in
#                                   Node, and fail unless the two outputs are
#                                   the same bytes. The copy the panel serves
#                                   is held to the same test, so a gate that
#                                   changed without --install fails here
#
# Needs the wasm32-unknown-unknown target (rustup target add) and, for
# --check, Node 18 or later.
set -euo pipefail
cd "$(dirname "$0")/.."

target_dir="${CARGO_TARGET_DIR:-target}"
wasm="$target_dir/wasm32-unknown-unknown/release/omnimem_scrub_wasm.wasm"

cargo build --locked -p omnimem-scrub-wasm --target wasm32-unknown-unknown --release
echo "built $wasm ($(wc -c < "$wasm") bytes)"

panel=crates/omnimem-settings/static/scrub.wasm
if [ "${1:-}" = "--install" ]; then
    cp "$wasm" "$panel"
    echo "installed $panel"
    exit 0
fi
[ "${1:-}" = "--check" ] || exit 0

tests=crates/omnimem-scrub-wasm/tests
corpus=(
    crates/omnimem-scrub/tests/corpus/secrets.txt
    crates/omnimem-scrub/tests/corpus/ordinary.txt
    "$tests/unicode.txt"
)
out="$(mktemp -d)"
trap 'rm -rf "$out"' EXIT

cargo run --locked -q -p omnimem-scrub-wasm --example scan_lines -- "$tests/config.json" "${corpus[@]}" > "$out/native"
node "$tests/scan_lines.mjs" "$wasm" "$tests/config.json" "${corpus[@]}" > "$out/wasm"

node "$tests/scan_lines.mjs" "$panel" "$tests/config.json" "${corpus[@]}" > "$out/panel"
if ! cmp -s "$out/native" "$out/panel"; then
    echo "the gate the settings panel serves ($panel) is out of date: run scripts/scrub-wasm.sh --install and commit it" >&2
    exit 1
fi

# cmp, not diff: on a mismatch the output would be the corpus's planted secrets.
if cmp -s "$out/native" "$out/wasm"; then
    echo "native and wasm agree: $(wc -c < "$out/native") bytes, $(grep -c 'redacted:' "$out/native") lines with a redaction"
else
    echo "native and wasm outputs differ" >&2
    exit 1
fi
