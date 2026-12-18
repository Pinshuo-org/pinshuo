#!/bin/bash
# Generate the source package for distribution packaging (used by COPR, DEB and PPA; AUR uses GitHub's tag archive directly and does not need this script).
#
#   packaging/make-source.sh --version X.Y.Z [--outdir DIR]
#
# Outputs (all in DIR, default packaging/dist):
#   pinshuo-X.Y.Z.tar.gz          Source: files tracked by git plus untracked files that are not ignored (taken from the working tree, so uncommitted changes are included, for trying a local package build)
#   pinshuo-X.Y.Z-vendor.tar.xz   Result of `cargo vendor --locked` (top-level directory vendor/); used to build when the packaging environment has no network
#
# vendor/ covers both Cargo workspaces: the root workspace (fcitx5 core, IBus engine) and frontends/ui (UI helper process, Rust + cxx-qt, a separate workspace with its own
# Cargo.lock). This lets the fcitx5, IBus and ui frontends all build without network access. When the same crate has different versions in the two workspaces, vendor/ has
# both copies (cargo vendor --sync merges them).
#
# The version number is only written into file and directory names; the 0.1.0 in Cargo.toml and CMake is a placeholder and is not changed.
# Needs the network (to download crates). Dependency versions are fixed by Cargo.lock.
set -euo pipefail

version=""
outdir=""
while [ $# -gt 0 ]; do
    case $1 in
        --version) version=${2:?}; shift 2 ;;
        --outdir) outdir=${2:?}; shift 2 ;;
        *) echo "usage: $0 --version X.Y.Z [--outdir DIR]" >&2; exit 2 ;;
    esac
done
[[ "$version" =~ ^[0-9]+\.[0-9]+\.[0-9]+$ ]] || { echo "error: --version must be X.Y.Z, got '$version'" >&2; exit 2; }

root=$(cd "$(dirname "$0")/.." && pwd)
outdir=${outdir:-$root/packaging/dist}
mkdir -p "$outdir"
outdir=$(cd "$outdir" && pwd)
name=pinshuo-$version

work=$(mktemp -d)
trap 'rm -rf "$work"' EXIT

cd "$root"
# Deleted files are still in the index: filter out those that do not exist in the working tree.
git ls-files -z --cached --others --exclude-standard \
    | while IFS= read -r -d '' f; do [ -e "$f" ] && printf '%s\0' "$f"; done \
    | tar --null -T - --transform "s,^,$name/," --owner=0 --group=0 --numeric-owner --sort=name --mtime=@0 -czf "$outdir/$name.tar.gz"

tar -xzf "$outdir/$name.tar.gz" -C "$work"
# The root workspace is the main manifest; the UI helper process workspace goes into the same vendor/ with --sync; both Cargo.lock files must take effect (--locked).
(cd "$work/$name" && cargo vendor --locked --quiet --sync frontends/ui/Cargo.toml vendor >/dev/null)
tar -C "$work/$name" --owner=0 --group=0 --numeric-owner --sort=name --mtime=@0 -cJf "$outdir/$name-vendor.tar.xz" vendor

ls -l "$outdir/$name.tar.gz" "$outdir/$name-vendor.tar.xz"
