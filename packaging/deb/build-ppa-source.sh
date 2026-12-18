#!/bin/bash
# Generate the Debian source package for upload to the Launchpad PPA (one per Ubuntu series), unsigned. The host only needs podman; the container needs the network (cargo vendor).
#
#   packaging/deb/build-ppa-source.sh --version X.Y.Z --series "resolute ..." [--revision N] [--orig FILE]
#                                     [--changed-by "name <email>"] [--outdir DIR]
#
#   --series      Codenames of the target Ubuntu series, space-separated; each series gets one source package, with version X.Y.Z-1~<series>N.
#   --revision    N; add one when re-uploading the same version for the same series (Launchpad rejects a second upload with the same name and version). Default 1.
#   --orig FILE   Use an existing pinshuo_X.Y.Z.orig.tar.xz instead of regenerating it.
#                 The orig for one upstream version must be byte-identical, or Launchpad rejects it; always pass it on re-upload (--revision 2) or when adding a series.
#   --changed-by  Maintainer on the last line of the changelog; defaults to the Maintainer in debian/control.
#   --outdir DIR  Default packaging/dist/ppa.
#
# Outputs (all in DIR): pinshuo_X.Y.Z.orig.tar.xz (source plus vendor/), and for each series
#   pinshuo_X.Y.Z-1~<series>N.dsc, .debian.tar.xz, _source.changes, _source.buildinfo.
# Signing and upload use upload-ppa from the release tool (the ppa job of release.yml); to verify locally, use packaging/deb/test-ppa.sh.
#
# Why this is separate from build-deb.sh: the Launchpad build has no network and cannot use rustup, so the dependencies must be in the source package (vendor/),
# and Rust must come from Ubuntu's own cargo. The highest rust-version among the dependencies is 1.92 (glib), so Build-Depends adds cargo (>= 1.92):
# Ubuntu 26.04 (resolute) has cargo 1.93; older series (24.04, 25.04, 25.10) do not have a cargo this new, so do not pick them.
# debian/ is taken from packaging/deb/debian; only the generated copy has Build-Depends and the changelog changed, the files in the repository are not changed
# (build-deb.sh uses the cargo from rustup on Debian 13 and cannot depend on the cargo package).
set -euo pipefail

root=$(cd "$(dirname "$0")/../.." && pwd)
version=""; series=""; revision=1; orig=""; outdir=$root/packaging/dist/ppa; changed_by=""
while [ $# -gt 0 ]; do
    case $1 in
        --version) version=${2:?}; shift 2 ;;
        --series) series=${2:?}; shift 2 ;;
        --revision) revision=${2:?}; shift 2 ;;
        --orig) orig=${2:?}; shift 2 ;;
        --changed-by) changed_by=${2:?}; shift 2 ;;
        --outdir) outdir=${2:?}; shift 2 ;;
        *) sed -n 2,5p "$0" >&2; exit 2 ;;
    esac
done
[[ "$version" =~ ^[0-9]+\.[0-9]+\.[0-9]+$ ]] || { echo "error: --version must be X.Y.Z, got '$version'" >&2; exit 2; }
[ -n "$series" ] || { echo "error: --series is required, e.g. --series resolute" >&2; exit 2; }
series_re='^[a-z][a-z0-9 ]*$'
[[ "$series" =~ $series_re ]] || { echo "error: bad --series '$series'" >&2; exit 2; }
[[ "$revision" =~ ^[0-9]+$ ]] || { echo "error: --revision must be a number" >&2; exit 2; }

mkdir -p "$outdir"
outdir=$(cd "$outdir" && pwd)
orig_name=pinshuo_$version.orig.tar.xz
if [ -n "$orig" ]; then
    [ -f "$orig" ] || { echo "error: $orig not found" >&2; exit 2; }
    [ "$(basename "$orig")" = "$orig_name" ] || { echo "error: --orig must be named $orig_name" >&2; exit 2; }
    orig=$(cd "$(dirname "$orig")" && pwd)/$orig_name
    [ "$orig" = "$outdir/$orig_name" ] || cp "$orig" "$outdir/$orig_name"
