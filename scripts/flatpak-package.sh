#!/usr/bin/env bash
# Build OmniMem's desktop app as a Flatpak for this machine's architecture:
#
#   omnimem-desktop-<version>-linux-<arch>.flatpak   <arch> amd64 or arm64
#
# with a .sha256 beside it, in $OMNIMEM_DIST (default dist/linux). It's a
# single-file bundle: `flatpak install --user <file>` installs it and fetches
# the GNOME runtime from Flathub. packaging/flatpak/com.squarecows.OmniMem.yml
# is the manifest; Flathub's shared-modules (the tray library) are fetched
# beside it at a pinned commit.
#
# Everything runs in the ci/flatpak container, privileged because bubblewrap
# needs user namespaces. The SDK, the flatpak-builder state and cargo's caches
# live in $OMNIMEM_FLATPAK_CACHE (default ~/.cache/omnimem-flatpak), so the
# runtimes download once and a rebuild only compiles what changed. The bundle
# is then installed in the container and smoke-tested inside its sandbox.
set -euo pipefail

repo="$(cd "$(dirname "$0")/.." && pwd)"
cache="${OMNIMEM_FLATPAK_CACHE:-$HOME/.cache/omnimem-flatpak}"
dist="${OMNIMEM_DIST:-$repo/dist/linux}"
version="$(sed -n 's/^version = "\(.*\)"$/\1/p' "$repo/Cargo.toml" | head -n 1)"
case "$(uname -m)" in
    x86_64 | amd64) arch=amd64 ;;
    aarch64 | arm64) arch=arm64 ;;
    *)
        echo "no Flatpak for $(uname -m)" >&2
        exit 1
        ;;
esac
bundle="omnimem-desktop-$version-linux-$arch.flatpak"
gnome="$(sed -n "s/^runtime-version: '\(.*\)'$/\1/p" "$repo/packaging/flatpak/com.squarecows.OmniMem.yml")"
# flathub/shared-modules, 2026-10-16.
shared_modules=a58e654b9113feffaee113cc7167ebbbdb406bee

mkdir -p "$cache/home" "$cache/flatpak-cargo" "$dist"
# The container runs as the calling user, who has no entry in its user
# database; D-Bus, which installing and running a Flatpak need, won't start a
# session without one. As desktop-check.sh does: a minimal passwd and group.
printf 'root:x:0:0::/root:/bin/sh\nomnimem:x:%s:%s::/cache/home:/bin/sh\n' "$(id -u)" "$(id -g)" >"$cache/passwd"
printf 'root:x:0:\nomnimem:x:%s:\n' "$(id -g)" >"$cache/group"
docker build --quiet --tag omnimem-flatpak-build "$repo/ci/flatpak" >/dev/null

