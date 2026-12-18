#!/bin/bash
# Builds and tests the UI helper process in a container (Rust + cxx-qt + Qt 6). The host needs only podman; no Qt or Rust is installed.
#
# Usage: frontends/ui/tests/run-in-container.sh <target>
#   build   build only (cargo build)
#   test    build and run all tests (unit tests, UI protocol session tests in src/session_tests.rs; Qt uses the offscreen platform and software rendering)
#   overlay end-to-end overlay tests (src/overlay_tests.rs), in three parts: headless sway (two 1280x720 outputs, with layer-shell): capability report, following the cursor,
#           fallback position, second screen, not a normal window, focus unchanged; positions measured from pixels in a grim screenshot; Xvfb (X11, no window manager): position, bypassing the window
#           manager, focus; weston (no layer-shell): must honestly report overlay=false. Then, in weston (where the panel is the fallback normal window) and in sway
#           (layer-shell, a real pointer clicks ✕ and "打开设置…" (a UI label)), the tray is verified over an isolated D-Bus session: icon, native menu, clicking the icon opens and closes the status panel, live panel status
#   package     build the RPM (Fedora container), check what it installs, what it depends on, and that Qt is linked correctly (dynamically, with no GPL-only modules); install, remove, and leave nothing behind;
#               then install it in a clean Fedora container with the dependencies the package declares, and really start the helper
#   package-deb same as above, for DEB (a Debian 13 container and a clean Debian 13 container); plus a negative control: without qml6-module-qtquick the helper must fail to start
#   shots   run the session tests and the settings panel snapshot tests (settings_panel::snapshot_tests, output in target-shots/settings/), and copy the rendered PNGs to <repo>/frontends/ui/target-shots/ (for visual checks; git-ignored)
#
# Source is mounted read-only. Build output is in a named volume (pinshuo-ui-target; the environment variable PINSHUO_UI_TARGET_VOLUME can name another one, so parallel work uses its own), and the crates cache is in another volume (pinshuo-ui-cargo).
# cxx-qt-build writes .qmlls.ini into the source directory (for the editor's QML language service), which cannot be written under a read-only mount:
# create an empty one on the host first (it is git-ignored); it sees that the file exists and skips it.
# The build downloads crates, so it needs the network; running the tests does not (they use only unix sockets).
set -euo pipefail

UI=$(cd "$(dirname "$0")/.." && pwd)
ROOT=$(cd "$UI/../.." && pwd)
IMAGE=pinshuo-ui-probe

usage() {
    sed -n '2,14p' "$0" | sed 's/^# \{0,1\}//'
}

build_image() {
    # Cargo.lock is committed to the repository (this is an executable program); the container mounts it separately, as writable.
    touch "$UI/Cargo.lock" "$UI/.qmlls.ini"
    echo "[image] podman build $IMAGE"
    timeout 900 podman build -t "$IMAGE" -f "$UI/Containerfile" "$UI" </dev/null
}

run_in_container() {
    local extra=()
    if [ -n "${SHOTS_DIR:-}" ]; then extra=(-v "$SHOTS_DIR:/shots"); fi
    timeout 1800 podman run --rm --security-opt label=disable \
        -v "$ROOT:/src:ro" -v "$UI/Cargo.lock:/src/frontends/ui/Cargo.lock" \
        -v "${PINSHUO_UI_TARGET_VOLUME:-pinshuo-ui-target}:/work/target" -v pinshuo-ui-cargo:/work/cargo \
        "${extra[@]}" \
        -e CARGO_TARGET_DIR=/work/target -e CARGO_HOME=/work/cargo \
        -e QT_QPA_PLATFORM=offscreen -e QT_QUICK_BACKEND=software -e QT_FORCE_STDERR_LOGGING=1 \
        -w /src/frontends/ui "$IMAGE" bash -c "$1" </dev/null
}

case ${1:-} in
build)
    build_image
    run_in_container 'set -o pipefail; cargo build 2>&1 | grep -Ev "Wsfinae-incomplete|^warning: pinshuo-ui@" | tail -40'
    ;;
