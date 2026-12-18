#!/bin/bash
# Build and check the IBus frontend DEBs (in the Debian 13 container). The host only needs podman.
# Usage: frontends/ibus/tests/package-deb.sh
# What it does: first builds the engine with cargo in a container with network access (crates cached in a volume), then produces three DEBs (common, pinyin, voice) in a --network=none container,
# checks what each package contains and depends on (shared-library dependencies computed from the ELF by dpkg-shlibdeps), installs them as voice only, pinyin only, and both,
# runs the scenarios against the installed files, then uninstalls and confirms nothing is left. Corresponds to the RPM check (tests/package-check.sh).
# The test Maintainer is an obvious placeholder value (not anyone identity); the distributor sets their own with -DPINSHUO_PACKAGE_MAINTAINER when packaging.
# Environment variable PINSHUO_TEST_PREFIX (default pinshuo-ibus): name prefix for the image, containers and cache volumes.
set -euo pipefail

FRONTEND=$(cd "$(dirname "$0")/.." && pwd)
ROOT=$(cd "$FRONTEND/../.." && pwd)
PREFIX=${PINSHUO_TEST_PREFIX:-pinshuo-ibus}
IMAGE=$PREFIX-deb-test
# The rustup-installed toolchain is in the image (/opt/cargo); the crate download cache and build output are in volumes (separate from the Fedora volumes, since the toolchain differs).
VOLUMES=(-v "$PREFIX-deb-cargo:/cache/cargo" -v "$PREFIX-deb-target:/target" -e CARGO_TARGET_DIR=/target)

echo "[image] podman build $IMAGE"
timeout 1500 podman build -t "$IMAGE" -f "$FRONTEND/Containerfile.debian" "$FRONTEND" </dev/null
# Downloading crates and building need the network: CARGO_HOME points at the volume, but rustup cargo is in /opt/cargo/bin, which is still found through PATH.
echo "[build] cargo build (network)"
timeout 1800 podman run --rm --name "$PREFIX-deb-build" --security-opt label=disable \
    -v "$ROOT:/src:ro" "${VOLUMES[@]}" -e CARGO_HOME=/cache/cargo -w /src "$IMAGE" \
    bash -c 'cargo build --locked --release --bin ibus-engine-pinshuo --manifest-path frontends/ibus/Cargo.toml &&
             cargo build --locked --example ibus-harness --manifest-path frontends/ibus/Cargo.toml' </dev/null
echo "[package] package-check-deb.sh (no network)"
timeout 900 podman run --rm --name "$PREFIX-deb-package" --network=none --security-opt label=disable \
    -v "$ROOT:/src:ro" "${VOLUMES[@]}" -e CARGO_HOME=/cache/cargo -w /src "$IMAGE" /src/frontends/ibus/tests/package-check-deb.sh </dev/null
