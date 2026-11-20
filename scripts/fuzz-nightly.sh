#!/usr/bin/env bash
# Run scripts/fuzz.sh in a container (ci/fuzz/Dockerfile) that has a pinned
# nightly compiler and cargo-fuzz, so a runner needs Docker and nothing else.
# This is what the nightly workflow runs, one target a job, an hour each.
#
#   scripts/fuzz-nightly.sh              each target for an hour
#   scripts/fuzz-nightly.sh 600 scrub    one target for ten minutes
#
# The build, the cargo cache and each target's corpus live in
# $OMNIMEM_FUZZ_CACHE (default ~/.cache/omnimem-fuzz), outside the
# repository, so a night starts from what earlier nights found. A crash
# leaves its input in fuzz/artifacts/<target>/ and fails the run.
set -euo pipefail

repo="$(cd "$(dirname "$0")/.." && pwd)"
cache="${OMNIMEM_FUZZ_CACHE:-$HOME/.cache/omnimem-fuzz}"
rust="$(sed -n 's/^FROM rust:\([0-9.]*\)-.*/\1/p' "$repo/ci/desktop/Dockerfile")"
seconds="${1:-3600}"
shift || true

mkdir -p "$cache/home" "$cache/cargo" "$cache/target" "$cache/corpus"
docker build --quiet --build-arg RUST_VERSION="$rust" --tag omnimem-fuzz "$repo/ci/fuzz" >/dev/null

# As the calling user, so the artifacts a crash leaves in the checkout are
# the runner's to read and remove.
docker run --rm \
    --user "$(id -u):$(id -g)" \
    --env HOME=/cache/home \
    --env CARGO_HOME=/cache/cargo \
    --env CARGO_BUILD_JOBS="${CARGO_BUILD_JOBS:-4}" \
    --env FUZZ_TARGET_DIR=/cache/target \
    --env FUZZ_CORPUS=/cache/corpus \
    --volume "$repo:/work" \
    --volume "$cache:/cache" \
    --workdir /work \
    omnimem-fuzz \
    scripts/fuzz.sh "$seconds" "$@"
