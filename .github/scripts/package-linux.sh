#!/usr/bin/env bash
# Build the Linux frontend packages (RPM or DEB) in a container and copy them to the output directory. Works in CI and on a local machine; the host only needs podman or docker.
#
# Usage: .github/scripts/package-linux.sh <fcitx5|ibus|ui> <rpm|deb> <output directory>
#
# Environment variables:
#   CONTAINER_ENGINE            podman or docker (default podman; falls back to docker when podman is missing)
#   PINSHUO_VERSION             Package version x.y.z (taken from the tag at release time); if unset, the placeholder version in each CMakeLists.txt is used
#   PINSHUO_PACKAGE_MAINTAINER  DEB Maintainer ("name <email>"). Required for DEB: the repository does not fill it in for the publisher, so the build fails if deb is requested without it
#
# The image and CMake arguments match each frontend's tests/package-check*.sh, but here we only build and package, without the package install check
# (the install check uses the scripts in frontends/<frontend>/tests/). The build needs the network (cargo downloads crates).
set -euo pipefail

component=${1:-}
kind=${2:-}
out=${3:-}
if [ -z "$component" ] || [ -z "$kind" ] || [ -z "$out" ]; then
    sed -n '2,/^set -euo/p' "$0" | sed '$d' | sed 's/^# \{0,1\}//' >&2
    exit 2
fi

ROOT=$(cd "$(dirname "${BASH_SOURCE[0]}")/../.." && pwd)
ENGINE=${CONTAINER_ENGINE:-$(command -v podman >/dev/null 2>&1 && echo podman || echo docker)}

case $component in fcitx5 | ibus | ui) ;; *) echo "Unknown frontend: $component (fcitx5, ibus, ui)" >&2; exit 2 ;; esac
case $kind in
rpm) containerfile=Containerfile ;;
deb) containerfile=Containerfile.debian ;;
*) echo "Unknown format: $kind (rpm, deb)" >&2; exit 2 ;;
esac

cmake_args=(-G Ninja -DCMAKE_BUILD_TYPE=Release -DCMAKE_INSTALL_PREFIX=/usr)
case $component in
# The released core library does not export test hooks (the test programs are still built, as in tests/package-check.sh; they are not put in the package).
fcitx5) cmake_args+=(-DPINSHUO_TEST_HOOKS=OFF) ;;
ibus) ;;
ui) cmake_args+=(-DPINSHUO_CARGO_TARGET_DIR=/work/target) ;;
esac
if [ -n "${PINSHUO_VERSION:-}" ]; then
    [[ "$PINSHUO_VERSION" =~ ^[0-9]+\.[0-9]+\.[0-9]+$ ]] || { echo "PINSHUO_VERSION must be X.Y.Z: $PINSHUO_VERSION" >&2; exit 2; }
    cmake_args+=("-DPINSHUO_RELEASE_VERSION=$PINSHUO_VERSION")
fi
if [ "$kind" = deb ]; then
    : "${PINSHUO_PACKAGE_MAINTAINER:?DEB needs PINSHUO_PACKAGE_MAINTAINER (\"name <email>\")}"
    cmake_args+=("-DPINSHUO_PACKAGE_MAINTAINER=$PINSHUO_PACKAGE_MAINTAINER")
fi

image=pinshuo-package-$component-$kind
echo "[image] $ENGINE build $image"
"$ENGINE" build -t "$image" -f "$ROOT/frontends/$component/$containerfile" "$ROOT/frontends/$component" </dev/null

mkdir -p "$out"
out=$(cd "$out" && pwd)
work=$(mktemp -d)
trap 'rm -rf "$work" 2>/dev/null || true' EXIT
chmod 777 "$work" "$out"

mounts=(-v "$ROOT:/src:ro" -v "$work:/work" -v "$out:/out")
if [ "$component" = ui ]; then
    # cxx-qt-build writes .qmlls.ini into the source directory, and Cargo.lock must also be writable; the source is mounted read-only, so these are created on the host first and Cargo.lock is mounted writable on its own.
    touch "$ROOT/frontends/ui/Cargo.lock" "$ROOT/frontends/ui/.qmlls.ini"
    mounts+=(-v "$ROOT/frontends/ui/Cargo.lock:/src/frontends/ui/Cargo.lock")
fi

# The fcitx5 CMake decides the cargo directory itself (inside the build directory); ibus and ui read CARGO_TARGET_DIR / PINSHUO_CARGO_TARGET_DIR.
echo "[package] cmake + cargo + cpack ($component, $kind)"
"$ENGINE" run --rm --security-opt label=disable "${mounts[@]}" \
    -e CARGO_HOME=/work/cargo -e CARGO_TARGET_DIR=/work/target -w /src "$image" \
    bash -euo pipefail -c '
        cmake -S "/src/frontends/$0" -B /work/pkg "${@:2}"
        cmake --build /work/pkg --parallel
        cd /work/pkg
        rm -f ./*.'"$kind"'
        cpack -G "$(echo "$1" | tr a-z A-Z)"
        ls -l ./*."$1"
        cp ./*."$1" /out/
    ' "$component" "$kind" "${cmake_args[@]}" </dev/null

echo "== $out"
ls -l "$out"
