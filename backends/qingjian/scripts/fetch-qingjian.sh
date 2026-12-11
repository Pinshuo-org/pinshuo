#!/usr/bin/env bash
# 把青简源码检出到 backends/qingjian-src,版本固定在 QINGJIAN_REF(已忽略,不提交)。
# Containerfile 在构建阶段自己做同样的事;本机要直接 cargo check 时先跑这个。
# 环境变量 QINGJIAN_GIT_URL 可以换成镜像或本地克隆(默认 GitHub)。
set -euo pipefail
url=${QINGJIAN_GIT_URL:-https://github.com/qingjian-team/qingjian.git}
here=$(cd "$(dirname "${BASH_SOURCE[0]}")/.." && pwd)
ref=$(tr -d '[:space:]' < "$here/QINGJIAN_REF")
dest="$here/../qingjian-src"
# 已经检出在这个提交上就不再联网(本地先取过、再 COPY 进构建上下文时用得上)。
if [ -d "$dest/.git" ] && [ "$(git -C "$dest" rev-parse HEAD 2>/dev/null)" = "$ref" ]; then
  echo "青简 $ref 已在 $dest" >&2
  exit 0
fi
mkdir -p "$dest"
[ -d "$dest/.git" ] || {
  git -C "$dest" init -q
  git -C "$dest" remote add origin "$url"
}
git -C "$dest" remote set-url origin "$url"
git -C "$dest" fetch --depth 1 origin "$ref"
git -C "$dest" checkout -q FETCH_HEAD
echo "青简 $ref -> $dest" >&2
