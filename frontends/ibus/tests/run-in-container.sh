#!/usr/bin/env bash
# IBus 前端的测试:容器里构建,每个场景起一个临时的 ibus-daemon 和一个假 Gateway,用真实引擎进程跑。
# 用法: frontends/ibus/tests/run-in-container.sh [engine|package]
#   engine   引擎的场景(默认)
#   package  构建三个 RPM(common、pinyin、voice),检查内容和依赖,按只装语音、只装拼音、都装安装,
#            让 ibus-daemon 用装好的组件和引擎跑场景(见 tests/package-check.sh)
# 退出码:全部通过 0,有失败 1(跑完全部场景再返回);容器或构建失败返回对应的非零码。
set -euo pipefail
FRONTEND=$(cd "$(dirname "$0")/.." && pwd)
ROOT=$(cd "$FRONTEND/../.." && pwd)
IMAGE=pinshuo-ibus-test

# ibus-harness 的场景名,与 tests/ibus-harness.cpp 的 kScenarios 一致。
SCENARIOS="voice-hold-release voice-pass-through voice-tap voice-cancel pinyin-compose pinyin-blocks-voice focus-out shared-session voice-ui-panel voice-choice-keys voice-choice-esc voice-choice-ui toolbar-engine toolbar-voice-engine toolbar-disable toolbar-unsupported"

echo "[image] podman build $IMAGE"
timeout 900 podman build -t "$IMAGE" -f "$FRONTEND/Containerfile" "$FRONTEND" </dev/null

case ${1:-engine} in
engine) ;;
package)
    timeout 1200 podman run --rm --network=none --security-opt label=disable \
        -v "$ROOT:/src:ro" -w /src "$IMAGE" /src/frontends/ibus/tests/package-check.sh </dev/null
    exit $?
    ;;
*)
    echo "usage: run-in-container.sh [engine|package]" >&2
    exit 2
    ;;
esac

# --network=none:gRPC 只走 unix socket。</dev/null:不读标准输入。
timeout 900 podman run --rm --network=none --security-opt label=disable \
    -v "$ROOT:/src:ro" -w /src "$IMAGE" bash -c '
set -euo pipefail
cmake -S /src/frontends/ibus -B /work/build -G Ninja -DCMAKE_BUILD_TYPE=Debug
cmake --build /work/build --parallel
mkdir -p /work/home /work/run /usr/share/ibus/component
chmod 700 /work/run
cp /work/build/component/pinshuo.xml /work/build/component/pinshuo-voice.xml /usr/share/ibus/component/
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
        /work/build/ibus-harness $scenario /work/gw.sock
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
