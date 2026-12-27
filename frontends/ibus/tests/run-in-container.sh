#!/usr/bin/env bash
# IBus frontend tests: built in the container (Rust); each scenario starts a temporary ibus-daemon and a fake Gateway, and runs against the real engine process.
# Usage: frontends/ibus/tests/run-in-container.sh [engine|unit|scenarios|package|package-deb]
#   engine       unit tests (including the FFI layout check) plus all scenarios (default)
#   unit         unit tests only
#   scenarios    build and run all scenarios only, without unit tests (use it when checking a deliberately broken change, to expose problems at the scenario layer on their own)
#   package      build three RPMs (common, pinyin, voice), check contents and dependencies, install as voice only, pinyin only, and both,
#                then have ibus-daemon run the scenarios with the installed components and engine (see tests/package-check.sh)
#   package-deb  same, as DEB, in a Debian container (see tests/package-deb.sh)
# Environment variable PINSHUO_TEST_PREFIX (default pinshuo-ibus): name prefix for the image, containers and cache volumes. Use a different one while another session is running so they do not interfere.
# Exit codes: 0 if all pass, 1 if any fail (all scenarios run before returning); a container or build failure returns the corresponding non-zero code.
set -euo pipefail
FRONTEND=$(cd "$(dirname "$0")/.." && pwd)
ROOT=$(cd "$FRONTEND/../.." && pwd)
PREFIX=${PINSHUO_TEST_PREFIX:-pinshuo-ibus}
IMAGE=$PREFIX-test
# cargo download cache and build output live in volumes: the source directory is mounted read-only into the container, and the host target directory is left untouched.
VOLUMES=(-v "$PREFIX-cargo:/cargo" -v "$PREFIX-target:/target" -e CARGO_HOME=/cargo -e CARGO_TARGET_DIR=/target)

# Scenario names; must match ALL in tests/harness/scenarios.rs.
SCENARIOS="voice-hold-release voice-pass-through voice-continuous voice-stop-key voice-tap voice-cancel pinyin-compose pinyin-blocks-voice focus-out shared-session pinyin-during-voice-stream voice-ui-panel voice-choice-keys voice-choice-esc voice-choice-ui toolbar-engine toolbar-voice-engine toolbar-disable toolbar-unsupported"

if [ "${1:-engine}" = package-deb ]; then
    exec bash "$FRONTEND/tests/package-deb.sh"
fi

echo "[image] podman build $IMAGE"
timeout 1500 podman build -t "$IMAGE" -f "$FRONTEND/Containerfile" "$FRONTEND" </dev/null

# The build downloads crates over the network (cached in a volume); the tests afterwards run with --network=none: gRPC uses only the unix socket.
build() { # build <cargo args...>
    timeout 1800 podman run --rm --name "$PREFIX-build" --security-opt label=disable \
        -v "$ROOT:/src:ro" "${VOLUMES[@]}" -w /src "$IMAGE" cargo "$@" </dev/null
}

case ${1:-engine} in
engine | unit | scenarios)
    echo "[build] cargo build"
    build build --locked -p pinshuo-ibus --bins --examples
    if [ "${1:-engine}" != scenarios ]; then
        echo "[unit] cargo test --lib"
        build test --locked -p pinshuo-ibus --lib
    fi
    [ "${1:-engine}" = unit ] && exit 0
    ;;
package)
    timeout 1800 podman run --rm --name "$PREFIX-package" --network=none --security-opt label=disable \
        -v "$ROOT:/src:ro" "${VOLUMES[@]}" -w /src "$IMAGE" /src/frontends/ibus/tests/package-check.sh </dev/null
    exit $?
    ;;
*)
    echo "usage: run-in-container.sh [engine|unit|scenarios|package|package-deb]" >&2
    exit 2
    ;;
esac

timeout 900 podman run --rm --name "$PREFIX-engine" --network=none --security-opt label=disable \
    -v "$ROOT:/src:ro" "${VOLUMES[@]}" -w /src "$IMAGE" bash -c '
set -euo pipefail
ENGINE=/target/debug/ibus-engine-pinshuo
HARNESS=/target/debug/examples/ibus-harness
mkdir -p /work/home /work/run /usr/share/ibus/component
chmod 700 /work/run
# Component files: the engine path in the template is replaced with the built one; the icon comes from the source tree.
for name in pinshuo pinshuo-voice; do
    sed -e "s|@PINSHUO_ENGINE_EXEC@|$ENGINE|" -e "s|@PINSHUO_ICON@|/src/frontends/ibus/icons/pinshuo.svg|" \
        /src/frontends/ibus/src/$name.xml.in >/usr/share/ibus/component/$name.xml
done
dbus-uuidgen --ensure
export HOME=/work/home XDG_CONFIG_HOME=/work/home/.config XDG_RUNTIME_DIR=/work/run
export PINSHUO_GATEWAY_ADDR=unix:/work/gw.sock
unset PINSHUO_VOICE_KEY
failed=0
for scenario in '"$SCENARIOS"'; do
    echo "== ibus-harness $scenario"
    rm -f /work/gw.sock
    if ! timeout 120 dbus-run-session -- bash -c "
        ibus-daemon --replace --panel disable --xim=false >/work/daemon-$scenario.log 2>&1 &
        for i in \$(seq 1 100); do ibus list-engine 2>/dev/null | grep -q pinshuo-voice && break; sleep 0.1; done
        $HARNESS $scenario /work/gw.sock
    "; then
        echo "ibus: scenario $scenario FAILED" >&2
        failed=$((failed + 1))
    fi
done
if [ "$failed" -gt 0 ]; then
    echo "ibus: $failed scenario(s) failed" >&2
    exit 1
fi
echo "ibus: all scenarios passed"
' </dev/null
