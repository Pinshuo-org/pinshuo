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
#   voice    语音输入(F2):每个场景一个进程,覆盖右 Alt 默认热键、SessionEvents 草稿/上屏、取消与互斥
#   core     语音核心(不含 fcitx5,决策 0004):假适配层 + 真 gRPC 假 Gateway,每个场景一个进程
#   ui-interop  和真的界面辅助进程(pinshuo-ui,另一个容器)联调:共享一个目录放 socket 和快照,跑 ui-real-helper 场景
#   package  构建三个 RPM(common、pinyin、voice),检查内容和依赖,按只装语音、只装拼音、都装安装并用测试程序加载装好的文件
set -euo pipefail

FRONTEND=$(cd "$(dirname "$0")/.." && pwd)
ROOT=$(cd "$FRONTEND/../.." && pwd)
IMAGE=pinshuo-fcitx5-test

# pinyin-harness 的场景名,与 tests/pinyin-harness.cpp 的 kScenarios 一致。
PINYIN_SCENARIOS="composing highlight paging space space-paged digit partial backspace escape unhandled keys unavailable transport gateway-down timeout lost focus-out app-reset destroy click enter unknown-session lost-composing switch-im log invalid-address"
# voice-core-harness 的场景名,与 tests/voice-core-harness.cpp 的 kScenarios 一致。
CORE_SCENARIOS="hold-release tap composing-blocks press-fails cancel-esc destroyed-before-event shared-session lease-shared voice-active-mirror stale-stream hint-invalidated-by-pinyin ui-shown ui-level level-no-helper ui-failed ui-timeout ui-link-lost ui-no-overlay ui-preview ui-version-mismatch ui-absent ui-cancel ui-hint ui-owner-hide ui-launch card-shown card-pinyin-sources card-no-follow card-wayland card-wayland-locator card-no-caret card-caret-moves card-failed card-timeout card-link-lost card-run-ends card-no-helper toolbar-active toolbar-activate-connects toolbar-two-contexts toolbar-resent toolbar-unsupported toolbar-no-helper settings-open settings-offline settings-dropped choice-keysyms choice-fallback choice-digit choice-move-confirm choice-esc choice-swallow choice-stale choice-session-gone lanes-one-engine choice-ui-scene choice-record choice-mouse choice-while-held speech-engines-file speech-engines-env speech-engines-parse voice-key-name card-system-setting"
# status-watch-harness 的场景名,与 common/tests/status-watch-harness.cpp 的 kScenarios 一致。
STATUS_SCENARIOS="forwards-status gateway-down gateway-restarts old-gateway stops-promptly reaches-the-helper helper-without-tray end-to-end"
# voice-harness 的场景名,与 tests/voice-harness.cpp 的 kScenarios 一致。
VOICE_SCENARIOS="hold-release tap no-speech cancel-esc during-composing pinyin-after-voice shift-hotkey file-hotkey env-over-file-hotkey live-hotkey-change bad-file-hotkey speech-error speech-error-tap speech-error-event composition-lost-event ime-inactive voice-only ui-panel choice-keys choice-ime-inactive choice-esc choice-ui toolbar toolbar-ime-inactive toolbar-unsupported"

