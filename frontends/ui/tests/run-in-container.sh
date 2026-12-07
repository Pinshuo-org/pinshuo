#!/bin/bash
# 在容器里构建并测试界面辅助进程(Rust + cxx-qt + Qt 6)。宿主只需要 podman,不装 Qt 和 Rust。
#
# 用法:frontends/ui/tests/run-in-container.sh <目标>
#   build   只构建(cargo build)
#   test    构建并跑全部测试(单元测试、界面协议会话测试 src/session_tests.rs;Qt 用 offscreen 平台和软件渲染)
#   shots   跑会话测试并把渲染出的 PNG 复制到 <仓库>/frontends/ui/target-shots/(肉眼检查用,已被忽略)
#
# 源码只读挂载;构建产物在命名卷里(pinshuo-ui-target),crates 缓存在另一个卷(pinshuo-ui-cargo)。
# cxx-qt-build 会往源码目录写 .qmlls.ini(给编辑器的 QML 语言服务用),只读挂载下写不了:
# 在宿主上先建一个空的(已被 .gitignore 忽略),它发现文件已存在就跳过。
# 构建要下载 crates,所以需要网络;运行测试本身不需要(测试只用 unix socket)。
set -euo pipefail

UI=$(cd "$(dirname "$0")/.." && pwd)
ROOT=$(cd "$UI/../.." && pwd)
IMAGE=pinshuo-ui-probe

usage() {
    sed -n '2,10p' "$0" | sed 's/^# \{0,1\}//'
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
        -v pinshuo-ui-target:/work/target -v pinshuo-ui-cargo:/work/cargo \
        "${extra[@]}" \
        -e CARGO_TARGET_DIR=/work/target -e CARGO_HOME=/work/cargo \
        -e QT_QPA_PLATFORM=offscreen -e QT_QUICK_BACKEND=software -e QT_FORCE_STDERR_LOGGING=1 \
        -w /src/frontends/ui "$IMAGE" bash -c "$1" </dev/null
}

case ${1:-} in
build)
    build_image
    run_in_container 'cargo build 2>&1 | grep -Ev "Wsfinae-incomplete|^warning: pinshuo-ui@" | tail -40'
    ;;
test)
    build_image
    run_in_container 'set -o pipefail; cargo build 2>&1 | tail -3; timeout 400 cargo test -- --test-threads=1 2>&1 | grep -Ev "Wsfinae-incomplete|^warning: pinshuo-ui@|^\s+(\||[0-9]+ \|)|^\s*$" | tail -80'
    ;;
shots)
    build_image
    SHOTS_DIR="$UI/target-shots"
    mkdir -p "$SHOTS_DIR"
    export SHOTS_DIR
    run_in_container 'export PINSHUO_UI_TEST_SHOTS=/shots; cargo build 2>&1 | tail -3; timeout 400 cargo test session_tests -- --test-threads=1 2>&1 | grep -Ev "Wsfinae-incomplete|^warning: pinshuo-ui@|^\s+(\||[0-9]+ \|)|^\s*$" | tail -60'
    ;;
-h|--help)
    usage
    ;;
*)
    usage >&2
    exit 2
    ;;
esac
