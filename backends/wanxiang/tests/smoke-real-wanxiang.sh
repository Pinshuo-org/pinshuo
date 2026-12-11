#!/usr/bin/env bash
# 用真实万象数据在容器里跑万象后端,并经 gRPC 打字验证。结果要人工看,不属于自动门禁。
#
# 用法:
#   backends/wanxiang/tests/smoke-real-wanxiang.sh <万象数据目录> [方案标识]
#
# <万象数据目录> 是一份万象方案(含 wanxiang.schema.yaml、lua/、wanxiang-lts-zh-hans.gram 等)的拷贝。
# 第二个参数是方案标识,默认 wanxiang;验证雾凇、白霜传 rime_ice、rime_frost(数据用 scripts/prepare-rime-data.sh 准备)。
# 环境变量 PINSHUO_SMOKE_CARGO_VOLUME、PINSHUO_SMOKE_TARGET_VOLUME 可以换掉 cargo 缓存卷和构建产物卷,
# 避免和同时在跑的别的测试共用一个卷。
# 它会被挂成容器里的可写用户目录:部署产物 build/ 和用户词库会写进去,所以请用专用拷贝,不要指向正在用的目录。
# 首次运行要部署万象方案,可能要十几秒到几分钟。
set -euo pipefail

data=${1:?用法: smoke-real-wanxiang.sh <万象数据目录> [方案标识]}
schema=${2:-wanxiang}
[ -f "$data/$schema.schema.yaml" ] || { echo "$data 里没有 $schema.schema.yaml" >&2; exit 2; }
cargo_volume=${PINSHUO_SMOKE_CARGO_VOLUME:-pinshuo-wanxiang-cargo}
target_volume=${PINSHUO_SMOKE_TARGET_VOLUME:-pinshuo-wanxiang-target}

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
  "$backend_image" \
  --listen unix:/run/pinshuo/wanxiang.sock --engine-id "$schema" --schema "$schema" \
  --user-data-dir /var/lib/pinshuo/wanxiang >/dev/null

podman run --rm --security-opt label=disable \
  -v "$repo":/src:ro \
  -v "$run_dir":/run/pinshuo \
  -v "$cargo_volume":/usr/local/cargo-home \
  -v "$target_volume":/target \
  -e CARGO_HOME=/usr/local/cargo-home -e CARGO_TARGET_DIR=/target \
  -e PINSHUO_WANXIANG_SOCKET=/run/pinshuo/wanxiang.sock \
  -w /src "$toolchain_image" \
  cargo test -p pinshuo-backend-wanxiang --locked --test smoke_live -- --ignored --nocapture
