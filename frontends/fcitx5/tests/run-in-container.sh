#!/bin/bash
# 在容器里运行原生 fcitx5 前端的一个测试目标。宿主只需要 podman,不装任何开发包。
#
# 改写自 newbe-mono/repos/taijie-ime 提交 c748d01 的 tests/run-in-container.sh(原路径同名)。
# 保留:目标模式、跳过即失败的规则、宿主只需 podman。
# 改动:镜像是 pinshuo-fcitx5-test(frontends/fcitx5/Containerfile);构建用 CMake + gRPC;源码只读挂载,
# 构建和测试都在容器内的 /work 里进行,构建产物不落到宿主。
#
# 用法:frontends/fcitx5/tests/run-in-container.sh <目标>
#   load     插件在进程内 fcitx5 中加载,读取 PINSHUO_GATEWAY_ADDR,并向假 Gateway 发起一次能力查询
#   pinyin   拼音输入:每个场景一个进程(进程内 fcitx5 + 假输入框 + 假 Gateway),任一场景失败则退出 1
#   voice    语音输入(F2):每个场景一个进程,覆盖右 Shift 默认热键、SessionEvents 草稿/上屏、取消与互斥
#   core     语音核心(不含 fcitx5,决策 0004):假适配层 + 真 gRPC 假 Gateway,每个场景一个进程
#   package  构建三个 RPM(common、pinyin、voice),检查内容和依赖,按只装语音、只装拼音、都装安装并用测试程序加载装好的文件
set -euo pipefail

FRONTEND=$(cd "$(dirname "$0")/.." && pwd)
ROOT=$(cd "$FRONTEND/../.." && pwd)
IMAGE=pinshuo-fcitx5-test

# pinyin-harness 的场景名,与 tests/pinyin-harness.cpp 的 kScenarios 一致。
PINYIN_SCENARIOS="composing highlight paging space space-paged digit partial backspace escape unhandled keys unavailable transport gateway-down timeout lost focus-out app-reset destroy click enter unknown-session lost-composing switch-im log invalid-address"
# voice-core-harness 的场景名,与 tests/voice-core-harness.cpp 的 kScenarios 一致。
CORE_SCENARIOS="hold-release tap composing-blocks press-fails cancel-esc destroyed-before-event shared-session lease-shared voice-active-mirror stale-stream hint-invalidated-by-pinyin ui-shown ui-failed ui-timeout ui-link-lost ui-no-overlay ui-preview ui-version-mismatch ui-absent ui-cancel ui-hint ui-owner-hide ui-launch"
# voice-harness 的场景名,与 tests/voice-harness.cpp 的 kScenarios 一致。
VOICE_SCENARIOS="hold-release tap no-speech cancel-esc during-composing pinyin-after-voice alt-hotkey speech-error speech-error-tap speech-error-event composition-lost-event ime-inactive voice-only ui-panel"

usage() {
    cat <<'USAGE'
用法: frontends/fcitx5/tests/run-in-container.sh <目标>

目标:
  load     插件加载、地址解析和一次能力查询(见 tests/plugin-load-harness.cpp)
  pinyin   拼音输入的 26 个场景(见 tests/pinyin-harness.cpp);每个场景限时 120 秒
  voice    语音输入的 14 个场景(见 tests/voice-harness.cpp);每个场景限时 120 秒
  package  构建 RPM 并检查和安装(见 tests/package-check.sh);只构建不跑测试场景
  core     语音核心的 23 个场景(见 tests/voice-core-harness.cpp,不含 fcitx5);每个场景限时 120 秒

退出码:load、pinyin、voice、core 通过返回 0,有失败返回 1(pinyin/voice/core 会跑完全部场景再返回);
用法错误返回 2。
USAGE
}

build_image() {
    # 镜像层有缓存:没改 Containerfile 时只是快速检查。首次构建要下载 Fedora 包,所以超时给得长。
    echo "[image] podman build $IMAGE"
    timeout 900 podman build -t "$IMAGE" -f "$FRONTEND/Containerfile" "$FRONTEND" </dev/null
}

run_in_container() {
    # --network=none:测试不需要网络(gRPC 只走 unix socket 和回环地址)。</dev/null:不读标准输入。
    timeout 600 podman run --rm --network=none --security-opt label=disable \
        -v "$ROOT:/src:ro" -w /src "$IMAGE" bash -c "$1" </dev/null
}

configure_and_build() {
    # 构建在容器内的 /work/build 进行,不碰宿主的 build/ 或 target/。
    cat <<'BUILD'
set -euo pipefail
cmake -S /src/frontends/fcitx5 -B /work/build -G Ninja -DCMAKE_BUILD_TYPE=Debug
cmake --build /work/build --parallel
cd /work/build
BUILD
}

run_load() {
    build_image
    # 每个模式单独一个进程(每个进程一个 fcitx5 实例)。遇到第一个失败就停止,并把它的退出码原样返回。
    run_in_container "$(configure_and_build)
for mode in parse unix tcp missing invalid; do
    echo \"== plugin-load-harness \$mode\"
    timeout 120 ./plugin-load-harness \"\$mode\" /work/build
done
echo 'load: all modes passed'
"
}

run_pinyin() {
    build_image
    # 每个场景单独一个进程。失败不立刻停止:跑完全部场景,汇总失败,最后返回 1。
    run_in_container "$(configure_and_build)
failed=0
for scenario in $PINYIN_SCENARIOS; do
    echo \"== pinyin-harness \$scenario\"
    if ! timeout 120 ./pinyin-harness \"\$scenario\" /work/build; then
        echo \"pinyin: scenario \$scenario FAILED\" >&2
        failed=\$((failed + 1))
    fi
done
if [ \"\$failed\" -gt 0 ]; then
    echo \"pinyin: \$failed scenario(s) failed\" >&2
    exit 1
fi
echo 'pinyin: all scenarios passed'
"
}

run_voice() {
    build_image
    run_in_container "$(configure_and_build)
failed=0
for scenario in $VOICE_SCENARIOS; do
    echo \"== voice-harness \$scenario\"
    if ! timeout 120 ./voice-harness \"\$scenario\" /work/build; then
        echo \"voice: scenario \$scenario FAILED\" >&2
        failed=\$((failed + 1))
    fi
done
if [ \"\$failed\" -gt 0 ]; then
    echo \"voice: \$failed scenario(s) failed\" >&2
    exit 1
fi
echo 'voice: all scenarios passed'
"
}

run_core() {
    build_image
    run_in_container "$(configure_and_build)
failed=0
for scenario in $CORE_SCENARIOS; do
    echo \"== voice-core-harness \$scenario\"
    if ! timeout 120 ./common/voice-core-harness \"\$scenario\"; then
        echo \"core: scenario \$scenario FAILED\" >&2
        failed=\$((failed + 1))
    fi
done
if [ \"\$failed\" -gt 0 ]; then
    echo \"core: \$failed scenario(s) failed\" >&2
    exit 1
fi
echo 'core: all scenarios passed'
"
}

run_package() {
    build_image
    # 构建在 /work/pkg(Release,装到 /usr),RPM 就在那里;检查脚本在 /src(只读挂载)里。
    run_in_container "/src/frontends/fcitx5/tests/package-check.sh"
}

case ${1:-} in
package)
    run_package
    ;;
load)
    run_load
    ;;
pinyin)
    run_pinyin
    ;;
voice)
    run_voice
    ;;
core)
    run_core
    ;;
-h|--help)
    usage
    exit 0
    ;;
*)
    usage >&2
    exit 2
    ;;
esac
