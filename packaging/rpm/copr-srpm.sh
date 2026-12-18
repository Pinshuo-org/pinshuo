#!/bin/bash
# Generate the source RPM for COPR (called by .copr/Makefile); it can also be tried on a local machine: packaging/rpm/copr-srpm.sh --outdir DIR
#
# The version and release number come from git:
#   exactly on the tag vX.Y.Z           version X.Y.Z, release 1
#   commits after a tag                 version X.Y.Z, release 1.<commit count>.git<short hash> (newer than the tag's version, older than the next tag's version)
#   no tag at all                       version 0.1.0, release 0.<date>git<short hash> (older than any release version)
# The release number does not contain %{?dist}; the spec appends it.
set -euo pipefail

outdir=""
while [ $# -gt 0 ]; do
    case $1 in
        --outdir) outdir=${2:?}; shift 2 ;;
        *) echo "usage: $0 --outdir DIR" >&2; exit 2 ;;
    esac
done
[ -n "$outdir" ] || { echo "usage: $0 --outdir DIR" >&2; exit 2; }

root=$(cd "$(dirname "$0")/../.." && pwd)
mkdir -p "$outdir"
outdir=$(cd "$outdir" && pwd)
cd "$root"

# The owner of the clone directory in COPR and the user running make may differ, and git then refuses to read it (dubious ownership), so the version silently falls back to the placeholder.
# Allow only this script's git calls; the global configuration is not changed.
export GIT_CONFIG_COUNT=1 GIT_CONFIG_KEY_0=safe.directory GIT_CONFIG_VALUE_0="$root"

# The repository cloned by COPR may not have the tags: try to fetch them once; failure is not fatal.
git fetch --tags --quiet 2>/dev/null || true
short=$(git rev-parse --short=8 HEAD)
if desc=$(git describe --tags --match 'v[0-9]*.[0-9]*.[0-9]*' --long 2>/dev/null); then
    # v0.1.0-3-gabc12345
    tag=${desc%-*-g*}
    rest=${desc#"$tag"-}
    count=${rest%%-g*}
    version=${tag#v}
    if [ "$count" = 0 ]; then release=1; else release="1.$count.git$short"; fi
else
    version=0.1.0
    release="0.$(date -u +%Y%m%d)git$short"
fi
[[ "$version" =~ ^[0-9]+\.[0-9]+\.[0-9]+$ ]] || { echo "error: bad version '$version'" >&2; exit 1; }
echo "version=$version release=$release"

top=$(mktemp -d)
trap 'rm -rf "$top"' EXIT
mkdir -p "$top/SOURCES"
packaging/make-source.sh --version "$version" --outdir "$top/SOURCES" >/dev/null
# COPR imports the spec and sources from the source RPM and rebuilds from them; the --define options on the command line are lost by then:
# the version and release number must be written directly into the spec inside the source RPM, not passed only with --define.
spec=$top/pinshuo.spec
sed -E "s|^%\{!\?pkgversion:.*|%global pkgversion $version|; s|^%\{!\?pkgrelease:.*|%global pkgrelease $release|" \
    packaging/rpm/pinshuo.spec >"$spec"
# shellcheck disable=SC2015 # The A && B || die form is intentional
grep -q "^%global pkgversion $version\$" "$spec" && grep -q "^%global pkgrelease $release\$" "$spec" \
    || { echo "error: could not write the version into the spec" >&2; exit 1; }
rpmbuild -bs "$spec" --define "_topdir $top" --define "_sourcedir $top/SOURCES" --define "_srcrpmdir $outdir"
ls -l "$outdir"/*.src.rpm
