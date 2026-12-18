#!/bin/bash
# Runs in a clean container (only the distribution's base system; no development packages, no Rust, no Qt): installs the release package in /out and lets the package manager fill in the runtime from the dependencies the package declares,
# then really starts the helper to confirm the dependencies are enough. Called by run-in-container.sh package and package-deb.
# No set -e: each failed check is recorded and the script carries on, with a summary at the end.
set -uo pipefail

KIND=${1:?usage: package-install-check.sh <rpm|deb>}
failed=0
check() { # check <0 means pass> <description>
    if [ "$1" -eq 0 ]; then echo "PASS $2"; else echo "FAIL $2"; failed=$((failed + 1)); fi
}

PKG=$(ls /out/pinshuo-ui*."$KIND")
case $KIND in
rpm) dnf -y install "$PKG" >/work/install.log 2>&1 ;;
deb)
    apt-get update -qq >/dev/null 2>&1
    DEBIAN_FRONTEND=noninteractive apt-get install -y --no-install-recommends "$PKG" >/work/install.log 2>&1
    ;;
esac
check $? "the package installs on a clean system with its declared dependencies only"
[ $? -eq 0 ] || tail -20 /work/install.log
check $([ -x /usr/bin/pinshuo-ui ]; echo $?) "the executable is installed"
missing=$(ldd /usr/bin/pinshuo-ui | grep "not found" || true)
[ -z "$missing" ]; check $? "every shared library resolves after installing the dependencies"
/usr/bin/pinshuo-ui --version | grep -qx "pinshuo-ui 0.1.0"; check $? "--version runs"

export XDG_RUNTIME_DIR=/tmp/xdg
mkdir -p "$XDG_RUNTIME_DIR" && chmod 700 "$XDG_RUNTIME_DIR"

# Start it: offscreen platform (starts without a display server). The socket appears, the process stays alive, and the log has no QML loading error.
start_helper() { # start_helper <log> [environment variables...]
    local log=$1; shift
    rm -f "$XDG_RUNTIME_DIR/pinshuo-ui.sock"
    env QT_QPA_PLATFORM=offscreen QT_QUICK_BACKEND=software "$@" /usr/bin/pinshuo-ui >"$log" 2>&1 &
    HELPER=$!
    for _ in $(seq 1 50); do [ -S "$XDG_RUNTIME_DIR/pinshuo-ui.sock" ] && break; sleep 0.1; done
}
start_helper /work/run.log PINSHUO_UI_SNAPSHOT_DIR=/work PINSHUO_UI_SNAPSHOT_MS=0
sleep 1
kill -0 "$HELPER" 2>/dev/null; check $? "the helper starts and keeps running"
check $([ -S "$XDG_RUNTIME_DIR/pinshuo-ui.sock" ]; echo $?) "it listens on the UI socket"
! grep -qi "module .* is not installed\|qml.*error\|Failed to load\|Cannot load\|could not find\|Qt Labs Platform requires Qt Widgets" /work/run.log; check $? "the log has no QML or plugin loading error"
test -s /work/tray-state.json; check $? "the installed helper renders the tray state"
grep -q "覆盖层模式" /work/run.log; check $? "it reports the overlay mode it chose"
kill "$HELPER" 2>/dev/null; wait "$HELPER" 2>/dev/null

# The Wayland platform plugin is installed: there is no compositor, so the connection fails, but the message must be "cannot connect to the display server", not "cannot find the platform plugin".
rm -f "$XDG_RUNTIME_DIR/pinshuo-ui.sock"
env QT_FORCE_STDERR_LOGGING=1 QT_QPA_PLATFORM=wayland WAYLAND_DISPLAY=none-here timeout 10 /usr/bin/pinshuo-ui >/work/wayland.log 2>&1
# If installed, Qt says it found the plugin but cannot initialize it (no compositor); if not, Qt says it cannot find it.
! grep -q "Could not find the Qt platform plugin" /work/wayland.log; check $? "the Qt Wayland platform plugin is installed (Qt finds it)"
grep -q "Failed to create wl_display" /work/wayland.log; check $? "and it got as far as looking for a compositor"

# Negative control: remove a runtime dependency that ELF cannot see; the helper's log must then report that QtQuick is missing (this proves the qml6-module-qtquick dependency is really needed,
# and also proves that the "no QML loading error in the log" check above can fail). The helper does not exit after a QML loading failure, so the log is checked, not the process.
if [ "$KIND" = deb ]; then
    dpkg -r --force-depends qml6-module-qtquick >/work/neg.log 2>&1
    start_helper /work/neg-run.log
    sleep 1
    kill "$HELPER" 2>/dev/null; wait "$HELPER" 2>/dev/null
    grep -qi "module .*QtQuick.* is not installed" /work/neg-run.log; check $? "without qml6-module-qtquick the log reports that QtQuick is not installed"
    grep -qi "module .* is not installed\|qml.*error\|Failed to load\|Cannot load\|could not find" /work/neg-run.log; check $? "and the loading-error check used above would have caught it"
fi

if [ "$failed" -gt 0 ]; then echo "install($KIND): $failed check(s) FAILED" >&2; exit 1; fi
echo "install($KIND): all checks passed"
