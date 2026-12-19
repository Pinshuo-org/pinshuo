#!/usr/bin/env bash
# Write the release version into pinshuo-install.ps1 (and a copy of it for the Windows installer).
#
# Usage: stamp-version.sh --file deploy/windows/pinshuo-install.ps1 --out OUT.ps1 --version X.Y.Z
#
# Changes the line  $DefaultVersion = '...' # release-stamp...  into  $DefaultVersion = 'X.Y.Z' # release-stamp..., everything else is kept as is.
# The release kit's `release stamp-version` only knows shell variables (NAME="value"), so the PowerShell script has its own small step.
# After writing, the file is read back; fails if the line was not changed.
set -euo pipefail

file="" out="" version=""
while [ $# -gt 0 ]; do
  case "$1" in
    --file) file="${2:?--file needs a path}"; shift 2 ;;
    --out) out="${2:?--out needs a path}"; shift 2 ;;
    --version) version="${2:?--version needs a value}"; shift 2 ;;
    *) echo "stamp-version.sh: unknown option '$1'" >&2; exit 2 ;;
  esac
done
{ [ -n "$file" ] && [ -n "$out" ] && [ -n "$version" ]; } || { echo "stamp-version.sh: --file, --out and --version are required" >&2; exit 2; }
[ -f "$file" ] || { echo "stamp-version.sh: $file does not exist" >&2; exit 2; }
[[ "$version" =~ ^[0-9A-Za-z.+~-]+$ ]] || { echo "stamp-version.sh: unsafe version '$version'" >&2; exit 2; }

mkdir -p "$(dirname "$out")"
sed -E "s/^(\\\$DefaultVersion = ')[^']*(' # release-stamp.*)\$/\1${version}\2/" "$file" >"$out"
grep -qxF "\$DefaultVersion = '${version}' # release-stamp: release.yml rewrites this to the release version when publishing" "$out" \
  || { echo "stamp-version.sh: \$DefaultVersion was not stamped in $out" >&2; exit 1; }
