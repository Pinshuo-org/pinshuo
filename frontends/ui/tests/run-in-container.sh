#!/bin/bash
# 在容器里构建并测试界面辅助进程(Rust + cxx-qt + Qt 6)。宿主只需要 podman,不装 Qt 和 Rust。
#
# 用法:frontends/ui/tests/run-in-container.sh <目标>
#   build   只构建(cargo build)
#   test    构建并跑全部测试(单元测试、界面协议会话测试 src/session_tests.rs;Qt 用 offscreen 平台和软件渲染)
#   overlay 覆盖层端到端测试(src/overlay_tests.rs),三段:无头 sway(两块 1280x720 的输出,有 layer-shell):能力报告、跟随光标、
#           回退位置、第二块屏幕、不是普通窗口、不改变焦点,用 grim 截图从像素上量位置;Xvfb(X11,无窗口管理器):位置、绕过窗口
#           管理器、焦点;weston(没有 layer-shell):必须如实报告 overlay=false。再各在 weston(面板是回退的普通窗口)和 sway
#           (layer-shell,真的指针点 ✕ 和"打开设置…")里,经隔离的 D-Bus 会话验证托盘:图标、原生菜单、点图标开关状态面板、面板实时状态
#   package     构建 RPM(Fedora 容器),检查里面装了什么、依赖什么、Qt 链接得对不对(动态、没有仅 GPL 的模块),装、卸、什么都不留;
#               再在一个干净的 Fedora 容器里按包声明的依赖装上它,真的启动辅助进程
#   package-deb 同上,DEB(Debian 13 容器和一个干净的 Debian 13 容器);另有一个负对照:拿掉 qml6-module-qtquick 后辅助进程必须起不来
#   shots   跑会话测试和设置面板的快照测试(settings_panel::snapshot_tests,输出在 target-shots/settings/),并把渲染出的 PNG 复制到 <仓库>/frontends/ui/target-shots/(肉眼检查用,已被忽略)
#
# 源码只读挂载;构建产物在命名卷里(pinshuo-ui-target,环境变量 PINSHUO_UI_TARGET_VOLUME 可换一个,并行工作时各用各的),crates 缓存在另一个卷(pinshuo-ui-cargo)。
# cxx-qt-build 会往源码目录写 .qmlls.ini(给编辑器的 QML 语言服务用),只读挂载下写不了:
# 在宿主上先建一个空的(已被 .gitignore 忽略),它发现文件已存在就跳过。
# 构建要下载 crates,所以需要网络;运行测试本身不需要(测试只用 unix socket)。
set -euo pipefail

UI=$(cd "$(dirname "$0")/.." && pwd)
ROOT=$(cd "$UI/../.." && pwd)
IMAGE=pinshuo-ui-probe

usage() {
    sed -n '2,14p' "$0" | sed 's/^# \{0,1\}//'
}

build_image() {
    # Cargo.lock 要进仓库(这是个可执行程序),容器里单独以可写方式挂载它。
    touch "$UI/Cargo.lock" "$UI/.qmlls.ini"
    echo "[image] podman build $IMAGE"
    timeout 900 podman build -t "$IMAGE" -f "$UI/Containerfile" "$UI" </dev/null
}

run_in_container() {
    local extra=()
    if [ -n "${SHOTS_DIR:-}" ]; then extra=(-v "$SHOTS_DIR:/shots"); fi
    timeout 1800 podman run --rm --security-opt label=disable \
        -v "$ROOT:/src:ro" -v "$UI/Cargo.lock:/src/frontends/ui/Cargo.lock" \
        -v "${PINSHUO_UI_TARGET_VOLUME:-pinshuo-ui-target}:/work/target" -v pinshuo-ui-cargo:/work/cargo \
        "${extra[@]}" \
        -e CARGO_TARGET_DIR=/work/target -e CARGO_HOME=/work/cargo \
        -e QT_QPA_PLATFORM=offscreen -e QT_QUICK_BACKEND=software -e QT_FORCE_STDERR_LOGGING=1 \
        -w /src/frontends/ui "$IMAGE" bash -c "$1" </dev/null
}

