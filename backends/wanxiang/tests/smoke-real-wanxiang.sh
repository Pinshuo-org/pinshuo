#!/usr/bin/env bash
# 用真实万象数据在容器里跑万象后端,并经 gRPC 打字验证。结果要人工看,不属于自动门禁。
#
# 用法:
#   backends/wanxiang/tests/smoke-real-wanxiang.sh <万象数据目录>
#
# <万象数据目录> 是一份万象方案(含 wanxiang.schema.yaml、lua/、wanxiang-lts-zh-hans.gram 等)的拷贝。
# 它会被挂成容器里的可写用户目录:部署产物 build/ 和用户词库会写进去,所以请用专用拷贝,不要指向正在用的目录。
# 首次运行要部署万象方案,可能要十几秒到几分钟。
set -euo pipefail

data=${1:?用法: smoke-real-wanxiang.sh <万象数据目录>}
[ -f "$data/wanxiang.schema.yaml" ] || { echo "$data 里没有 wanxiang.schema.yaml" >&2; exit 2; }

here=$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)
repo=$(cd "$here/../../.." && pwd)
backend_image=${PINSHUO_WANXIANG_IMAGE:-pinshuo-backend-wanxiang:local}
toolchain_image=${PINSHUO_WANXIANG_TOOLCHAIN_IMAGE:-pinshuo-wanxiang-toolchain:local}
name=pinshuo-wanxiang-smoke-$$
run_dir=$(mktemp -d)

cleanup() {
  podman logs "$name" 2>&1 | tail -20 >&2 || true
  podman rm -f "$name" >/dev/null 2>&1 || true
  rm -rf "$run_dir"
}
trap cleanup EXIT

podman build -f "$repo/backends/wanxiang/Containerfile" -t "$backend_image" "$repo" >&2
podman build --target toolchain -t "$toolchain_image" -f "$repo/backends/wanxiang/Containerfile" "$repo" >&2

podman run -d --name "$name" --init \
  --userns keep-id:uid=1000,gid=1000 --security-opt label=disable \
  -v "$run_dir":/run/pinshuo \
  -v "$data":/var/lib/pinshuo/wanxiang \
  "$backend_image" >/dev/null

podman run --rm --security-opt label=disable \
  -v "$repo":/src:ro \
  -v "$run_dir":/run/pinshuo \
  -v pinshuo-wanxiang-cargo:/usr/local/cargo-home \
  -v pinshuo-wanxiang-target:/target \
  -e CARGO_HOME=/usr/local/cargo-home -e CARGO_TARGET_DIR=/target \
  -e PINSHUO_WANXIANG_SOCKET=/run/pinshuo/wanxiang.sock \
  -w /src "$toolchain_image" \
  cargo test -p pinshuo-backend-wanxiang --locked --test smoke_live -- --ignored --nocapture
