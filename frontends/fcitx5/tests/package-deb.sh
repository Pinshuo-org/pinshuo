#!/bin/bash
# Builds and checks the fcitx5 frontend DEBs (in a Debian 13 container). The host only needs podman.
# Usage: frontends/fcitx5/tests/package-deb.sh
# What it does, in two phases: the build phase has network access (cmake calls cargo to build the Rust core, crates cached in a volume) and produces three DEBs (common, pinyin, voice);
# the check phase runs with --network=none, checks what each package contains and depends on (shared-library dependencies are computed from ELF by dpkg-shlibdeps),
# installs them as "voice only", "pinyin only" and "both", runs the test programs against the installed files, and finally uninstalls and confirms nothing is left.
# Corresponds to the RPM checks (tests/package-check.sh); see tests/package-check-deb.sh for the item-by-item list.
# Environment variable PINSHUO_FCITX5_PREFIX (default pinshuo-fcitx5): name prefix for the image, containers and volumes; matches run-in-container.sh.
# The image is <prefix>-deb-test, and the volumes are <prefix>-deb-work (build output) and <prefix>-deb-cargo (crate cache).
# Exit codes: 0 all passed, 1 some check failed, anything else is a build or container error.
set -euo pipefail

FRONTEND=$(cd "$(dirname "$0")/.." && pwd)
ROOT=$(cd "$FRONTEND/../.." && pwd)
PREFIX=${PINSHUO_FCITX5_PREFIX:-pinshuo-fcitx5}
IMAGE=$PREFIX-deb-test
VOLUMES=(-v "$PREFIX-deb-work:/work" -v "$PREFIX-deb-cargo:/cache/cargo")

# On error or when killed by timeout, remove only this one container (timeout only kills the podman client; the container keeps running).
cleanup() { podman rm -f "$PREFIX-deb-build" "$PREFIX-deb-check" >/dev/null 2>&1 || true; }
trap cleanup EXIT

echo "[image] podman build $IMAGE"
timeout 1500 podman build -t "$IMAGE" -f "$FRONTEND/Containerfile.debian" "$FRONTEND" </dev/null
echo "[build] cmake + cargo + cpack (network)"
timeout 3600 podman run --rm --name "$PREFIX-deb-build" --security-opt label=disable \
    -v "$ROOT:/src:ro" "${VOLUMES[@]}" -e CARGO_HOME=/cache/cargo -w /src "$IMAGE" \
    /src/frontends/fcitx5/tests/package-check-deb.sh build </dev/null
echo "[check] install and run the harnesses (no network)"
timeout 900 podman run --rm --name "$PREFIX-deb-check" --network=none --security-opt label=disable \
    -v "$ROOT:/src:ro" "${VOLUMES[@]}" -e CARGO_HOME=/cache/cargo -w /src "$IMAGE" \
    /src/frontends/fcitx5/tests/package-check-deb.sh check </dev/null