case ${1:-} in
build)
    build_image
    run_in_container 'set -o pipefail; cargo build 2>&1 | grep -Ev "Wsfinae-incomplete|^warning: pinshuo-ui@" | tail -40'
    ;;
test)
    build_image
    run_in_container 'set -eo pipefail; cargo build 2>&1 | tail -3; timeout 400 cargo test -- --test-threads=1 2>&1 | grep -Ev "Wsfinae-incomplete|^warning: pinshuo-ui@|^\s+(\||[0-9]+ \|)|^\s*$" | tail -80'
    ;;
overlay)
    build_image
    run_in_container 'set -o pipefail; cargo build 2>&1 | tail -3 || exit $?
export XDG_RUNTIME_DIR=/tmp/xdg; mkdir -p $XDG_RUNTIME_DIR; chmod 700 $XDG_RUNTIME_DIR
export WLR_BACKENDS=headless WLR_LIBINPUT_NO_DEVICES=1 WLR_RENDERER=pixman WLR_HEADLESS_OUTPUTS=2
cat > /tmp/sway.conf <<CONF
output * bg #000000 solid_color
output HEADLESS-1 resolution 1280x720 position 0 0 scale 1
output HEADLESS-2 resolution 1280x720 position 1280 0 scale 1
CONF
# /usr/bin/sway 带文件能力位,无特权容器里不让执行;复制一份(能力位不会跟着复制)。
cp /usr/bin/sway /tmp/sway-nocap
/tmp/sway-nocap -c /tmp/sway.conf >/tmp/sway.log 2>&1 &
for i in $(seq 1 100); do [ -S $XDG_RUNTIME_DIR/wayland-1 ] && ls $XDG_RUNTIME_DIR/sway-ipc.*.sock >/dev/null 2>&1 && break; sleep 0.1; done
[ -S $XDG_RUNTIME_DIR/wayland-1 ] || { echo "sway 没有起来:"; cat /tmp/sway.log; exit 1; }
export WAYLAND_DISPLAY=wayland-1 SWAYSOCK=$(ls $XDG_RUNTIME_DIR/sway-ipc.*.sock | head -n 1)
export QT_QPA_PLATFORM=wayland
# 无头 sway 没有输入设备:编一个常驻的虚拟指针(tests/vptr),测试用它真的点击、拖动。
mkdir -p /tmp/vptr; cp tests/vptr/* /tmp/vptr/; (cd /tmp/vptr
wayland-scanner client-header wlr-virtual-pointer-unstable-v1.xml wlr-virtual-pointer-unstable-v1-client-protocol.h
wayland-scanner private-code wlr-virtual-pointer-unstable-v1.xml wlr-virtual-pointer-unstable-v1-protocol.c
gcc -O1 -o vptr vptr.c wlr-virtual-pointer-unstable-v1-protocol.c $(pkg-config --cflags --libs wayland-client)) || { echo "虚拟指针没编出来"; exit 1; }
export PINSHUO_TEST_VPTR=/tmp/vptr/vptr
timeout 300 cargo test -- --ignored --test-threads=1 overlay_tests::overlay_ 2>&1 | grep -Ev "Wsfinae-incomplete|^warning: pinshuo-ui@|^\s+(\||[0-9]+ \|)|^\s*$|Detected locale|Qt depends on|If this causes|for more information" | tail -60
wayland_status=${PIPESTATUS[0]}
echo "== X11 (Xvfb,没有窗口管理器)"
export QT_QPA_PLATFORM=xcb; unset WAYLAND_DISPLAY
Xvfb :99 -screen 0 1280x720x24 -nolisten tcp >/tmp/xvfb.log 2>&1 &
for i in $(seq 1 50); do [ -S /tmp/.X11-unix/X99 ] && break; sleep 0.1; done
export DISPLAY=:99
timeout 200 cargo test -- --ignored --test-threads=1 overlay_tests::x11_ 2>&1 | grep -Ev "Wsfinae-incomplete|^warning: pinshuo-ui@|^\s+(\||[0-9]+ \|)|^\s*$|Detected locale|Qt depends on|If this causes|for more information" | tail -40
x11_status=${PIPESTATUS[0]}
echo "== 没有 layer-shell 的合成器(weston)"
export QT_QPA_PLATFORM=wayland; unset DISPLAY
weston --backend=headless --width=1280 --height=720 --socket=wayland-2 --idle-time=0 >/tmp/weston.log 2>&1 &
for i in $(seq 1 50); do [ -S $XDG_RUNTIME_DIR/wayland-2 ] && break; sleep 0.2; done
export WAYLAND_DISPLAY=wayland-2
timeout 100 cargo test -- --ignored --test-threads=1 overlay_tests::no_overlay_ 2>&1 | grep -Ev "Wsfinae-incomplete|^warning: pinshuo-ui@|^\s+(\||[0-9]+ \|)|^\s*$|Detected locale|Qt depends on|If this causes|for more information|could not load cursor" | tail -20
weston_status=${PIPESTATUS[0]}
echo "== Wayland 托盘:图标、菜单、状态面板(weston 里没有覆盖层,面板是回退的普通窗口;独立 D-Bus 会话)"
timeout 90 dbus-run-session -- cargo test --locked tray_tests::wayland_tray_ -- --ignored --test-threads=1 --skip real_pointer --nocapture 2>&1 | tail -45
tray_status=${PIPESTATUS[0]}
echo "== sway 托盘:状态面板在 layer-shell 里的位置、关闭和设置入口(真的指针)"
export WAYLAND_DISPLAY=wayland-1
timeout 90 dbus-run-session -- cargo test --locked tray_tests::wayland_tray_ -- --ignored --test-threads=1 --nocapture 2>&1 | tail -45
tray_sway_status=${PIPESTATUS[0]}
[ "$wayland_status" -eq 0 ] && [ "$x11_status" -eq 0 ] && [ "$weston_status" -eq 0 ] && [ "$tray_status" -eq 0 ] && [ "$tray_sway_status" -eq 0 ]'
    ;;
shots)
    build_image
    SHOTS_DIR="$UI/target-shots"
    mkdir -p "$SHOTS_DIR"
    export SHOTS_DIR
    run_in_container 'export PINSHUO_UI_TEST_SHOTS=/shots; cargo build 2>&1 | tail -3; timeout 600 cargo test -- --test-threads=1 session_tests toolbar_tests settings_panel::snapshot_tests 2>&1 | grep -Ev "Wsfinae-incomplete|^warning: pinshuo-ui@|^\s+(\||[0-9]+ \|)|^\s*$" | tail -60'
    ;;
package|package-deb)
    # 两段:构建容器里构建并检查,产物放到宿主的临时目录;干净容器里装它并启动。要联网(cargo 下载 crates,干净容器装依赖)。
    kind=rpm; clean_image=registry.fedoraproject.org/fedora:45
    if [ "$1" = package-deb ]; then
        kind=deb; clean_image=docker.io/library/debian:stable-slim
        echo "[image] podman build pinshuo-ui-deb"
        timeout 1200 podman build -t pinshuo-ui-deb -f "$UI/Containerfile.debian" "$UI" </dev/null
        BUILD_IMAGE=pinshuo-ui-deb
    else
        build_image
        BUILD_IMAGE=$IMAGE
    fi
    touch "$UI/Cargo.lock" "$UI/.qmlls.ini"
    OUT=$(mktemp -d)
    trap 'rm -rf "$OUT"' EXIT
    chmod 777 "$OUT"
    timeout 2400 podman run --rm --security-opt label=disable \
        -v "$ROOT:/src:ro" -v "$UI/Cargo.lock:/src/frontends/ui/Cargo.lock" -v "$OUT:/out" \
        -v "pinshuo-ui-target-$kind:/work/target" -v pinshuo-ui-cargo:/work/cargo \
        -e CARGO_HOME=/work/cargo -w /src/frontends/ui "$BUILD_IMAGE" bash /src/frontends/ui/tests/package-check.sh "$kind" </dev/null
    echo "== clean system ($clean_image)"
    timeout 1200 podman run --rm --security-opt label=disable \
        -v "$ROOT:/src:ro" -v "$OUT:/out:ro" "$clean_image" \
        bash -c "mkdir -p /work && bash /src/frontends/ui/tests/package-install-check.sh $kind" </dev/null
    ;;
-h|--help)
    usage
    ;;
*)
    usage >&2
    exit 2
    ;;
esac
