#!/usr/bin/env bash
# Wraps Pinshuo.app in an installer package that installs it to /Library/Input Methods and registers it for the logged-in user (decision 0074 item 7).
#
#   scripts/build-pkg.sh [--app dist/Pinshuo.app] [--out dist/pinshuo-VERSION-macos-universal.pkg]
#
# Environment:
#   PINSHUO_VERSION                  package version (default 0.1.0)
#   PINSHUO_MACOS_INSTALLER_IDENTITY "Developer ID Installer: …" to sign the package; unset leaves it unsigned
#   PINSHUO_MACOS_NOTARY_PROFILE     notarytool keychain profile; or all three of APPLE_ID, APPLE_TEAM_ID, APPLE_APP_PASSWORD.
#                                    With either, the signed package is notarized and stapled; without, notarization is skipped with a note.
#
# Needs macOS (pkgbuild, productbuild, xcrun).
set -euo pipefail

here="$(cd "$(dirname "$0")/.." && pwd)"
version="${PINSHUO_VERSION:-0.1.0}"
version="${version#v}"
app="$here/dist/Pinshuo.app"
out="$here/dist/pinshuo-$version-macos-universal.pkg"
while [ $# -gt 0 ]; do
  case "$1" in
    --app) app="$2"; shift 2 ;;
    --out) out="$2"; shift 2 ;;
    -h|--help) sed -n '2,13p' "$0"; exit 0 ;;
    *) echo "build-pkg.sh: unknown argument $1" >&2; exit 2 ;;
  esac
done
if [ "$(uname -s)" != Darwin ]; then
  echo "build-pkg.sh: needs macOS (pkgbuild, productbuild)" >&2
  exit 1
fi
[ -d "$app" ] || { echo "build-pkg.sh: $app not found; run scripts/bundle.sh first" >&2; exit 1; }

work="$(mktemp -d)"
trap 'rm -rf "$work"' EXIT
mkdir -p "$work/root" "$work/packages"
cp -R "$app" "$work/root/"
# Not relocatable: Installer must not "upgrade" a copy of Pinshuo.app found elsewhere on the disk.
pkgbuild --analyze --root "$work/root" "$work/component.plist" >/dev/null
plutil -replace 0.BundleIsRelocatable -bool NO "$work/component.plist"
pkgbuild --root "$work/root" --component-plist "$work/component.plist" \
  --install-location "/Library/Input Methods" --scripts "$here/pkg/scripts" \
  --identifier com.hagicode.inputmethod.Pinshuo.app --version "$version" \
  "$work/packages/Pinshuo.pkg"

sed "s/@VERSION@/$version/g" "$here/pkg/distribution.xml.in" > "$work/distribution.xml"
mkdir -p "$(dirname "$out")"
sign=()
if [ -n "${PINSHUO_MACOS_INSTALLER_IDENTITY:-}" ]; then
  sign=(--sign "$PINSHUO_MACOS_INSTALLER_IDENTITY" --timestamp)
fi
productbuild --distribution "$work/distribution.xml" --package-path "$work/packages" \
  --resources "$here/pkg/resources" ${sign[@]+"${sign[@]}"} "$out"

if [ ${#sign[@]} -eq 0 ]; then
  echo "build-pkg.sh: unsigned package (set PINSHUO_MACOS_INSTALLER_IDENTITY to sign); not notarized" >&2
elif [ -n "${PINSHUO_MACOS_NOTARY_PROFILE:-}" ]; then
  xcrun notarytool submit "$out" --keychain-profile "$PINSHUO_MACOS_NOTARY_PROFILE" --wait
  xcrun stapler staple "$out"
elif [ -n "${APPLE_ID:-}" ] && [ -n "${APPLE_TEAM_ID:-}" ] && [ -n "${APPLE_APP_PASSWORD:-}" ]; then
  xcrun notarytool submit "$out" --apple-id "$APPLE_ID" --team-id "$APPLE_TEAM_ID" --password "$APPLE_APP_PASSWORD" --wait
  xcrun stapler staple "$out"
else
  echo "build-pkg.sh: signed but not notarized (no notary credentials)" >&2
fi
pkgutil --check-signature "$out" || true
echo "$out"
