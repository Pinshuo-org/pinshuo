#!/usr/bin/env bash
# Cross-builds the Windows frontend (DLL, proxy, test programs) on Linux; artifacts go into dist/<arch>/.
#   scripts/build.sh                 x86_64
#   scripts/build.sh i686 aarch64    specify architectures (x86_64, i686, aarch64)
# Requires cargo-xwin and the matching Rust targets (rustup target add x86_64-pc-windows-msvc etc.); no Windows, Visual Studio or vcpkg needed.
set -euo pipefail
cd "$(dirname "$0")/.."
export XWIN_ARCH=x86,x86_64,aarch64   # 32-bit and ARM64 also need these SDK libraries
archs=("$@")
[ ${#archs[@]} -gt 0 ] || archs=(x86_64)
for arch in "${archs[@]}"; do
  target="${arch}-pc-windows-msvc"
  cargo xwin build --release --target "$target" --locked \
    -p pinshuo-tsf-dll -p pinshuo-tsf-proxy -p pinshuo-tsf-desktop-test
  out="dist/$arch"
  rm -rf "$out" && mkdir -p "$out"
  src="${CARGO_TARGET_DIR:-target}/$target/release"
  for f in pinshuo_tsf.dll pinshuo-proxy.exe desktop-test.exe fake-gateway.exe; do
    cp "$src/$f" "$out/"
  done
  echo "== $out"; ls -l "$out" | tail -n +2
done
