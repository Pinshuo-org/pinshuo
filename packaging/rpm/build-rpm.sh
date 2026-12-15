#!/bin/bash
# 在 Fedora 45 容器里按 spec 构建 RPM(fcitx5 三个包、IBus 三个包、界面辅助进程一个包,共七个)(和 COPR 一样:rpm 构建这一步没有网络)。
# 宿主只需要 podman。
#
#   packaging/rpm/build-rpm.sh [--version X.Y.Z] [--release N]
#
# 版本默认取自最近的标签 vX.Y.Z,没有标签时是 0.1.0。源码包和 vendor 包由 packaging/make-source.sh 在宿主上生成(要联网)。
# 产物:packaging/dist/rpm/*.rpm、*.src.rpm。构建完检查文件清单和依赖,七个包一起装进干净的系统、检查、卸载(检查在 in-container.sh)。
# 环境变量:PINSHUO_RPM_IMAGE 换测试镜像名(默认 pinshuo-rpm-test)。
set -euo pipefail

root=$(cd "$(dirname "$0")/../.." && pwd)
version=""
release=1
while [ $# -gt 0 ]; do
    case $1 in
        --version) version=${2:?}; shift 2 ;;
        --release) release=${2:?}; shift 2 ;;
        *) echo "usage: $0 [--version X.Y.Z] [--release N]" >&2; exit 2 ;;
    esac
done
[ -n "$version" ] || version=$(git -C "$root" describe --tags --match 'v[0-9]*' --abbrev=0 2>/dev/null | sed 's/^v//' || true)
version=${version:-0.1.0}
[[ "$version" =~ ^[0-9]+\.[0-9]+\.[0-9]+$ ]] || { echo "error: --version must be X.Y.Z, got '$version'" >&2; exit 2; }

dist=$root/packaging/dist
mkdir -p "$dist/rpm"
"$root/packaging/make-source.sh" --version "$version" --outdir "$dist"

image=${PINSHUO_RPM_IMAGE:-pinshuo-rpm-test}
podman image exists "$image" || podman build --network=host -t "$image" -f "$root/packaging/rpm/Containerfile" "$root/packaging/rpm"

# --network=none:和 COPR 的 rpm 构建一样,没有网络也要能构建。
podman run --rm --network=none --security-opt label=disable \
    -v "$dist:/dist" -v "$root/packaging/rpm:/spec:ro" \
    -e VERSION="$version" -e RELEASE="$release" "$image" bash /spec/in-container.sh
ls -l "$dist/rpm"
