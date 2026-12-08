#!/bin/bash
# 在干净的容器里运行(只有发行版的基础系统,没有开发包、没有 Rust、没有 Qt):装好 /out 里的发行包,让包管理器按包声明的
# 依赖补齐运行时,然后真的启动辅助进程,确认依赖够用。由 run-in-container.sh package 和 package-deb 调用。
# 不用 set -e:每项检查失败都要记下来、继续往下,最后统一汇总。
set -uo pipefail

KIND=${1:?usage: package-install-check.sh <rpm|deb>}
failed=0
check() { # check <0 表示通过> <说明>
    if [ "$1" -eq 0 ]; then echo "PASS $2"; else echo "FAIL $2"; failed=$((failed + 1)); fi
}

PKG=$(ls /out/pinshuo-ui*."$KIND")
case $KIND in
rpm) dnf -y install "$PKG" >/work/install.log 2>&1 ;;
deb)
    apt-get update -qq >/dev/null 2>&1
    DEBIAN_FRONTEND=noninteractive apt-get install -y --no-install-recommends "$PKG" >/work/install.log 2>&1
    ;;
esac
check $? "the package installs on a clean system with its declared dependencies only"
[ $? -eq 0 ] || tail -20 /work/install.log
check $([ -x /usr/bin/pinshuo-ui ]; echo $?) "the executable is installed"
missing=$(ldd /usr/bin/pinshuo-ui | grep "not found" || true)
[ -z "$missing" ]; check $? "every shared library resolves after installing the dependencies"
/usr/bin/pinshuo-ui --version | grep -qx "pinshuo-ui 0.1.0"; check $? "--version runs"

export XDG_RUNTIME_DIR=/tmp/xdg
mkdir -p "$XDG_RUNTIME_DIR" && chmod 700 "$XDG_RUNTIME_DIR"

# 起来:offscreen 平台(没有显示服务器也能启动)。socket 出现、进程活着、日志里没有 QML 加载错误。
start_helper() { # start_helper <日志> [环境变量...]
    local log=$1; shift
    rm -f "$XDG_RUNTIME_DIR/pinshuo-ui.sock"
    env QT_QPA_PLATFORM=offscreen QT_QUICK_BACKEND=software "$@" /usr/bin/pinshuo-ui >"$log" 2>&1 &
    HELPER=$!
    for _ in $(seq 1 50); do [ -S "$XDG_RUNTIME_DIR/pinshuo-ui.sock" ] && break; sleep 0.1; done
}
start_helper /work/run.log PINSHUO_UI_SNAPSHOT_DIR=/work PINSHUO_UI_SNAPSHOT_MS=0
sleep 1
kill -0 "$HELPER" 2>/dev/null; check $? "the helper starts and keeps running"
check $([ -S "$XDG_RUNTIME_DIR/pinshuo-ui.sock" ]; echo $?) "it listens on the UI socket"
! grep -qi "module .* is not installed\|qml.*error\|Failed to load\|Cannot load\|could not find\|Qt Labs Platform requires Qt Widgets" /work/run.log; check $? "the log has no QML or plugin loading error"
test -s /work/tray-state.json; check $? "the installed helper renders the tray state"
grep -q "覆盖层模式" /work/run.log; check $? "it reports the overlay mode it chose"
kill "$HELPER" 2>/dev/null; wait "$HELPER" 2>/dev/null

# Wayland 平台插件装上了:没有合成器,所以连接会失败,但失败信息必须是"连不上显示服务器",不是"找不到平台插件"。
rm -f "$XDG_RUNTIME_DIR/pinshuo-ui.sock"
env QT_FORCE_STDERR_LOGGING=1 QT_QPA_PLATFORM=wayland WAYLAND_DISPLAY=none-here timeout 10 /usr/bin/pinshuo-ui >/work/wayland.log 2>&1
# 装了:Qt 说"找到了但没法初始化"(没有合成器);没装:Qt 说"找不到"。
! grep -q "Could not find the Qt platform plugin" /work/wayland.log; check $? "the Qt Wayland platform plugin is installed (Qt finds it)"
grep -q "Failed to create wl_display" /work/wayland.log; check $? "and it got as far as looking for a compositor"

# 负对照:拿掉 ELF 看不到的运行时依赖,辅助进程的日志必须报告缺 QtQuick(证明 qml6-module-qtquick 这条依赖是真需要的,
# 也证明上面"日志里没有 QML 加载错误"的检查能失败)。辅助进程在 QML 加载失败后不会退出,所以看日志,不看进程。
if [ "$KIND" = deb ]; then
    dpkg -r --force-depends qml6-module-qtquick >/work/neg.log 2>&1
    start_helper /work/neg-run.log
    sleep 1
    kill "$HELPER" 2>/dev/null; wait "$HELPER" 2>/dev/null
    grep -qi "module .*QtQuick.* is not installed" /work/neg-run.log; check $? "without qml6-module-qtquick the log reports that QtQuick is not installed"
    grep -qi "module .* is not installed\|qml.*error\|Failed to load\|Cannot load\|could not find" /work/neg-run.log; check $? "and the loading-error check used above would have caught it"
fi

if [ "$failed" -gt 0 ]; then echo "install($KIND): $failed check(s) FAILED" >&2; exit 1; fi
echo "install($KIND): all checks passed"
