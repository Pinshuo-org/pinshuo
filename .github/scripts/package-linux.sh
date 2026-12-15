#!/usr/bin/env bash
# 在容器里构建 Linux 前端的发行包(RPM 或 DEB),把包复制到输出目录。CI 和本机都能用,宿主只需要 podman 或 docker。
#
# 用法:.github/scripts/package-linux.sh <fcitx5|ibus|ui> <rpm|deb> <输出目录>
#
# 环境变量:
#   CONTAINER_ENGINE            podman 或 docker(默认 podman,没有就用 docker)
#   PINSHUO_VERSION             包版本 x.y.z(发布时取自标签);不设则用各 CMakeLists.txt 里的占位版本
#   PINSHUO_PACKAGE_MAINTAINER  DEB 的 Maintainer("名字 <邮箱>")。DEB 必填,仓库里不替发行者写,所以 deb 不给就报错
#
# 镜像和 CMake 参数与各前端的 tests/package-check*.sh 一致,但这里只构建和打包,不做装包检查
# (装包检查用 frontends/<前端>/tests/ 里的脚本)。构建要联网(cargo 下载 crate)。
set -euo pipefail

component=${1:-}
kind=${2:-}
out=${3:-}
if [ -z "$component" ] || [ -z "$kind" ] || [ -z "$out" ]; then
    sed -n '2,/^set -euo/p' "$0" | sed '$d' | sed 's/^# \{0,1\}//' >&2
    exit 2
fi

ROOT=$(cd "$(dirname "${BASH_SOURCE[0]}")/../.." && pwd)
ENGINE=${CONTAINER_ENGINE:-$(command -v podman >/dev/null 2>&1 && echo podman || echo docker)}

case $component in fcitx5 | ibus | ui) ;; *) echo "未知前端: $component(fcitx5、ibus、ui)" >&2; exit 2 ;; esac
case $kind in
rpm) containerfile=Containerfile ;;
deb) containerfile=Containerfile.debian ;;
*) echo "未知格式: $kind(rpm、deb)" >&2; exit 2 ;;
esac

cmake_args=(-G Ninja -DCMAKE_BUILD_TYPE=Release -DCMAKE_INSTALL_PREFIX=/usr)
case $component in
# 发行的核心库不导出测试钩子(测试程序照常构建,和 tests/package-check.sh 一致,它们不进包)。
fcitx5) cmake_args+=(-DPINSHUO_TEST_HOOKS=OFF) ;;
ibus) ;;
ui) cmake_args+=(-DPINSHUO_CARGO_TARGET_DIR=/work/target) ;;
esac
if [ -n "${PINSHUO_VERSION:-}" ]; then
    [[ "$PINSHUO_VERSION" =~ ^[0-9]+\.[0-9]+\.[0-9]+$ ]] || { echo "PINSHUO_VERSION 必须是 X.Y.Z: $PINSHUO_VERSION" >&2; exit 2; }
    cmake_args+=("-DPINSHUO_RELEASE_VERSION=$PINSHUO_VERSION")
fi
if [ "$kind" = deb ]; then
    : "${PINSHUO_PACKAGE_MAINTAINER:?DEB 需要 PINSHUO_PACKAGE_MAINTAINER(\"名字 <邮箱>\")}"
    cmake_args+=("-DPINSHUO_PACKAGE_MAINTAINER=$PINSHUO_PACKAGE_MAINTAINER")
fi

image=pinshuo-package-$component-$kind
echo "[image] $ENGINE build $image"
"$ENGINE" build -t "$image" -f "$ROOT/frontends/$component/$containerfile" "$ROOT/frontends/$component" </dev/null

mkdir -p "$out"
out=$(cd "$out" && pwd)
work=$(mktemp -d)
trap 'rm -rf "$work" 2>/dev/null || true' EXIT
chmod 777 "$work" "$out"

mounts=(-v "$ROOT:/src:ro" -v "$work:/work" -v "$out:/out")
if [ "$component" = ui ]; then
    # cxx-qt-build 会往源码目录写 .qmlls.ini,Cargo.lock 也要可写;源码是只读挂载,所以先在宿主上建好,Cargo.lock 单独可写挂载。
    touch "$ROOT/frontends/ui/Cargo.lock" "$ROOT/frontends/ui/.qmlls.ini"
    mounts+=(-v "$ROOT/frontends/ui/Cargo.lock:/src/frontends/ui/Cargo.lock")
fi

# fcitx5 的 CMake 自己决定 cargo 目录(在构建目录里);ibus 和 ui 读 CARGO_TARGET_DIR / PINSHUO_CARGO_TARGET_DIR。
echo "[package] cmake + cargo + cpack ($component, $kind)"
"$ENGINE" run --rm --security-opt label=disable "${mounts[@]}" \
    -e CARGO_HOME=/work/cargo -e CARGO_TARGET_DIR=/work/target -w /src "$image" \
    bash -euo pipefail -c '
        cmake -S "/src/frontends/$0" -B /work/pkg "${@:2}"
        cmake --build /work/pkg --parallel
        cd /work/pkg
        rm -f ./*.'"$kind"'
        cpack -G "$(echo "$1" | tr a-z A-Z)"
        ls -l ./*."$1"
        cp ./*."$1" /out/
    ' "$component" "$kind" "${cmake_args[@]}" </dev/null

echo "== $out"
ls -l "$out"
