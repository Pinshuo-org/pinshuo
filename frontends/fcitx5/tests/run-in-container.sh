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
#   pinyin   拼音输入(F1 提供,本项未实现,退出码 3)
#   voice    语音输入(F2 提供,本项未实现,退出码 3)
set -euo pipefail

FRONTEND=$(cd "$(dirname "$0")/.." && pwd)
ROOT=$(cd "$FRONTEND/../.." && pwd)
IMAGE=pinshuo-fcitx5-test

usage() {
    cat <<'USAGE'
用法: frontends/fcitx5/tests/run-in-container.sh <目标>

目标:
  load     插件加载、地址解析和一次能力查询(见 tests/plugin-load-harness.cpp)
  pinyin   拼音输入:未实现,由 F1 添加
  voice    语音输入:未实现,由 F2 添加

退出码:测试进程的退出码原样返回;未实现的目标返回 3;用法错误返回 2。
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

run_load() {
    build_image
    # 每个模式单独一个进程(每个进程一个 fcitx5 实例)。遇到第一个失败就停止,并把它的退出码原样返回。
    run_in_container '
set -euo pipefail
cmake -S /src/frontends/fcitx5 -B /work/build -G Ninja -DCMAKE_BUILD_TYPE=Debug
cmake --build /work/build --parallel
cd /work/build
for mode in parse unix tcp missing invalid; do
    echo "== plugin-load-harness $mode"
    timeout 120 ./plugin-load-harness "$mode" /work/build
done
echo "load: all modes passed"
'
}

case ${1:-} in
load)
    run_load
    ;;
pinyin|voice)
    echo "fcitx5 target '$1' is not implemented yet: F1 (pinyin) and F2 (voice) add it to this script" >&2
    exit 3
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
