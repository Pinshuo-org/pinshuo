#!/usr/bin/env bash
# Builds Pinshuo.app (decision 0074): a universal (arm64 + x86_64) binary, Info.plist, icons and localized names, then signs it.
#
#   scripts/bundle.sh [--arch universal|arm64|x86_64] [--out DIR] [--ui]     (default: universal, dist/, no helper)
#
# --ui also builds the Qt helper (frontends/ui) and puts it, with its own copy of Qt, at Contents/Helpers/pinshuo-ui.app. It draws the candidate
# card, the voice panel, the toolbar and the settings panel. The Qt used (QMAKE, else qmake6 on PATH) must cover every requested architecture:
# the official Qt installer is universal, Homebrew Qt is this Mac's architecture only.
#
# Environment:
#   PINSHUO_VERSION             version written into Info.plist (default 0.1.0; release.yml passes the tag's version)
#   PINSHUO_MACOS_SIGN_IDENTITY "Developer ID Application: …" to sign with the hardened runtime and a timestamp; unset signs ad hoc (runs on this Mac only)
#   PINSHUO_MACOS_LOCAL_SIGN_IDENTITY  without the above: sign with this certificate of this Mac instead of ad hoc (scripts/local-signing-cert.sh)
#   QMAKE                       qmake of the Qt that --ui builds against and bundles
#
# Needs macOS (cargo, lipo, sips, iconutil, codesign, plutil; macdeployqt with --ui).
set -euo pipefail

here="$(cd "$(dirname "$0")/.." && pwd)"
arch=universal
out="$here/dist"
ui=0
while [ $# -gt 0 ]; do
  case "$1" in
    --arch) arch="$2"; shift 2 ;;
    --out) out="$2"; shift 2 ;;
    --ui) ui=1; shift ;;
    -h|--help) sed -n '2,17p' "$0"; exit 0 ;;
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

# Apple's on-device recognizer (decision 0093). It needs the macOS 26 SDK; without it the app still builds, without that option.
helper_speech=""
sdk="$(xcrun --sdk macosx --show-sdk-version)"
if [ "${sdk%%.*}" -ge 26 ]; then
  helper_speech="$app/Contents/MacOS/pinshuo-apple-speech"
  mkdir -p "$target_dir/apple-speech"
  slices=()
  for target in $targets; do
    cpu="${target%%-*}"
    [ "$cpu" = aarch64 ] && cpu=arm64
    xcrun --sdk macosx swiftc -O -parse-as-library -target "$cpu-apple-macos26.0" "$here/speech/pinshuo-apple-speech.swift" \
      -o "$target_dir/apple-speech/$cpu"
    slices+=("$target_dir/apple-speech/$cpu")
  done
  lipo -create -output "$helper_speech" "${slices[@]}"
else
  echo "bundle.sh: the macOS SDK is $sdk; Apple's recognizer needs 26, so it is left out" >&2
fi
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

