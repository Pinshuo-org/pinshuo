#!/bin/bash
# 在你正在用的 KDE Plasma(Wayland)会话里验证覆盖层:容器里只构建,测试在宿主上直接跑,
# 辅助进程用真的 KWin。会在屏幕上短暂弹出卡片和语音面板,约一分钟。不改任何设置、不点击、不输入。
#
# 用法:frontends/ui/tests/real-desktop.sh [输出目录]
#   输出目录默认 /tmp/pinshuo-real(放构建出的两个可执行文件和日志)。
# 需要:宿主上的 Qt 6 运行库和 layer-shell-qt(KDE 桌面自带)、kscreen-doctor、busctl、dbus-monitor。
# 另外:WAYLAND_DEBUG=client 的日志写在 <输出目录>/wayland.log(量输入区域请求和提交时间用)。
#
# 会干扰正在用的界面,所以默认拒绝运行;UI 测试以容器为准(run-in-container.sh)。
# 用户明确同意后,设 PINSHUO_ALLOW_REAL_DESKTOP=1 才会跑。
set -euo pipefail

[ "${PINSHUO_ALLOW_REAL_DESKTOP:-}" = 1 ] || {
    echo "拒绝运行:这个脚本会在你正在用的桌面上弹出卡片和面板,干扰当前界面。" >&2
    echo "UI 测试请用 frontends/ui/tests/run-in-container.sh test|shots|overlay。" >&2
    echo "用户明确同意后再运行:PINSHUO_ALLOW_REAL_DESKTOP=1 $0" >&2
    exit 2
}

UI=$(cd "$(dirname "$0")/.." && pwd)
OUT=${1:-/tmp/pinshuo-real}
mkdir -p "$OUT/debug"

[ "${XDG_SESSION_TYPE:-}" = wayland ] && [ "${XDG_CURRENT_DESKTOP:-}" = KDE ] || { echo "需要 KDE Wayland 会话(XDG_SESSION_TYPE=${XDG_SESSION_TYPE:-} XDG_CURRENT_DESKTOP=${XDG_CURRENT_DESKTOP:-})"; exit 2; }

# 先在容器里构建(沿用 run-in-container.sh 的卷),再把两个可执行文件取出来。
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
echo "测试退出码 $status;摘要:"
grep -E "^test |^outputs:|: (below|flip|clamp) ->|window \(|test result" "$OUT/real.log" || true
exit $status
