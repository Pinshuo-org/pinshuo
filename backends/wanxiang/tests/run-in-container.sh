#!/usr/bin/env bash
# 在 Fedora 45 容器里构建并测试万象后端(宿主机只要 podman,不需要 librime-devel 和 Rust)。
#
# 用法(在任意目录运行):
#   backends/wanxiang/tests/run-in-container.sh [test|build|shell]
#
#   test   cargo test -p pinshuo-backend-wanxiang:单元、gRPC 契约、真实 librime 集成(默认)
#   build  cargo build --release 并检查二进制能起
#   shell  进到工具链容器里的 shell
#
# 工具链镜像 pinshuo-wanxiang-toolchain:local 由 backends/wanxiang/Containerfile 的 toolchain 阶段构建;
# cargo 的注册表和构建产物放在具名卷里,第二次起只重编改动的部分。
set -euo pipefail

here=$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)
repo=$(cd "$here/../../.." && pwd)
image=${PINSHUO_WANXIANG_TOOLCHAIN_IMAGE:-pinshuo-wanxiang-toolchain:local}
mode=${1:-test}

podman build --target toolchain -t "$image" -f "$repo/backends/wanxiang/Containerfile" "$repo" >&2

run() {
  podman run --rm \
    -v "$repo":/src:ro,Z \
    -v pinshuo-wanxiang-cargo:/usr/local/cargo-home \
    -v pinshuo-wanxiang-target:/target \
    -e CARGO_HOME=/usr/local/cargo-home \
    -e CARGO_TARGET_DIR=/target \
    -w /src "$@"
}

case "$mode" in
  test)  run "$image" cargo test -p pinshuo-backend-wanxiang --locked ;;
  build) run "$image" sh -c 'cargo build --release --locked -p pinshuo-backend-wanxiang && /target/release/pinshuo-backend-wanxiang --help >/dev/null && echo "二进制能起"' ;;
  shell) podman run --rm -it -v "$repo":/src:Z -v pinshuo-wanxiang-cargo:/usr/local/cargo-home -v pinshuo-wanxiang-target:/target -e CARGO_HOME=/usr/local/cargo-home -e CARGO_TARGET_DIR=/target -w /src "$image" bash ;;
  *) echo "未知模式 $mode(test、build 或 shell)" >&2; exit 2 ;;
esac