if [ "$ui" = 1 ]; then
  ui_dir="$here/../ui"
  qmake="${QMAKE:-$(command -v qmake6 || true)}"
  [ -n "$qmake" ] || { echo "bundle.sh: --ui needs Qt 6; set QMAKE" >&2; exit 1; }
  qt_bin="$("$qmake" -query QT_INSTALL_BINS)"
  qt_libs="$("$qmake" -query QT_INSTALL_LIBS)"
  ui_target_dir="${CARGO_TARGET_DIR:-$ui_dir/target}"
  ui_binaries=()
  for target in $targets; do
    want="${target%%-*}"
    [ "$want" = aarch64 ] && want=arm64
    lipo "$qt_libs/QtCore.framework/QtCore" -verify_arch "$want" \
      || { echo "bundle.sh: the Qt at $qt_libs has no $want slice; use --arch for this Mac or a universal Qt" >&2; exit 1; }
    # Newer Apple clang rejects the undeclared __yield() in the arm64 headers of Qt up to 6.9; arm_acle.h declares it.
    (cd "$ui_dir" && QMAKE="$qmake" MACOSX_DEPLOYMENT_TARGET=12.0 CXXFLAGS_aarch64_apple_darwin="-include arm_acle.h" cargo build --release --locked --target "$target")
    ui_binaries+=("$ui_target_dir/$target/release/pinshuo-ui")
  done
  helper="$app/Contents/Helpers/pinshuo-ui.app"
  mkdir -p "$helper/Contents/MacOS" "$helper/Contents/Resources"
  if [ "${#ui_binaries[@]}" -gt 1 ]; then
    lipo -create -output "$helper/Contents/MacOS/pinshuo-ui" "${ui_binaries[@]}"
  else
    cp "${ui_binaries[0]}" "$helper/Contents/MacOS/pinshuo-ui"
  fi
  sed "s/@VERSION@/$version/g" "$ui_dir/packaging/macos/Info.plist.in" > "$helper/Contents/Info.plist"
  plutil -lint "$helper/Contents/Info.plist"
  "$qt_bin/macdeployqt" "$helper" -qmldir="$ui_dir/qml" -verbose=1
  # macdeployqt takes every plugin of the modules it sees. The helper has no database and talks only over a local socket, and the SQL and TLS
  # plugins would point at libraries that are not in the package.
  rm -rf "$helper/Contents/PlugIns/sqldrivers" "$helper/Contents/PlugIns/tls" "$helper/Contents/Frameworks/QtSql.framework" \
    "$helper/Contents/Frameworks/QtQmlLocalStorage.framework" "$helper/Contents/PlugIns/quick/libqmllocalstorageplugin.dylib" \
    "$helper/Contents/Resources/qml/QtQuick/LocalStorage"
  # Only LGPL modules may ship (docs/compliance/qt-lgpl.md, the "GPL-only" list).
  gpl="$(find "$helper" | grep -E 'Qt(CanvasPainter|Coap|Graphs|Grpc|HttpServer|Lottie|Mqtt|NetworkAuth|QmlCompiler|Quick3D|QuickTimeline|VirtualKeyboard|WaylandCompositor)|virtualkeyboard' || true)"
  [ -z "$gpl" ] || { echo "bundle.sh: GPL-only Qt files in the helper:" >&2; echo "$gpl" >&2; exit 1; }
  # LGPL notices and license texts, with Qt's own SBOM for the third-party code inside it.
  legal="$helper/Contents/Resources"
  cp "$ui_dir/packaging/THIRD-PARTY-NOTICES-macos.md" "$ui_dir/packaging/licenses/"*.txt "$here/../../LICENSE" "$legal/"
  echo "Qt $("$qmake" -query QT_VERSION)" > "$legal/QT-VERSION.txt"
  sbom="$("$qmake" -query QT_INSTALL_PREFIX)/sbom"
  if [ -d "$sbom" ]; then
    mkdir -p "$legal/sbom"
    find "$sbom" \( -name 'qtbase-*.spdx' -o -name 'qtdeclarative-*.spdx' -o -name 'qtsvg-*.spdx' \) ! -name '*.source.spdx' -exec cp {} "$legal/sbom/" \;
  fi
fi

# codesign, inside out: the libraries and frameworks macdeployqt copied, then the helper, then the input method.
sign() {
  if [ -n "${PINSHUO_MACOS_SIGN_IDENTITY:-}" ]; then
    codesign --force --options runtime --timestamp --sign "$PINSHUO_MACOS_SIGN_IDENTITY" "$@"
  else
    codesign --force --sign "${PINSHUO_MACOS_LOCAL_SIGN_IDENTITY:--}" "$@"
  fi
}
if [ "$ui" = 1 ]; then
  while IFS= read -r item; do sign "$item"; done < <(find "$helper/Contents/PlugIns" "$helper/Contents/Resources" "$helper/Contents/Frameworks" -type f -name '*.dylib')
  while IFS= read -r item; do sign "$item"; done < <(find "$helper/Contents/Frameworks" -type d -name '*.framework')
  # QML compiles JavaScript at run time, which the hardened runtime allows only with this entitlement.
  sign --entitlements "$ui_dir/packaging/macos/pinshuo-ui.entitlements" "$helper"
fi

if [ -n "$helper_speech" ]; then sign "$helper_speech"; fi

if [ -n "${PINSHUO_MACOS_SIGN_IDENTITY:-}" ]; then
  codesign --force --options runtime --timestamp --entitlements "$here/app/Pinshuo.entitlements" --sign "$PINSHUO_MACOS_SIGN_IDENTITY" "$app"
else
  echo "bundle.sh: PINSHUO_MACOS_SIGN_IDENTITY not set; signing for this Mac only (Gatekeeper will refuse it on other Macs)" >&2
  sign "$app"
fi
codesign --verify --deep --strict --verbose=2 "$app"
lipo -info "$app/Contents/MacOS/pinshuo-macos"
echo "$app"