fi
rm -f "$outdir"/pinshuo_"$version"-*

# The container uses Ubuntu 26.04: new enough to run cargo vendor with cargo 1.93, and it matches the way Launchpad unpacks the package.
podman run --rm --network=host --security-opt label=disable \
    -v "$root:/src:ro" -v "$outdir:/out" \
    -e VERSION="$version" -e SERIES="$series" -e REVISION="$revision" -e HAVE_ORIG="${orig:+1}" -e CHANGED_BY="$changed_by" -e DEBIAN_FRONTEND=noninteractive \
    docker.io/library/ubuntu:26.04 bash -euc '
        apt-get update -qq
        apt-get install -y -qq --no-install-recommends ca-certificates git cargo rustc dpkg-dev debhelper cmake ninja-build xz-utils >/dev/null
        # The source directory is mounted read-only and its owner differs from the user in the container: only this process is allowed past the git safe.directory check.
        export GIT_CONFIG_COUNT=1 GIT_CONFIG_KEY_0=safe.directory GIT_CONFIG_VALUE_0=/src
        work=$(mktemp -d)
        name=pinshuo-$VERSION

        if [ -z "$HAVE_ORIG" ]; then
            # Source (git-tracked files) plus the cargo vendor result, made into one orig; sorting and timestamps are zeroed, so the same input gives the same tar.
            /src/packaging/make-source.sh --version "$VERSION" --outdir "$work/mk" >/dev/null
            tar -xzf "$work/mk/$name.tar.gz" -C "$work"
            tar -xJf "$work/mk/$name-vendor.tar.xz" -C "$work/$name"
            tar -C "$work" --owner=0 --group=0 --numeric-owner --sort=name --mtime=@0 -cf - "$name" | xz -9e -T1 >"/out/pinshuo_$VERSION.orig.tar.xz"
            rm -rf "$work/$name" "$work/mk"
        fi
        ls -l "/out/pinshuo_$VERSION.orig.tar.xz"

        maint=${CHANGED_BY:-$(sed -n "s/^Maintainer: //p" /src/packaging/deb/debian/control)}
        for s in $SERIES; do
            ver=$VERSION-1~$s$REVISION
            rm -rf "$work/$name"
            tar -xJf "/out/pinshuo_$VERSION.orig.tar.xz" -C "$work"
            # dpkg-source looks for the orig one level above the source directory.
            cp "/out/pinshuo_$VERSION.orig.tar.xz" "$work/"
            cp -r /src/packaging/deb/debian "$work/$name/debian"
            cd "$work/$name"
            # The Launchpad build uses the Ubuntu cargo: add it to Build-Depends only in this copy.
            sed -i "s/^Build-Depends: /Build-Depends: cargo (>= 1.92),\n               /" debian/control
            grep -q "cargo (>= 1.92)" debian/control
            # Keep only one changelog entry, the one for this upload; the target series goes in the distribution field.
            {
                echo "pinshuo ($ver) $s; urgency=medium"
                echo
                echo "  * Pinshuo $VERSION, built for Ubuntu $s from the upstream release."
                echo "  * The source package carries the cargo dependencies (vendor/) because the"
                echo "    build has no network access."
                echo
                echo " -- $maint  $(date -R -u)"
            } >debian/changelog
            # -d: do not check build dependencies (only the source package is made here); -sa: always include the orig; -us -uc: unsigned, signed later by upload-ppa.
            dpkg-buildpackage -S -d -sa -us -uc >"$work/build-$s.log" 2>&1 || { tail -40 "$work/build-$s.log"; exit 1; }
            cd "$work"
            cp pinshuo_"$ver".dsc pinshuo_"$ver".debian.tar.xz pinshuo_"$ver"_source.changes pinshuo_"$ver"_source.buildinfo /out/
            echo "built source package for $s: pinshuo_$ver"
        done
    '
ls -l "$outdir"
