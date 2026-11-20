# The nightly fuzz job's container: the release toolchain's image with a
# pinned nightly compiler beside it and cargo-fuzz. The fuzzer's
# instrumentation needs nightly; pinning it means a night's failure is the
# code's doing and not a new compiler's. Built by scripts/fuzz-nightly.sh,
# which passes the Rust version from ci/desktop/Dockerfile.
ARG RUST_VERSION=1
FROM rust:${RUST_VERSION}-trixie

ARG NIGHTLY=nightly-2026-11-20
RUN rustup toolchain install "${NIGHTLY}" --profile minimal \
    && cargo install --locked cargo-fuzz@0.13.2 \
    && rm -rf /usr/local/cargo/registry /usr/local/cargo/git
ENV FUZZ_TOOLCHAIN=${NIGHTLY}
