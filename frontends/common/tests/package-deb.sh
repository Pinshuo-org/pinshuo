#!/bin/bash
# 构建并检查一个前端的 DEB(Debian 13 容器里)。宿主只需要 podman。
#
# 用法:frontends/common/tests/package-deb.sh <fcitx5|ibus>
# 做的事:构建三个 DEB(common、pinyin、voice),检查每个包装了什么、依赖什么(共享库依赖由 dpkg-shlibdeps 按 ELF 算出),
# 再按"只装语音""只装拼音""都装"装进系统,用装好的文件跑场景,最后卸载并确认什么都没留下。
# 和 RPM 的检查(frontends/<前端>/tests/package-check.sh)对应。
# 测试用的 Maintainer 是一个明显的占位值(不是任何人的身份);发行者打包时用 -DPINSHUO_PACKAGE_MAINTAINER 给自己的。
set -euo pipefail

FRONTEND=${1:-}
case "$FRONTEND" in
fcitx5|ibus) ;;
*) echo "usage: package-deb.sh <fcitx5|ibus>" >&2; exit 2 ;;
esac

COMMON_DIR=$(cd "$(dirname "$0")/.." && pwd)
ROOT=$(cd "$COMMON_DIR/../.." && pwd)
IMAGE=pinshuo-deb-test

echo "[image] podman build $IMAGE"
timeout 1200 podman build -t "$IMAGE" -f "$COMMON_DIR/Containerfile.debian" "$COMMON_DIR" </dev/null
timeout 900 podman run --rm --network=none --security-opt label=disable \
    -v "$ROOT:/src:ro" -w /src "$IMAGE" /src/frontends/common/tests/package-check-deb.sh "$FRONTEND" </dev/null
