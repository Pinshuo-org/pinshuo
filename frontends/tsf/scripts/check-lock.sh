#!/usr/bin/env bash
# 检查 frontends/tsf/Cargo.lock 和清单是否一致,和 CI(workflows/frontends.yml)跑的是同一条命令。
# 共享 crate 加了依赖却没更新锁文件时,这里几秒内就失败,不用等 CI 下载 MSVC CRT 之后才失败。
#   scripts/check-lock.sh
# 失败时:在 frontends/tsf 里运行 cargo metadata --offline(或 cargo update -p <包>),再提交 Cargo.lock。
set -euo pipefail
cd "$(dirname "$0")/.."
command -v cargo >/dev/null 2>&1 || { echo "check-lock: 找不到 cargo" >&2; exit 1; }
if cargo metadata --locked --format-version 1 >/dev/null; then
  echo "check-lock: frontends/tsf/Cargo.lock 与清单一致"
else
  echo "check-lock: frontends/tsf/Cargo.lock 已过期;在 frontends/tsf 里运行 cargo metadata --offline,然后提交 Cargo.lock" >&2
  exit 1
fi
