#!/bin/bash
# Build the RPMs from the spec in a Fedora 45 container (three fcitx5 packages, three IBus packages, one UI helper package and pinshuo-services, eight in all) (like COPR, the rpm build step has no network access).
# The host only needs podman.
#
#   packaging/rpm/build-rpm.sh [--version X.Y.Z] [--release N]
#
# The version defaults to the latest tag vX.Y.Z, or 0.1.0 when there is no tag. The source package and vendor package are generated on the host by packaging/make-source.sh (needs the network).
# Output: packaging/dist/rpm/*.rpm and *.src.rpm. After the build, the file list and dependencies are checked, the eight packages are installed together on a clean system and checked, then removed (the checks are in in-container.sh).
# Environment variable: PINSHUO_RPM_IMAGE sets the test image name (default pinshuo-rpm-test, tagged with a hash of the Containerfile so a changed dependency list builds a new image).
set -euo pipefail

root=$(cd "$(dirname "$0")/../.." && pwd)
version=""
release=1
while [ $# -gt 0 ]; do
    case $1 in
        --version) version=${2:?}; shift 2 ;;
        --release) release=${2:?}; shift 2 ;;
        *) echo "usage: $0 [--version X.Y.Z] [--release N]" >&2; exit 2 ;;
    esac
done
[ -n "$version" ] || version=$(git -C "$root" describe --tags --match 'v[0-9]*' --abbrev=0 2>/dev/null | sed 's/^v//' || true)
version=${version:-0.1.0}
[[ "$version" =~ ^[0-9]+\.[0-9]+\.[0-9]+$ ]] || { echo "error: --version must be X.Y.Z, got '$version'" >&2; exit 2; }

dist=$root/packaging/dist
mkdir -p "$dist/rpm"
"$root/packaging/make-source.sh" --version "$version" --outdir "$dist"

image=${PINSHUO_RPM_IMAGE:-pinshuo-rpm-test:$(sha256sum "$root/packaging/rpm/Containerfile" | cut -c1-12)}
podman image exists "$image" || podman build --network=host -t "$image" -f "$root/packaging/rpm/Containerfile" "$root/packaging/rpm"

# --network=none: like COPR's rpm build, it must build without network access.
podman run --rm --network=none --security-opt label=disable \
    -v "$dist:/dist" -v "$root/packaging/rpm:/spec:ro" \
    -e VERSION="$version" -e RELEASE="$release" "$image" bash /spec/in-container.sh
ls -l "$dist/rpm"
