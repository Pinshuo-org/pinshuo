#!/usr/bin/env bash
# Builds Pinshuo.app (decision 0074): a universal (arm64 + x86_64) binary, Info.plist, icons and localized names, then signs it.
#
#   scripts/bundle.sh [--arch universal|arm64|x86_64] [--out DIR]     (default: universal, dist/)
#
# Environment:
#   PINSHUO_VERSION             version written into Info.plist (default 0.1.0; release.yml passes the tag's version)
#   PINSHUO_MACOS_SIGN_IDENTITY "Developer ID Application: …" to sign with the hardened runtime and a timestamp; unset signs ad hoc (runs on this Mac only)
#
# Needs macOS (cargo, lipo, sips, iconutil, codesign, plutil).
set -euo pipefail

here="$(cd "$(dirname "$0")/.." && pwd)"
arch=universal
out="$here/dist"
while [ $# -gt 0 ]; do
  case "$1" in
    --arch) arch="$2"; shift 2 ;;
    --out) out="$2"; shift 2 ;;
    -h|--help) sed -n '2,12p' "$0"; exit 0 ;;
    *) echo "bundle.sh: unknown argument $1" >&2; exit 2 ;;
  esac
done
case "$arch" in
  universal) targets="aarch64-apple-darwin x86_64-apple-darwin" ;;
  arm64) targets="aarch64-apple-darwin" ;;
  x86_64) targets="x86_64-apple-darwin" ;;
  *) echo "bundle.sh: --arch must be universal, arm64 or x86_64" >&2; exit 2 ;;
esac
if [ "$(uname -s)" != Darwin ]; then
  echo "bundle.sh: needs macOS (codesign, iconutil, lipo)" >&2
  exit 1
fi
version="${PINSHUO_VERSION:-0.1.0}"
version="${version#v}"
target_dir="${CARGO_TARGET_DIR:-$here/target}"

binaries=()
for target in $targets; do
  (cd "$here" && cargo build --release --locked -p pinshuo-macos --target "$target")
  binaries+=("$target_dir/$target/release/pinshuo-macos")
done

app="$out/Pinshuo.app"
rm -rf "$app"
mkdir -p "$app/Contents/MacOS" "$app/Contents/Resources"
if [ "${#binaries[@]}" -gt 1 ]; then
  lipo -create -output "$app/Contents/MacOS/pinshuo-macos" "${binaries[@]}"
else
  cp "${binaries[0]}" "$app/Contents/MacOS/pinshuo-macos"
fi
sed "s/@VERSION@/$version/g" "$here/app/Info.plist.in" > "$app/Contents/Info.plist"
plutil -lint "$app/Contents/Info.plist"
printf 'APPL????' > "$app/Contents/PkgInfo"
cp -R "$here/resources/en.lproj" "$here/resources/zh-Hans.lproj" "$app/Contents/Resources/"

# Input menu icon (TIFF, 16 pt with a @2x representation) and the Finder icon (icns).
work="$(mktemp -d)"
trap 'rm -rf "$work"' EXIT
sips -z 16 16 "$here/resources/pinshuo.png" --out "$work/menu.png" >/dev/null
sips -z 32 32 "$here/resources/pinshuo.png" --out "$work/menu@2x.png" >/dev/null
tiffutil -cathidpicheck "$work/menu.png" "$work/menu@2x.png" -out "$app/Contents/Resources/pinshuo.tiff" >/dev/null
iconset="$work/Pinshuo.iconset"
mkdir -p "$iconset"
for size in 16 32 128 256; do
  sips -z "$size" "$size" "$here/resources/pinshuo-512.png" --out "$iconset/icon_${size}x${size}.png" >/dev/null
  double=$((size * 2))
  sips -z "$double" "$double" "$here/resources/pinshuo-512.png" --out "$iconset/icon_${size}x${size}@2x.png" >/dev/null
done
cp "$here/resources/pinshuo-512.png" "$iconset/icon_512x512.png"
iconutil -c icns "$iconset" -o "$app/Contents/Resources/Pinshuo.icns"
cp "$here/../../LICENSE" "$here/../../NOTICE" "$app/Contents/Resources/"

if [ -n "${PINSHUO_MACOS_SIGN_IDENTITY:-}" ]; then
  codesign --force --options runtime --timestamp --entitlements "$here/app/Pinshuo.entitlements" --sign "$PINSHUO_MACOS_SIGN_IDENTITY" "$app"
else
  echo "bundle.sh: PINSHUO_MACOS_SIGN_IDENTITY not set; signing ad hoc (Gatekeeper will refuse it on other Macs)" >&2
  codesign --force --sign - "$app"
fi
codesign --verify --strict --verbose=2 "$app"
lipo -info "$app/Contents/MacOS/pinshuo-macos"
echo "$app"
