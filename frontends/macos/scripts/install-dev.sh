#!/usr/bin/env bash
# Developer install on this Mac: builds Pinshuo.app for this machine's architecture, copies it to ~/Library/Input Methods, restarts the server and
# registers it. No package, no root. Undo with scripts/uninstall.sh.
set -euo pipefail
here="$(cd "$(dirname "$0")/.." && pwd)"
case "$(uname -m)" in
  arm64) arch=arm64 ;;
  x86_64) arch=x86_64 ;;
  *) echo "install-dev.sh: unknown machine $(uname -m)" >&2; exit 1 ;;
esac
"$here/scripts/bundle.sh" --arch "$arch" --out "$here/dist"
dest="$HOME/Library/Input Methods"
mkdir -p "$dest"
pkill -x pinshuo-macos 2>/dev/null || true
rm -rf "$dest/Pinshuo.app"
cp -R "$here/dist/Pinshuo.app" "$dest/"
"$dest/Pinshuo.app/Contents/MacOS/pinshuo-macos" --register "$dest/Pinshuo.app"
# The settings panel is the Qt helper (frontends/ui). It links the Homebrew Qt of this Mac, so it is not part of Pinshuo.app or the package.
qmake="$(command -v qmake6 || true)"
if [ -n "$qmake" ]; then
  (cd "$here/../ui" && QMAKE="$qmake" cargo build --release --locked)
  bin="$HOME/Library/Application Support/pinshuo/bin"
  mkdir -p "$bin"
  pkill -x pinshuo-ui 2>/dev/null || true
  cp -f "$here/../ui/target/release/pinshuo-ui" "$bin/pinshuo-ui"
else
  echo "Settings panel not installed: it needs Qt 6 (brew install qtbase qtdeclarative), then run this again."
fi
echo "Installed to $dest/Pinshuo.app. Switch to Pinshuo Pinyin in the input menu; log: ~/Library/Logs/Pinshuo/pinshuo-macos.log"
