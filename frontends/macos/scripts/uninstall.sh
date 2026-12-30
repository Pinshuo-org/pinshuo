#!/usr/bin/env bash
# Removes Pinshuo.app: disables its input sources for this user, stops the server and deletes the bundle from ~/Library/Input Methods and, with
# --system (asks for the administrator password), from /Library/Input Methods where the package installs it. Containers and settings are kept;
# the container setup script has its own uninstall.
set -euo pipefail
system=0
[ "${1:-}" = "--system" ] && system=1
for app in "$HOME/Library/Input Methods/Pinshuo.app" "/Library/Input Methods/Pinshuo.app"; do
  if [ -x "$app/Contents/MacOS/pinshuo-macos" ]; then
    "$app/Contents/MacOS/pinshuo-macos" --disable || true
    break
  fi
done
pkill -x pinshuo-macos 2>/dev/null || true
rm -rf "$HOME/Library/Input Methods/Pinshuo.app"
pkill -x pinshuo-ui 2>/dev/null || true
rm -f "$HOME/Library/Application Support/pinshuo/bin/pinshuo-ui"
if [ "$system" = 1 ]; then
  sudo rm -rf "/Library/Input Methods/Pinshuo.app"
  sudo pkgutil --forget com.hagicode.inputmethod.Pinshuo.app 2>/dev/null || true
elif [ -d "/Library/Input Methods/Pinshuo.app" ]; then
  echo "uninstall.sh: /Library/Input Methods/Pinshuo.app is still there; run with --system to remove it" >&2
fi
