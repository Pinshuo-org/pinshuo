#!/usr/bin/env bash
# Builds the Windows installer (NSIS). Runs on Linux; Windows is not needed.
#   scripts/build-installer.sh [x86_64|aarch64|i686] [--ui <UI helper directory>] [--version <x.y.z>] [--out <dir>] [--setup-script <pinshuo-install.ps1>]
# First run scripts/build.sh <arch> to prepare dist/<arch>/. --ui is the output directory of frontends/ui/scripts/package-windows.ps1
# (pinshuo-ui.exe and its Qt libraries are placed next to the proxy); without it only the DLL and proxy are installed (pinyin uses the system candidate window).
# --setup-script: the Windows setup script to carry in the installer (default deploy/windows/pinshuo-install.ps1 as it is in the repo, whose default image version is latest;
# a release passes the copy stamped with the release version, see deploy/windows/stamp-version.sh). The finish page runs it through installer/pinshuo-setup.cmd (decision 0055).
# Version: --version, otherwise PINSHUO_VERSION, otherwise GITHUB_REF_NAME when it is a v* tag, otherwise the version in Cargo.toml.
# Output: <dir>/pinshuo-windows-<arch>-setup.exe (default dir frontends/tsf/).
# Signing: if PINSHUO_SIGN_CMD is set, the PE files in the payload (DLL, proxy, UI helper), the uninstaller and the installer are signed; see scripts/sign.sh;
# release builds add PINSHUO_REQUIRE_SIGN=1, which fails if nothing is signed.
# Requires makensis (Debian/Ubuntu: apt install nsis; MAKENSIS can give the path).
set -euo pipefail
cd "$(dirname "$0")/.."
arch=x86_64; ui=""; version="${PINSHUO_VERSION:-}"; out="."; setup_script=""
while [ $# -gt 0 ]; do
  case "$1" in
    --ui) ui=$2; shift 2 ;;
    --version) version=$2; shift 2 ;;
    --out) out=$2; shift 2 ;;
    --setup-script) setup_script=$2; shift 2 ;;
    x86_64|aarch64|i686) arch=$1; shift ;;
    *) echo "unknown argument: $1" >&2; exit 2 ;;
  esac
done
if [ -z "$version" ] && [[ "${GITHUB_REF_NAME:-}" == v* ]]; then version=${GITHUB_REF_NAME#v}; fi
[ -n "$version" ] || version=$(sed -n 's/^version *= *"\(.*\)"/\1/p' Cargo.toml | head -1)
# VIProductVersion needs four numeric parts x.y.z.w: take the leading numeric parts and pad with 0; suffixes (-rc1, -dev) only go into the display version.
nums=$(printf '%s' "$version" | grep -oE '^[0-9]+(\.[0-9]+){0,3}' || true)
[ -n "$nums" ] || { echo "version '$version' does not start with a number" >&2; exit 2; }
version4=$nums; while [ "$(printf '%s' "$version4" | tr -cd . | wc -c)" -lt 3 ]; do version4="$version4.0"; done

src="dist/$arch"
for f in pinshuo_tsf.dll pinshuo-proxy.exe; do [ -f "$src/$f" ] || { echo "$src/$f missing: run scripts/build.sh $arch first" >&2; exit 1; }; done
makensis=${MAKENSIS:-makensis}
command -v "$makensis" >/dev/null || { echo "makensis not found (apt install nsis, or set MAKENSIS)" >&2; exit 1; }

stage=$(mktemp -d); trap 'rm -rf "$stage"' EXIT
mkdir -p "$stage/payload"
# Payload: DLL, proxy, (UI helper and Qt libraries), LICENSE, NOTICE, the setup script and its wrapper. Test programs (desktop-test.exe, fake-gateway.exe) are not included.
cp "$src/pinshuo_tsf.dll" "$src/pinshuo-proxy.exe" "$stage/payload/"
if [ -n "$ui" ]; then
  [ -f "$ui/pinshuo-ui.exe" ] || { echo "$ui/pinshuo-ui.exe missing" >&2; exit 1; }
  cp -r "$ui/." "$stage/payload/"
fi
cp ../../LICENSE ../../NOTICE "$stage/payload/"
# The setup script (starts the Gateway and the Wanxiang backend as containers) and the wrapper that runs it; the installer does not run them itself.
[ -n "$setup_script" ] || setup_script=../../deploy/windows/pinshuo-install.ps1
[ -f "$setup_script" ] || { echo "$setup_script missing (--setup-script)" >&2; exit 1; }
cp "$setup_script" "$stage/payload/pinshuo-install.ps1"
cp installer/pinshuo-setup.cmd "$stage/payload/"

sign=$(pwd)/scripts/sign.sh
for f in pinshuo_tsf.dll pinshuo-proxy.exe pinshuo-ui.exe; do
  [ -f "$stage/payload/$f" ] && "$sign" "$stage/payload/$f"
done

mkdir -p "$out"
dest="$(cd "$out" && pwd)/pinshuo-windows-$arch-setup.exe"
rm -f "$dest"
"$makensis" -V2 -INPUTCHARSET UTF8 -DSRC="$stage/payload" -DOUT="$dest" -DVERSION="$version" -DVERSION4="$version4" -DARCH="$arch" -DSIGN="$sign" installer/pinshuo.nsi
ls -l "$dest"
