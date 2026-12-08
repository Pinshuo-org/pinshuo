#!/bin/bash
# 构建并检查 IBus 前端的 DEB(Debian 13 容器里)。宿主只需要 podman。
# 用法: frontends/ibus/tests/package-deb.sh
# 做的事:先在有网络的容器里用 cargo 构建引擎(crate 缓存在卷里),再在 --network=none 的容器里出三个 DEB(common、pinyin、voice),
# 检查每个包装了什么、依赖什么(共享库依赖由 dpkg-shlibdeps 按 ELF 算出),按"只装语音""只装拼音""都装"装进系统,
# 用装好的文件跑场景,最后卸载并确认什么都没留下。和 RPM 的检查(tests/package-check.sh)对应。
# 测试用的 Maintainer 是一个明显的占位值(不是任何人的身份);发行者打包时用 -DPINSHUO_PACKAGE_MAINTAINER 给自己的。
# 环境变量 PINSHUO_TEST_PREFIX(默认 pinshuo-ibus):镜像、容器和缓存卷的名字前缀。
set -euo pipefail

FRONTEND=$(cd "$(dirname "$0")/.." && pwd)
ROOT=$(cd "$FRONTEND/../.." && pwd)
PREFIX=${PINSHUO_TEST_PREFIX:-pinshuo-ibus}
IMAGE=$PREFIX-deb-test
# rustup 装的工具链在镜像里(/opt/cargo);crate 的下载缓存和构建产物放在卷里(与 Fedora 的卷分开,工具链不同)。
VOLUMES=(-v "$PREFIX-deb-cargo:/cache/cargo" -v "$PREFIX-deb-target:/target" -e CARGO_TARGET_DIR=/target)

echo "[image] podman build $IMAGE"
timeout 1500 podman build -t "$IMAGE" -f "$FRONTEND/Containerfile.debian" "$FRONTEND" </dev/null
# 下载 crate 和构建要联网:CARGO_HOME 指到卷,但 rustup 的 cargo 在 /opt/cargo/bin,PATH 里仍能找到。
echo "[build] cargo build (network)"
timeout 1800 podman run --rm --name "$PREFIX-deb-build" --security-opt label=disable \
    -v "$ROOT:/src:ro" "${VOLUMES[@]}" -e CARGO_HOME=/cache/cargo -w /src "$IMAGE" \
    bash -c 'cargo build --locked --release --bin ibus-engine-pinshuo --manifest-path frontends/ibus/Cargo.toml &&
             cargo build --locked --example ibus-harness --manifest-path frontends/ibus/Cargo.toml' </dev/null
echo "[package] package-check-deb.sh (no network)"
timeout 900 podman run --rm --name "$PREFIX-deb-package" --network=none --security-opt label=disable \
    -v "$ROOT:/src:ro" "${VOLUMES[@]}" -e CARGO_HOME=/cache/cargo -w /src "$IMAGE" /src/frontends/ibus/tests/package-check-deb.sh </dev/null
