#!/bin/bash
# Builds and tests the native fcitx5 frontend in a container (Rust cdylib core + the thinnest C++ shell, decision 0020). The host only needs podman.
#
# Usage: frontends/fcitx5/tests/run-in-container.sh <target>
#   load     the two plugins load in-process in fcitx5: unix, tcp, address missing, address invalid, Gateway not listening; only one copy of the core in the process
#   pinyin   shell integration scenarios for pinyin input (tests/pinyin-harness.cpp): keys reach the core, preedit and candidate window are drawn correctly, commit, lifecycle, return to main thread; one process per scenario
#   voice    shell integration scenarios for voice (tests/voice-shell-harness.cpp): hotkey to SpeechPress/Release, result committed on the main thread, hotkey configuration, lifecycle; one process per scenario
#   shell    direct tests of the shell callback table (tests/shell-harness.cpp): timer accuracy, return to main thread, task ownership; needs the core built with the test-hooks feature
#   all      load + pinyin + voice + shell
#   package  builds three RPMs (common, pinyin, voice), checks contents and dependencies, installs as voice only, pinyin only and both, and loads the installed files with the test programs (tests/package-check.sh)
#   rust     Rust tests of the core (cargo test -p pinshuo-fcitx5-core)
# The old core and ui-interop targets were retired along with the C++ core: the framework-independent voice core and candidate card are covered by the Rust tests in frontends/core. See README.md.
#
# Environment variables:
#   PINSHUO_FCITX5_IMAGE        image name (default pinshuo-fcitx5-test)
#   PINSHUO_FCITX5_PREFIX       name prefix for all containers and volumes except the image (default pinshuo-fcitx5)
# Two phases: the build phase has network access (cargo downloads crates, cached in volume <prefix>-cargo); the test phase uses --network=none (tests only use unix sockets and loopback addresses).
# Source is mounted read-only at /src; build output is in volume <prefix>-work at /work, not on the host.
# Exit codes: 0 pass, 1 some failures (pinyin/load/shell run all scenarios and then summarize), 2 usage error or retired target.
set -euo pipefail

FRONTEND=$(cd "$(dirname "$0")/.." && pwd)
ROOT=$(cd "$FRONTEND/../.." && pwd)
IMAGE=${PINSHUO_FCITX5_IMAGE:-pinshuo-fcitx5-test}
PREFIX=${PINSHUO_FCITX5_PREFIX:-pinshuo-fcitx5}
WORK_VOLUME=$PREFIX-work
CARGO_VOLUME=$PREFIX-cargo

# Scenario names, matching kScenarios in the corresponding test program.
LOAD_MODES="unix tcp missing invalid down"
PINYIN_SCENARIOS="composing highlight-paging backspace-escape commit-backspace commit-settle modifiers unhandled click focus-out app-reset destroy switch-im settings-action lost-async gateway-down timeout log context context-off context-sensitive image-trigger image-off image-sensitive"
VOICE_SCENARIOS="hold-release tap cancel-esc during-composing pinyin-after-voice app-reset focus-out destroyed-before-event modifiers hotkey-env hotkey-invalid hotkey-live-change privacy continuous stop-keys"
SHELL_SCENARIOS="timer-fires timer-cancel poster-thread poster-many poster-ic-gone poster-detached field-kind text-before-cursor"

usage() { sed -n '2,/^set -euo/p' "$0" | sed '$d' | sed 's/^# \{0,1\}//'; }

build_image() {
    echo "[image] podman build $IMAGE"
    timeout 1800 podman build -t "$IMAGE" -f "$FRONTEND/Containerfile" "$FRONTEND" </dev/null
}

# run_in_container <name suffix> <network? yes|no> <command>
run_in_container() {
    local name=$PREFIX-$1-$$ network=() timeout_s=900
    [ "$2" = no ] && network=(--network=none) && timeout_s=600
    # timeout only kills the podman client; the container keeps running: on every exit path, remove only this container.
    trap "podman rm -f '$name' >/dev/null 2>&1 || true" RETURN
    timeout "$timeout_s" podman run --rm --name "$name" "${network[@]}" --security-opt label=disable \
        -v "$ROOT:/src:ro" -v "$WORK_VOLUME:/work" -v "$CARGO_VOLUME:/work/cargo" -e CARGO_HOME=/work/cargo \
        -w /src "$IMAGE" bash -c "$3" </dev/null
}

build_tests() { # build phase: network, Debug, with tests and test hooks.
    run_in_container build yes 'set -euo pipefail
cmake -S /src/frontends/fcitx5 -B /work/build -G Ninja -DCMAKE_BUILD_TYPE=Debug -DPINSHUO_BUILD_TESTS=ON
cmake --build /work/build --parallel'
}

# run_scenarios <label> <program> <scenarios...>: one process per scenario, failures do not stop the run immediately, summarized at the end.
scenario_loop() {
    local label=$1 program=$2
    shift 2
    cat <<LOOP
failed=0
for scenario in $*; do
    echo "== $label \$scenario"
    if ! timeout 120 /work/build/$program "\$scenario" /work/build; then
        echo "$label: scenario \$scenario FAILED" >&2
        failed=\$((failed + 1))
    fi
done
if [ "\$failed" -gt 0 ]; then
    echo "$label: \$failed scenario(s) failed" >&2
    exit 1
fi
echo "$label: all scenarios passed"
LOOP
}

run_load() { run_in_container load no "$(scenario_loop load load-harness $LOAD_MODES)"; }
run_pinyin() { run_in_container pinyin no "$(scenario_loop pinyin pinyin-harness $PINYIN_SCENARIOS)"; }
run_voice() { run_in_container voice no "$(scenario_loop voice voice-shell-harness $VOICE_SCENARIOS)"; }
run_shell() { run_in_container shell no "$(scenario_loop shell shell-harness $SHELL_SCENARIOS)"; }
run_rust() { run_in_container rust yes 'CARGO_TARGET_DIR=/work/cargo-target cargo test --locked -p pinshuo-fcitx5-core'; }
run_package() {
    # Build phase (network): Release, without tests or test hooks, laid out as an install into /usr; check phase (no network): install packages, run test programs.
    run_in_container pkg-build yes '/src/frontends/fcitx5/tests/package-check.sh build'
    run_in_container pkg-check no '/src/frontends/fcitx5/tests/package-check.sh check'
}

retired() {
    echo "$1:this target was retired along with the C++ core (decision 0020): the framework-independent core is now frontends/core (Rust), whose tests use cargo test -p pinshuo-frontend-core; integration of the UI helper process is covered by the tests of frontends/ui." >&2
    exit 2
}

case ${1:-} in
load) build_image; build_tests; run_load ;;
pinyin) build_image; build_tests; run_pinyin ;;
voice) build_image; build_tests; run_voice ;;
shell) build_image; build_tests; run_shell ;;
all)
    build_image; build_tests
    status=0
    run_load || status=1
    run_pinyin || status=1
    run_voice || status=1
    run_shell || status=1
    exit "$status"
    ;;
rust) build_image; run_rust ;;
package) build_image; run_package ;;
core | ui-interop) retired "$1" ;;
-h | --help) usage; exit 0 ;;
*) usage >&2; exit 2 ;;
esac
