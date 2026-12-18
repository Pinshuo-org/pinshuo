#!/usr/bin/env bash
# Runs the Wanxiang backend in a container with real Wanxiang data and verifies it by typing over gRPC. Results should be checked by a person; this is not an automatic gate.
#
# Usage:
#   backends/wanxiang/tests/smoke-real-wanxiang.sh <Wanxiang data dir> [scheme id]
#
# <Wanxiang data dir> is a copy of a Wanxiang scheme (containing wanxiang.schema.yaml, lua/, wanxiang-lts-zh-hans.gram, etc.).
# The second argument is the scheme id, default wanxiang; to verify Rime Ice and Rime Frost (rime_ice, rime_frost), prepare the data with scripts/prepare-rime-data.sh.
# The environment variables PINSHUO_SMOKE_CARGO_VOLUME and PINSHUO_SMOKE_TARGET_VOLUME can replace the cargo cache volume and the build output volume,
# to avoid sharing volumes with other tests running at the same time.
# It is mounted as the container's writable user directory: deployment output build/ and the user dictionary are written there, so use a dedicated copy and do not point it at a directory in use.
# The first run deploys the Wanxiang scheme, which can take from over ten seconds to several minutes.
set -euo pipefail

data=${1:?usage: smoke-real-wanxiang.sh <Wanxiang data dir> [scheme id]}
schema=${2:-wanxiang}
[ -f "$data/$schema.schema.yaml" ] || { echo "$data has no $schema.schema.yaml" >&2; exit 2; }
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
