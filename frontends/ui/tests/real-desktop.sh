#!/bin/bash
# Verifies the overlay in your running KDE Plasma (Wayland) session: only the build runs in the container; the tests run directly on the host,
# with the real KWin. It briefly shows the card and voice panel on screen, for about one minute. It changes no settings and does not click or type.
#
# Usage: frontends/ui/tests/real-desktop.sh [output directory]
#   The output directory defaults to /tmp/pinshuo-real (it holds the two built executables and the logs).
# Needs: on the host, the Qt 6 runtime and layer-shell-qt (shipped with the KDE desktop), kscreen-doctor, busctl, dbus-monitor.
# Also: the WAYLAND_DEBUG=client log is written to <output directory>/wayland.log (used to measure input region requests and commit times).
#
# It disturbs the UI you are using, so it refuses to run by default; UI tests are run in the container (run-in-container.sh).
# It runs only after the user explicitly agrees, with PINSHUO_ALLOW_REAL_DESKTOP=1 set.
set -euo pipefail

[ "${PINSHUO_ALLOW_REAL_DESKTOP:-}" = 1 ] || {
    echo "Refusing to run: this script shows cards and panels on the desktop you are using, and disturbs the current UI." >&2
    echo "Run UI tests with frontends/ui/tests/run-in-container.sh test|shots|overlay." >&2
    echo "Run it only after the user explicitly agrees: PINSHUO_ALLOW_REAL_DESKTOP=1 $0" >&2
    exit 2
}

UI=$(cd "$(dirname "$0")/.." && pwd)
OUT=${1:-/tmp/pinshuo-real}
mkdir -p "$OUT/debug"

[ "${XDG_SESSION_TYPE:-}" = wayland ] && [ "${XDG_CURRENT_DESKTOP:-}" = KDE ] || { echo "Needs a KDE Wayland session (XDG_SESSION_TYPE=${XDG_SESSION_TYPE:-} XDG_CURRENT_DESKTOP=${XDG_CURRENT_DESKTOP:-})"; exit 2; }

# Build in the container first (reusing run-in-container.sh's volumes), then copy the two executables out.
"$UI/tests/run-in-container.sh" build
timeout 1800 podman run --rm --security-opt label=disable \
    -v "$UI/../..:/src:ro" -v "$UI/Cargo.lock:/src/frontends/ui/Cargo.lock" \
    -v pinshuo-ui-target:/work/target -v pinshuo-ui-cargo:/work/cargo -v "$OUT:/out:Z" \
    -e CARGO_TARGET_DIR=/work/target -e CARGO_HOME=/work/cargo -w /src/frontends/ui pinshuo-ui-probe bash -c '
set -e
cargo build 2>&1 | tail -1
test_exe=$(cargo test --no-run --message-format=json 2>/dev/null | grep "\"executable\"" | grep -o "\"executable\":\"[^\"]*\"" | head -n 1 | cut -d\" -f4)
cp /work/target/debug/pinshuo-ui /out/debug/pinshuo-ui
cp "$test_exe" /out/tests-bin
chmod 755 /out/debug/pinshuo-ui /out/tests-bin' </dev/null

cd "$OUT"
export CARGO_TARGET_DIR="$OUT" PINSHUO_REAL_SENT_LOG=1 WAYLAND_DEBUG=client PINSHUO_UI_TEST_ALLOW_HOST=1
unset QT_QPA_PLATFORM
status=0
./tests-bin --ignored --test-threads=1 --nocapture ${PINSHUO_REAL_FILTER:-real_tests::} >"$OUT/real.log" 2>"$OUT/wayland.log" || status=$?
echo "test exit code $status; summary:"
grep -E "^test |^outputs:|: (below|flip|clamp) ->|window \(|test result" "$OUT/real.log" || true
exit $status
