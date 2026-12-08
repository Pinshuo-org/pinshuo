#!/usr/bin/env bash
# IBus 前端的测试:容器里构建(Rust),每个场景起一个临时的 ibus-daemon 和一个假 Gateway,用真实引擎进程跑。
# 用法: frontends/ibus/tests/run-in-container.sh [engine|unit|scenarios|package|package-deb]
#   engine       单元测试(含 FFI 布局核对)加全部场景(默认)
#   unit         只跑单元测试
#   scenarios    只构建并跑全部场景,不跑单元测试(验证"故意改坏"时,让场景层单独暴露问题用)
#   package      构建三个 RPM(common、pinyin、voice),检查内容和依赖,按只装语音、只装拼音、都装安装,
#                让 ibus-daemon 用装好的组件和引擎跑场景(见 tests/package-check.sh)
#   package-deb  同上,DEB,在 Debian 容器里(见 tests/package-deb.sh)
# 环境变量 PINSHUO_TEST_PREFIX(默认 pinshuo-ibus):镜像、容器和缓存卷的名字前缀。同时有别的会话在跑时换一个,互不干扰。
# 退出码:全部通过 0,有失败 1(跑完全部场景再返回);容器或构建失败返回对应的非零码。
set -euo pipefail
FRONTEND=$(cd "$(dirname "$0")/.." && pwd)
ROOT=$(cd "$FRONTEND/../.." && pwd)
PREFIX=${PINSHUO_TEST_PREFIX:-pinshuo-ibus}
IMAGE=$PREFIX-test
# cargo 的下载缓存和构建产物放在卷里:源码目录以只读挂进容器,宿主的 target 目录也不被污染。
VOLUMES=(-v "$PREFIX-cargo:/cargo" -v "$PREFIX-target:/target" -e CARGO_HOME=/cargo -e CARGO_TARGET_DIR=/target)

# 场景名,与 tests/harness/scenarios.rs 的 ALL 一致。
SCENARIOS="voice-hold-release voice-pass-through voice-tap voice-cancel pinyin-compose pinyin-blocks-voice focus-out shared-session pinyin-during-voice-stream voice-ui-panel voice-choice-keys voice-choice-esc voice-choice-ui toolbar-engine toolbar-voice-engine toolbar-disable toolbar-unsupported"

if [ "${1:-engine}" = package-deb ]; then
    exec bash "$FRONTEND/tests/package-deb.sh"
fi

echo "[image] podman build $IMAGE"
timeout 1500 podman build -t "$IMAGE" -f "$FRONTEND/Containerfile" "$FRONTEND" </dev/null

# 构建要联网下载 crate(缓存在卷里);之后的测试在 --network=none 里跑:gRPC 只走 unix socket。
build() { # build <cargo 参数...>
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
# 组件文件:模板里的引擎路径换成构建出来的,图标用源码里的。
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
