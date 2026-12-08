#!/bin/bash
# 构建并检查 fcitx5 前端的 DEB(Debian 13 容器里)。宿主只需要 podman。
# 用法:frontends/fcitx5/tests/package-deb.sh
# 做的事:两段式。build 段联网(cmake 调 cargo 构建 Rust 核心,crate 缓存在卷里),出三个 DEB(common、pinyin、voice);
# check 段 --network=none,检查每个包装了什么、依赖什么(共享库依赖由 dpkg-shlibdeps 按 ELF 算出),
# 按"只装语音""只装拼音""都装"装进系统,用装好的文件跑测试程序,最后卸载并确认什么都没留下。
# 和 RPM 的检查(tests/package-check.sh)对应,逐项见 tests/package-check-deb.sh。
# 环境变量 PINSHUO_FCITX5_PREFIX(默认 pinshuo-fcitx5):镜像、容器和卷的名字前缀,与 run-in-container.sh 一致。
# 镜像是 <前缀>-deb-test,卷是 <前缀>-deb-work(构建产物)和 <前缀>-deb-cargo(crate 缓存)。
# 退出码:0 全部通过,1 有检查失败,其他是构建或容器错误。
set -euo pipefail

FRONTEND=$(cd "$(dirname "$0")/.." && pwd)
ROOT=$(cd "$FRONTEND/../.." && pwd)
PREFIX=${PINSHUO_FCITX5_PREFIX:-pinshuo-fcitx5}
IMAGE=$PREFIX-deb-test
VOLUMES=(-v "$PREFIX-deb-work:/work" -v "$PREFIX-deb-cargo:/cache/cargo")

# 出错或被 timeout 杀掉时,清掉自己这一个容器(timeout 只杀 podman 客户端,容器还在跑)。
cleanup() { podman rm -f "$PREFIX-deb-build" "$PREFIX-deb-check" >/dev/null 2>&1 || true; }
trap cleanup EXIT

echo "[image] podman build $IMAGE"
timeout 1500 podman build -t "$IMAGE" -f "$FRONTEND/Containerfile.debian" "$FRONTEND" </dev/null
echo "[build] cmake + cargo + cpack (network)"
timeout 3600 podman run --rm --name "$PREFIX-deb-build" --security-opt label=disable \
    -v "$ROOT:/src:ro" "${VOLUMES[@]}" -e CARGO_HOME=/cache/cargo -w /src "$IMAGE" \
    /src/frontends/fcitx5/tests/package-check-deb.sh build </dev/null
echo "[check] install and run the harnesses (no network)"
timeout 900 podman run --rm --name "$PREFIX-deb-check" --network=none --security-opt label=disable \
    -v "$ROOT:/src:ro" "${VOLUMES[@]}" -e CARGO_HOME=/cache/cargo -w /src "$IMAGE" \
    /src/frontends/fcitx5/tests/package-check-deb.sh check </dev/null