docker run --rm --privileged \
    --user "$(id -u):$(id -g)" \
    --env HOME=/cache/home \
    --env BUNDLE="$bundle" \
    --env SHARED_MODULES="$shared_modules" \
    --env GNOME="$gnome" \
    `# Docker Desktop shows bind-mounted files with another owner, which git` \
    `# then refuses to work in; this marks the checkout safe for this run.` \
    --env GIT_CONFIG_COUNT=1 \
    --env GIT_CONFIG_KEY_0=safe.directory \
    --env GIT_CONFIG_VALUE_0='*' \
    --volume "$repo:/work" \
    --volume "$cache:/cache" \
    --volume "$dist:/dist" \
    --volume "$cache/passwd:/etc/passwd:ro" \
    --volume "$cache/group:/etc/group:ro" \
    --workdir /work \
    omnimem-flatpak-build \
    bash -euo pipefail -c '
        app=com.squarecows.OmniMem
        modules=packaging/flatpak/shared-modules
        if [ "$(git -C "$modules" rev-parse HEAD 2>/dev/null)" != "$SHARED_MODULES" ]; then
            rm -rf "$modules"
            git init -q "$modules"
            git -C "$modules" fetch -q --depth 1 https://github.com/flathub/shared-modules "$SHARED_MODULES"
            git -C "$modules" checkout -q FETCH_HEAD
        fi

        # A mistake in the metainfo would not fail the build: the software
        # centre just shows less, or nothing. --no-net leaves the screenshot
        # URLs unfetched, since they point at this branch once it is pushed.
        # (No apostrophes in here: this whole block is one quoted string.)
        appstreamcli validate --no-net "packaging/flatpak/$app.metainfo.xml"
        desktop-file-validate "packaging/flatpak/$app.desktop"

        flatpak remote-add --user --if-not-exists flathub https://dl.flathub.org/repo/flathub.flatpakrepo
        # The GNOME runtime and SDK first, without static deltas. Flathub
        # once served a broken delta for an SDK update (HTTP 503 on every try,
        # 4 December 2026, on arm64) and flatpak gives up rather than fetch
        # the plain objects, so they are fetched plainly here and
        # flatpak-builder then finds them installed. Twice, a minute apart,
        # in case Flathub is only busy.
        # (Rust is not from Flathub: the manifest installs it with rustup.)
        for try in 1 2; do
            if flatpak --user install -y --noninteractive --or-update --no-static-deltas flathub \
                "org.gnome.Platform//$GNOME" "org.gnome.Sdk//$GNOME"; then
                break
            fi
            if [ "$try" = 2 ]; then exit 1; fi
            sleep 60
        done
        # The export repo is only where the bundle is made from: what makes a
        # rebuild quick is the state dir. Kept between runs, it gained a commit
        # per build and was never pruned, until it filled the arm64 runner
        # (`min-free-space-percent` at export, 7.0.8). So each run starts it
        # empty, which frees that space before the export needs it.
        rm -rf /cache/repo
        # No FUSE in a container, hence --disable-rofiles-fuse.
        flatpak-builder --user --install-deps-from=flathub --disable-rofiles-fuse \
            --state-dir=/cache/state --repo=/cache/repo --force-clean \
            /cache/build "packaging/flatpak/$app.yml"
        flatpak build-bundle --runtime-repo=https://dl.flathub.org/repo/flathub.flatpakrepo \
            /cache/repo "/dist/$BUNDLE" "$app"

        # The bundle, installed and run in its sandbox: the tray, the window
        # and the panel over omnimem://, as on the other platforms. Both
        # steps need a D-Bus session. Installing also asks the system bus
        # for parental controls, and the container has no system bus; with
        # it pointed at the session bus the service is simply absent, which
        # flatpak takes as "no controls".
        export XDG_RUNTIME_DIR="$(mktemp -d)"
        BUNDLE="$BUNDLE" app="$app" dbus-run-session -- bash -euo pipefail -c "
            export DBUS_SYSTEM_BUS_ADDRESS=\"\$DBUS_SESSION_BUS_ADDRESS\"
            flatpak install --user -y --noninteractive --reinstall \"/dist/\$BUNDLE\" >/dev/null
            timeout 300 xvfb-run --auto-servernum \
                flatpak run --command=omnimem \"\$app\" desktop --smoke-test

            # Daydream finds session logs from inside the sandbox, through
            # the read-only paths the manifest asks for, and nothing beside
            # them. Made-up ones are planted where four clients keep theirs:
            # a folder under the home folder (Claude Code), a file under it
            # (its settings), a folder under the data folder (OpenCode) and
            # a file under that (the Kiro CLI database). The data folder is
            # the one on the machine: inside the sandbox XDG_DATA_HOME points
            # at a private one, and OmniMem has to look past it. (Still no
            # apostrophes in here: a test checks.) Each planted folder
            # holds a marker, so one left by a run that was killed is known
            # as this test and cleared, and anything else is left alone.
            fixtures=crates/omnimem-transcripts/tests/fixtures
            marker=.omnimem-flatpak-test
            planted=\"\$HOME/.claude \$HOME/.local/share/opencode \$HOME/.local/share/amazon-q\"
            for folder in \$planted; do
                if [ -e \"\$folder\" ] && [ ! -e \"\$folder/\$marker\" ]; then
                    echo \"\$folder is already there, and this test will not use it\" >&2
                    exit 1
                fi
                rm -rf \"\$folder\"
            done
            trap \"rm -rf \$planted\" EXIT
            mkdir -p \$planted
            for folder in \$planted; do touch \"\$folder/\$marker\"; done
            cp -r \"\$fixtures/claude-code/projects\" \"\$HOME/.claude/projects\"
            printf \"{\\042cleanupPeriodDays\\042: 77}\\n\" >\"\$HOME/.claude/settings.json\"
            echo secret >\"\$HOME/.claude/.credentials.json\"
            cp -r \"\$fixtures/opencode/legacy-json/storage\" \"\$HOME/.local/share/opencode/storage\"
            echo secret >\"\$HOME/.local/share/opencode/auth.json\"
            echo not-a-database >\"\$HOME/.local/share/amazon-q/data.sqlite3\"
            # (grep reads to the end here, not -q: under pipefail a grep that
            # stops at its first match can fail the command feeding it.)
            sources=\$(flatpak run --command=omnimem \"\$app\" logs sources)
            found() {
                echo \"\$sources\" | grep -A2 \"^\$1\" | grep \"\$2  ([1-9][0-9]* logs\\?)\" >/dev/null \\
                    || { echo \"the sandbox did not find \$1 sessions:\"; echo \"\$sources\"; exit 1; } >&2
            }
            found claude-code \"\\.claude/projects\"
            found opencode \"opencode\"
            found kiro \"amazon-q\"
            flatpak run --command=omnimem \"\$app\" logs sources --json | grep \"keeps_days.: 77\" >/dev/null \\
                || { echo \"the sandbox could not read the Claude Code settings\" >&2; exit 1; }
            scanned=\$(flatpak run --command=omnimem \"\$app\" logs scan --client claude-code \"\$HOME/.claude/projects\")
            echo \"\$scanned\" | grep \"[1-9][0-9]* sessions\\?\" >/dev/null \\
                || { echo \"the sandbox could not read a session it found:\"; echo \"\$scanned\"; exit 1; } >&2
            # It can only read them, and it cannot see what sits beside
            # them: a client keeps its credentials in the same folder.
            probe=\$(flatpak run --command=sh \"\$app\" -c \"
                touch \$HOME/.claude/projects/written 2>/dev/null && echo wrote-projects
                cat \$HOME/.claude/.credentials.json 2>/dev/null && echo read-claude-credentials
                cat \$HOME/.local/share/opencode/auth.json 2>/dev/null && echo read-opencode-credentials
                echo probed\")
            if [ \"\$probe\" != probed ] || [ -e \"\$HOME/.claude/projects/written\" ]; then
                echo \"the sandbox reaches more than the session logs: \$probe\" >&2
                exit 1
            fi
            echo \"Flatpak: session logs found and read inside the sandbox, read-only, and nothing beside them\"
        "
    '

cd "$dist"
sha256sum "$bundle" >"$bundle.sha256"
echo "Packaged OmniMem $version as a Flatpak ($arch) in $dist:"
ls -l "$dist/$bundle"
