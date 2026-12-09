#!/bin/bash
# 在容器里构建和测试原生 fcitx5 前端(Rust cdylib 核心 + 最薄的 C++ 壳,决策 0020)。宿主只需要 podman。
#
# 用法:frontends/fcitx5/tests/run-in-container.sh <目标>
#   load     两个插件在进程内 fcitx5 里加载:unix、tcp、地址缺失、地址无效、Gateway 不在;进程里只有一份核心
#   pinyin   拼音输入的壳集成场景(tests/pinyin-harness.cpp):按键进核心、预编辑和候选窗画对、上屏、生命周期、回主线程;每个场景一个进程
#   voice    语音的壳集成场景(tests/voice-shell-harness.cpp):热键到 SpeechPress/Release、结果回主线程上屏、热键配置、生命周期;每个场景一个进程
#   shell    壳回调表的直接测试(tests/shell-harness.cpp):定时器精度、回主线程、任务所有权;需要核心带 test-hooks 特性
#   all      load + pinyin + voice + shell
#   package  构建三个 RPM(common、pinyin、voice),检查内容和依赖,按只装语音、只装拼音、都装安装并用测试程序加载装好的文件(tests/package-check.sh)
#   rust     核心的 Rust 测试(cargo test -p pinshuo-fcitx5-core)
# core、ui-interop 两个旧目标已随 C++ 核心退役:框架无关的语音核心和候选卡片由 frontends/core 的 Rust 测试覆盖。见 README.md。
#
# 环境变量:
#   PINSHUO_FCITX5_IMAGE        镜像名(默认 pinshuo-fcitx5-test)
#   PINSHUO_FCITX5_PREFIX       镜像之外所有容器和卷的名字前缀(默认 pinshuo-fcitx5)
# 两个阶段:构建阶段联网(cargo 下载 crate,缓存在卷 <前缀>-cargo 里),测试阶段 --network=none(测试只走 unix socket 和回环地址)。
# 源码只读挂载到 /src,构建产物在卷 <前缀>-work 的 /work 里,不落到宿主。
# 退出码:0 通过,1 有失败(pinyin/load/shell 跑完全部场景再汇总),2 用法错误或目标已退役。
set -euo pipefail

FRONTEND=$(cd "$(dirname "$0")/.." && pwd)
ROOT=$(cd "$FRONTEND/../.." && pwd)
IMAGE=${PINSHUO_FCITX5_IMAGE:-pinshuo-fcitx5-test}
PREFIX=${PINSHUO_FCITX5_PREFIX:-pinshuo-fcitx5}
WORK_VOLUME=$PREFIX-work
CARGO_VOLUME=$PREFIX-cargo

# 场景名,与对应测试程序里的 kScenarios 一致。
LOAD_MODES="unix tcp missing invalid down"
PINYIN_SCENARIOS="composing highlight-paging backspace-escape modifiers unhandled click focus-out app-reset destroy switch-im settings-action lost-async gateway-down timeout log context context-off context-sensitive"
VOICE_SCENARIOS="hold-release tap cancel-esc during-composing pinyin-after-voice app-reset focus-out destroyed-before-event modifiers hotkey-env hotkey-invalid hotkey-live-change privacy"
SHELL_SCENARIOS="timer-fires timer-cancel poster-thread poster-many poster-ic-gone poster-detached"

usage() { sed -n '2,/^set -euo/p' "$0" | sed '$d' | sed 's/^# \{0,1\}//'; }

build_image() {
    echo "[image] podman build $IMAGE"
    timeout 1800 podman build -t "$IMAGE" -f "$FRONTEND/Containerfile" "$FRONTEND" </dev/null
}

# run_in_container <名字后缀> <联网? yes|no> <命令>
run_in_container() {
    local name=$PREFIX-$1-$$ network=() timeout_s=900
    [ "$2" = no ] && network=(--network=none) && timeout_s=600
    # timeout 只杀 podman 客户端,容器还在跑:出口都清掉自己这一个容器。
    trap "podman rm -f '$name' >/dev/null 2>&1 || true" RETURN
    timeout "$timeout_s" podman run --rm --name "$name" "${network[@]}" --security-opt label=disable \
        -v "$ROOT:/src:ro" -v "$WORK_VOLUME:/work" -v "$CARGO_VOLUME:/work/cargo" -e CARGO_HOME=/work/cargo \
        -w /src "$IMAGE" bash -c "$3" </dev/null
}

build_tests() { # 构建阶段:联网,Debug,带测试和测试钩子。
    run_in_container build yes 'set -euo pipefail
cmake -S /src/frontends/fcitx5 -B /work/build -G Ninja -DCMAKE_BUILD_TYPE=Debug -DPINSHUO_BUILD_TESTS=ON
cmake --build /work/build --parallel'
}

# run_scenarios <标签> <程序> <场景...>:一个场景一个进程,失败不立刻停,最后汇总。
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
    # 构建阶段(联网):Release,不带测试和测试钩子,装到 /usr 的布局;检查阶段(无网络):装包、跑测试程序。
    run_in_container pkg-build yes '/src/frontends/fcitx5/tests/package-check.sh build'
    run_in_container pkg-check no '/src/frontends/fcitx5/tests/package-check.sh check'
}

retired() {
    echo "$1:这个目标已随 C++ 核心退役(决策 0020):框架无关的核心现在是 frontends/core(Rust),它的测试用 cargo test -p pinshuo-frontend-core;界面辅助进程的联调由 frontends/ui 自己的测试负责。" >&2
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