usage() {
    cat <<'USAGE'
用法: frontends/fcitx5/tests/run-in-container.sh <目标>

目标:
  load     插件加载、地址解析和一次能力查询(见 tests/plugin-load-harness.cpp)
  pinyin   拼音输入的 26 个场景(见 tests/pinyin-harness.cpp);每个场景限时 120 秒
  voice    语音输入的 21 个场景(见 tests/voice-harness.cpp);每个场景限时 120 秒
  ui-interop  和真辅助进程联调(见 tests/voice-core-harness.cpp 的 ui-real-helper);需要先能构建 frontends/ui 的镜像
  package  构建 RPM 并检查和安装(见 tests/package-check.sh);只构建不跑测试场景
  core     语音核心、候选卡片、悬浮工具栏、设置入口和多引擎选择卡和引擎偏好的 61 个场景(见 tests/voice-core-harness.cpp,不含 fcitx5);每个场景限时 120 秒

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
for scenario in $STATUS_SCENARIOS; do
    echo \"== status-watch-harness \$scenario\"
    if ! timeout 120 ./common/status-watch-harness \"\$scenario\"; then
        echo \"core: status scenario \$scenario FAILED\" >&2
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

run_ui_interop() {
    # 真辅助进程在 frontends/ui 的镜像里跑(Qt offscreen,软件渲染),前端核心测试在这个镜像里跑。
    # 两个容器共享一个宿主目录:socket 放在里面(Unix socket 是文件系统对象,跨容器可连),辅助进程把渲染的 PNG 也写在里面。
    local ui_script="$ROOT/frontends/ui/tests/run-in-container.sh"
    "$ui_script" build || return 1
    build_image
    local share name
    share=$(mktemp -d /tmp/pinshuo-interop-XXXXXX)
    mkdir -p "$share/shots"
    name=pinshuo-ui-interop-$$
    cleanup_interop() {
        podman stop -t 2 "$name" >/dev/null 2>&1 || true
        rm -rf "$share"
    }
    trap cleanup_interop RETURN
    # 辅助进程跑在无头 sway 里(有 layer-shell):它因此报告 overlay=true,前端收到 SHOWN 就收起预编辑,这是真实使用时走的那一支。
    # /usr/bin/sway 带文件能力位,无特权容器里不让执行,复制一份再跑。
    if ! podman run -d --rm --name "$name" --network=none --security-opt label=disable \
            -v pinshuo-ui-target:/work/target:ro -v "$share:/share" \
            -e QT_QPA_PLATFORM=wayland -e QT_QUICK_BACKEND=software -e QT_FORCE_STDERR_LOGGING=1 \
            -e PINSHUO_UI_SNAPSHOT_DIR=/share/shots \
            -e XDG_RUNTIME_DIR=/tmp/xdg -e WLR_BACKENDS=headless -e WLR_LIBINPUT_NO_DEVICES=1 -e WLR_RENDERER=pixman \
            pinshuo-ui-probe bash -c 'mkdir -p /tmp/xdg; chmod 700 /tmp/xdg
cp /usr/bin/sway /tmp/sway-nocap
printf "output * bg #000000 solid_color\noutput HEADLESS-1 resolution 1280x720\n" > /tmp/sway.conf
/tmp/sway-nocap -c /tmp/sway.conf >/tmp/sway.log 2>&1 &
for i in $(seq 1 100); do [ -S /tmp/xdg/wayland-1 ] && break; sleep 0.1; done
export WAYLAND_DISPLAY=wayland-1
exec /work/target/debug/pinshuo-ui --listen /share/ui.sock' </dev/null >/dev/null; then
        echo "interop: 辅助进程容器没有起来(先运行 frontends/ui/tests/run-in-container.sh build)" >&2
        return 1
    fi
    local n=0
    until [ -S "$share/ui.sock" ]; do
        n=$((n + 1))
        if [ "$n" -gt 120 ] || ! podman container exists "$name"; then
            echo "interop: 辅助进程没有开始监听" >&2
            podman logs "$name" 2>&1 | tail -20 >&2 || true
            return 1
        fi
        sleep 0.25
    done
    local status=0
    timeout 300 podman run --rm --network=none --security-opt label=disable \
        -v "$ROOT:/src:ro" -v "$share:/share" -e PINSHUO_TEST_UI_SOCKET=/share/ui.sock -e PINSHUO_TEST_UI_OVERLAY=1 -w /src "$IMAGE" bash -c "$(configure_and_build)
timeout 120 ./common/voice-core-harness ui-real-helper
" </dev/null || status=$?
    # 快照:辅助进程在最后一个 Scene 之后 1 秒截图(等动画落定);草稿那一步后等过了,最后一个再等一会儿。
    sleep 3
    local shots
    shots=$(find "$share/shots" -name 'scene-*.png' | wc -l)
    echo "interop: 辅助进程渲染了 $shots 张快照"
    if [ "$shots" -lt 1 ]; then
        echo "interop: FAIL 辅助进程一张快照也没有渲染" >&2
        status=1
    fi
    # 悬浮工具栏:前端发了 Toolbar{active},辅助进程应该把它渲染出来(toolbar.png;之后退订撤回了,状态文件里已经是 active=false)。
    if [ ! -s "$share/shots/toolbar.png" ]; then
        echo "interop: FAIL 辅助进程没有渲染悬浮工具栏(toolbar.png)" >&2
        status=1
    fi
    # 设置窗口:前端的 openSettings("voice") 经真的协议到了辅助进程,它在 sway 的窗口树里开了“拼说设置”。
    if ! podman exec "$name" bash -c 'export XDG_RUNTIME_DIR=/tmp/xdg; export SWAYSOCK=$(ls /tmp/xdg/sway-ipc.*.sock | head -n 1); swaymsg -t get_tree' 2>/dev/null | grep -q '拼说设置'; then
        echo "interop: FAIL OpenSettings 之后辅助进程没有开出设置窗口(拼说设置)" >&2
        status=1
    fi
    # 隐私:辅助进程的日志里不得出现口述内容。
    local log
    log=$(podman logs "$name" 2>&1 || true)
    if printf '%s' "$log" | grep -qE '今天天气怎么样|真辅助进程'; then
        echo "interop: FAIL 辅助进程的日志里出现了口述内容" >&2
        status=1
    else
        echo "interop: 辅助进程的日志里没有口述内容"
    fi
    if printf '%s' "$log" | grep -qiE 'panic|SIGSEGV|segfault'; then
        echo "interop: FAIL 辅助进程崩溃或 panic" >&2
        status=1
    fi
    if [ -n "${PINSHUO_KEEP_SHOTS:-}" ]; then
        mkdir -p "$PINSHUO_KEEP_SHOTS" && cp "$share"/shots/scene-*.png "$PINSHUO_KEEP_SHOTS"/ 2>/dev/null || true
    fi
    return "$status"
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
ui-interop)
    run_ui_interop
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
