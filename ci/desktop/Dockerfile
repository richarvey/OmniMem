# Build and smoke-test environment for omnimem-desktop on Linux: the GTK and
# AppIndicator development libraries the tray links against, plus Xvfb and a
# D-Bus session for headless checks.
# Used by scripts/desktop-check.sh so none of this is installed on the host.
# Pinned to the toolchain the host builds with, so a newer clippy can't fail
# a check here that passes there. Move it when the workspace moves: the macOS
# workflow reads its toolchain from this line too.
FROM rust:1.96-trixie

RUN apt-get update \
    && apt-get install -y --no-install-recommends \
        libgtk-3-dev \
        libayatana-appindicator3-dev \
        libxdo-dev \
        xvfb \
        xauth \
        dbus \
        dbus-x11 \
        at-spi2-core \
        rpm \
        nodejs \
    && rm -rf /var/lib/apt/lists/*

# The wasm32 target and Node build the scrub gate for the browser and check it
# against the native build (scripts/scrub-wasm.sh --check).
RUN rustup component add clippy rustfmt \
    && rustup target add wasm32-unknown-unknown