test)
    build_image
    run_in_container 'set -eo pipefail; cargo build 2>&1 | tail -3; timeout 400 cargo test -- --test-threads=1 2>&1 | grep -Ev "Wsfinae-incomplete|^warning: pinshuo-ui@|^\s+(\||[0-9]+ \|)|^\s*$" | tail -80'
    ;;
overlay)
    build_image
    run_in_container 'set -o pipefail; cargo build 2>&1 | tail -3 || exit $?
export XDG_RUNTIME_DIR=/tmp/xdg; mkdir -p $XDG_RUNTIME_DIR; chmod 700 $XDG_RUNTIME_DIR
export WLR_BACKENDS=headless WLR_LIBINPUT_NO_DEVICES=1 WLR_RENDERER=pixman WLR_HEADLESS_OUTPUTS=2
cat > /tmp/sway.conf <<CONF
output * bg #000000 solid_color
output HEADLESS-1 resolution 1280x720 position 0 0 scale 1
output HEADLESS-2 resolution 1280x720 position 1280 0 scale 1
CONF
# /usr/bin/sway has file capabilities, which an unprivileged container will not execute; copy it (the capabilities are not copied along).
cp /usr/bin/sway /tmp/sway-nocap
/tmp/sway-nocap -c /tmp/sway.conf >/tmp/sway.log 2>&1 &
for i in $(seq 1 100); do [ -S $XDG_RUNTIME_DIR/wayland-1 ] && ls $XDG_RUNTIME_DIR/sway-ipc.*.sock >/dev/null 2>&1 && break; sleep 0.1; done
[ -S $XDG_RUNTIME_DIR/wayland-1 ] || { echo "sway did not start:"; cat /tmp/sway.log; exit 1; }
export WAYLAND_DISPLAY=wayland-1 SWAYSOCK=$(ls $XDG_RUNTIME_DIR/sway-ipc.*.sock | head -n 1)
export QT_QPA_PLATFORM=wayland
# Headless sway has no input device: build a resident virtual pointer (tests/vptr); the tests use it to really click and drag.
mkdir -p /tmp/vptr; cp tests/vptr/* /tmp/vptr/; (cd /tmp/vptr
wayland-scanner client-header wlr-virtual-pointer-unstable-v1.xml wlr-virtual-pointer-unstable-v1-client-protocol.h
wayland-scanner private-code wlr-virtual-pointer-unstable-v1.xml wlr-virtual-pointer-unstable-v1-protocol.c
gcc -O1 -o vptr vptr.c wlr-virtual-pointer-unstable-v1-protocol.c $(pkg-config --cflags --libs wayland-client)) || { echo "virtual pointer failed to build"; exit 1; }
export PINSHUO_TEST_VPTR=/tmp/vptr/vptr
timeout 300 cargo test -- --ignored --test-threads=1 overlay_tests::overlay_ 2>&1 | grep -Ev "Wsfinae-incomplete|^warning: pinshuo-ui@|^\s+(\||[0-9]+ \|)|^\s*$|Detected locale|Qt depends on|If this causes|for more information" | tail -60
wayland_status=${PIPESTATUS[0]}
echo "== X11 (Xvfb, no window manager)"
export QT_QPA_PLATFORM=xcb; unset WAYLAND_DISPLAY
Xvfb :99 -screen 0 1280x720x24 -nolisten tcp >/tmp/xvfb.log 2>&1 &
for i in $(seq 1 50); do [ -S /tmp/.X11-unix/X99 ] && break; sleep 0.1; done
export DISPLAY=:99
timeout 200 cargo test -- --ignored --test-threads=1 overlay_tests::x11_ 2>&1 | grep -Ev "Wsfinae-incomplete|^warning: pinshuo-ui@|^\s+(\||[0-9]+ \|)|^\s*$|Detected locale|Qt depends on|If this causes|for more information" | tail -40
x11_status=${PIPESTATUS[0]}
echo "== compositor without layer-shell (weston)"
export QT_QPA_PLATFORM=wayland; unset DISPLAY
weston --backend=headless --width=1280 --height=720 --socket=wayland-2 --idle-time=0 >/tmp/weston.log 2>&1 &
for i in $(seq 1 50); do [ -S $XDG_RUNTIME_DIR/wayland-2 ] && break; sleep 0.2; done
export WAYLAND_DISPLAY=wayland-2
timeout 100 cargo test -- --ignored --test-threads=1 overlay_tests::no_overlay_ 2>&1 | grep -Ev "Wsfinae-incomplete|^warning: pinshuo-ui@|^\s+(\||[0-9]+ \|)|^\s*$|Detected locale|Qt depends on|If this causes|for more information|could not load cursor" | tail -20
weston_status=${PIPESTATUS[0]}
echo "== Wayland tray: icon, menu, status panel (no overlay in weston; the panel is the fallback normal window; separate D-Bus session)"
timeout 90 dbus-run-session -- cargo test --locked tray_tests::wayland_tray_ -- --ignored --test-threads=1 --skip real_pointer --nocapture 2>&1 | tail -45
tray_status=${PIPESTATUS[0]}
echo "== sway tray: status panel position in layer-shell, closing, and the settings entry (real pointer)"
export WAYLAND_DISPLAY=wayland-1
timeout 90 dbus-run-session -- cargo test --locked tray_tests::wayland_tray_ -- --ignored --test-threads=1 --nocapture 2>&1 | tail -45
tray_sway_status=${PIPESTATUS[0]}
[ "$wayland_status" -eq 0 ] && [ "$x11_status" -eq 0 ] && [ "$weston_status" -eq 0 ] && [ "$tray_status" -eq 0 ] && [ "$tray_sway_status" -eq 0 ]'
    ;;
shots)
    build_image
    SHOTS_DIR="$UI/target-shots"
    mkdir -p "$SHOTS_DIR"
    export SHOTS_DIR
    run_in_container 'export PINSHUO_UI_TEST_SHOTS=/shots; cargo build 2>&1 | tail -3; timeout 600 cargo test -- --test-threads=1 session_tests toolbar_tests settings_panel::snapshot_tests 2>&1 | grep -Ev "Wsfinae-incomplete|^warning: pinshuo-ui@|^\s+(\||[0-9]+ \|)|^\s*$" | tail -60'
    ;;
package|package-deb)
    # Two stages: build and check in the build container, with output going to a host temp directory; install and start it in a clean container. Needs the network (cargo downloads crates, and the clean container installs dependencies).
    kind=rpm; clean_image=registry.fedoraproject.org/fedora:45
    if [ "$1" = package-deb ]; then
        kind=deb; clean_image=docker.io/library/debian:stable-slim
        echo "[image] podman build pinshuo-ui-deb"
        timeout 1200 podman build -t pinshuo-ui-deb -f "$UI/Containerfile.debian" "$UI" </dev/null
        BUILD_IMAGE=pinshuo-ui-deb
    else
        build_image
        BUILD_IMAGE=$IMAGE
    fi
    touch "$UI/Cargo.lock" "$UI/.qmlls.ini"
    OUT=$(mktemp -d)
    trap 'rm -rf "$OUT"' EXIT
    chmod 777 "$OUT"
    timeout 2400 podman run --rm --security-opt label=disable \
        -v "$ROOT:/src:ro" -v "$UI/Cargo.lock:/src/frontends/ui/Cargo.lock" -v "$OUT:/out" \
        -v "pinshuo-ui-target-$kind:/work/target" -v pinshuo-ui-cargo:/work/cargo \
        -e CARGO_HOME=/work/cargo -w /src/frontends/ui "$BUILD_IMAGE" bash /src/frontends/ui/tests/package-check.sh "$kind" </dev/null
    echo "== clean system ($clean_image)"
    timeout 1200 podman run --rm --security-opt label=disable \
        -v "$ROOT:/src:ro" -v "$OUT:/out:ro" "$clean_image" \
        bash -c "mkdir -p /work && bash /src/frontends/ui/tests/package-install-check.sh $kind" </dev/null
    ;;
-h|--help)
    usage
    ;;
*)
    usage >&2
    exit 2
    ;;
esac
