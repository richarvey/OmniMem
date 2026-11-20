#!/usr/bin/env bash
# Fuzz the scrub gate and every transcript parser with cargo-fuzz.
#
#   scripts/fuzz.sh              each target for 60 seconds
#   scripts/fuzz.sh 3600         each target for an hour (the nightly job)
#   scripts/fuzz.sh 600 scrub    one target
#
# Needs a nightly toolchain and cargo-fuzz:
#   rustup toolchain install nightly --profile minimal
#   cargo install cargo-fuzz --locked
# or scripts/fuzz-nightly.sh, which runs this in a container that has both.
#
# FUZZ_TOOLCHAIN names the toolchain (default nightly). FUZZ_CORPUS is a
# folder to keep each target's corpus in, so a later run starts from what an
# earlier one found; FUZZ_TARGET_DIR is where the build goes. Both default to
# folders under fuzz/.
#
# A crash leaves its input in fuzz/artifacts/<target>/. Those inputs are raw
# fuzzer bytes, never anyone's transcript.
set -euo pipefail
cd "$(dirname "$0")/.."

toolchain="${FUZZ_TOOLCHAIN:-nightly}"
seconds="${1:-60}"
shift || true
if [ "$#" -gt 0 ]; then
    targets=("$@")
else
    mapfile -t targets < <(cargo "+$toolchain" fuzz list)
fi

for target in "${targets[@]}"; do
    echo "== $target for ${seconds}s"
    args=(-max_total_time="$seconds" -max_len=16384 -rss_limit_mb=2048 -timeout=30)
    [ -f "fuzz/dict/$target.dict" ] && args+=(-dict="$PWD/fuzz/dict/$target.dict")
    # No address sanitizer: the code under test has no unsafe, and without it
    # the fuzzer runs many times more inputs in the same hour.
    # -rss_limit_mb: an input that makes a parser allocate without bound fails.
    run=(--sanitizer none)
    [ -n "${FUZZ_TARGET_DIR:-}" ] && run+=(--target-dir "$FUZZ_TARGET_DIR")
    corpus=()
    if [ -n "${FUZZ_CORPUS:-}" ]; then
        mkdir -p "$FUZZ_CORPUS/$target"
        corpus=("$FUZZ_CORPUS/$target")
    fi
    cargo "+$toolchain" fuzz run "${run[@]}" "$target" "${corpus[@]}" -- "${args[@]}"
done
