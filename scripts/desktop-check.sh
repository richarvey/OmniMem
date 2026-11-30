#!/usr/bin/env bash
# Lint, test, build and smoke-test the desktop app on Linux inside a
# container (ci/desktop/Dockerfile), so the GTK and AppIndicator
# development libraries never need installing on the host.
#
# The smoke test runs `omnimem desktop --smoke-test` under Xvfb with a D-Bus
# session: it creates the tray icon and settings window, loads the settings
# page over the omnimem:// protocol, and exits 0 once the page has answered
# over IPC.
#
# With --workspace it first runs format, clippy and the tests for the whole
# workspace in the same container, which is what the Linux CI workflow runs.
#
# Build output and the cargo cache live in $OMNIMEM_DESKTOP_CACHE
# (default ~/.cache/omnimem-desktop), outside the repository, and the
# container runs as the calling user so nothing it writes is owned by root.
set -euo pipefail

repo="$(cd "$(dirname "$0")/.." && pwd)"
cache="${OMNIMEM_DESKTOP_CACHE:-$HOME/.cache/omnimem-desktop}"
image="omnimem-desktop-build"

checks='
    cargo clippy --locked -p omnimem-desktop -p omnimem --features omnimem/desktop --all-targets -- -D warnings
    cargo test --locked -p omnimem-desktop
    cargo build --locked -p omnimem --features desktop
    dbus-run-session -- xvfb-run --auto-servernum /cache/target/debug/omnimem desktop --smoke-test
    # And as the app sees itself inside the Flatpak, where its menu offers
    # less: the Flatpak build runs this too, but only at the end of a long job.
    FLATPAK_ID=com.squarecows.OmniMem dbus-run-session -- xvfb-run --auto-servernum /cache/target/debug/omnimem desktop --smoke-test
'
case "${1:-}" in
    "") ;;
    --workspace)
        checks='
    cargo fmt --all --check
    cargo clippy --locked --all-targets -- -D warnings
    cargo test --locked
    scripts/scrub-wasm.sh --check
'"$checks"
        ;;
    *)
        echo "usage: $0 [--workspace]" >&2
        exit 2
        ;;
esac

mkdir -p "$cache/target" "$cache/home" "$cache/cargo" "$HOME/.cargo/registry"

# The container runs as the calling user, who has no entry in its user
# database; D-Bus refuses to start a session without one. A minimal passwd
# and group for that user keeps the host's own files out of the container.
printf 'root:x:0:0::/root:/bin/sh\nomnimem:x:%s:%s::/cache/home:/bin/sh\n' "$(id -u)" "$(id -g)" > "$cache/passwd"
printf 'root:x:0:\nomnimem:x:%s:\n' "$(id -g)" > "$cache/group"
docker build --quiet --tag "$image" "$repo/ci/desktop" >/dev/null

run() {
    docker run --rm \
        --user "$(id -u):$(id -g)" \
        --env HOME=/cache/home \
        --env CARGO_HOME=/cache/cargo \
        --env CARGO_TARGET_DIR=/cache/target \
        --env CARGO_BUILD_JOBS="${CARGO_BUILD_JOBS:-4}" \
        --volume "$repo:/work" \
        --volume "$cache:/cache" \
        --volume "$HOME/.cargo/registry:/cache/cargo/registry" \
        --volume "$cache/passwd:/etc/passwd:ro" \
        --volume "$cache/group:/etc/group:ro" \
        --workdir /work \
        "$image" \
        bash -euo pipefail -c "$checks"
}

# The libraries the linker said it couldn't read, as paths on this machine. A
# library that is there but unreadable was damaged in the cache, which no
# commit can cause or cure, and cargo goes on trusting it for as long as the
# file exists; once it is gone, cargo builds it again. Only complaints about
# the file itself count: an undefined or duplicate symbol names its library on
# a later line, and is the code's fault.
unreadable() {
    grep -oE '(rust-lld: error: |ld: )/cache/target/[A-Za-z0-9_./-]+\.rlib[(:].*(unknown relocation|file format not recognized|malformed archive|file truncated|not an ELF file|is corrupt)' "$1" \
        | grep -oE '/cache/target/[A-Za-z0-9_./-]+\.rlib' | grep -v '\.\.' | sort -u \
        | sed "s|^/cache/|$cache/|" || true
}

log="$cache/last-run.log"
if run 2>&1 | tee "$log"; then
    exit 0
fi
damaged="$(unreadable "$log")"
if [ -z "$damaged" ]; then
    exit 1
fi
echo "The build cache holds libraries the linker can't read, so they are rebuilt and the checks run once more:" >&2
echo "$damaged" | sed 's|^|  |' >&2
echo "$damaged" | xargs -d '\n' rm -f --
run
