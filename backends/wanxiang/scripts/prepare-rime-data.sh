#!/usr/bin/env bash
# 准备 Rime 方案样例的数据:雾凇(rime-ice)、白霜(rime-frost)。
#
# 用法:
#   backends/wanxiang/scripts/prepare-rime-data.sh <ice|frost|all> [目标目录]
#
# 把上游仓库浅克隆到 $PINSHUO_DATA/<id>(默认 ~/.local/share/pinshuo/rime-ice、rime-frost),
# deploy/pinshuo.sh 默认就从这里读(PINSHUO_RIME_ICE_DIR、PINSHUO_RIME_FROST_DIR 可改)。
# 只给一个方案时可以带第二个参数指定目标目录。目录已存在且是 git 检出时,只做 `git pull --ff-only` 更新。
#
# 这是专用拷贝:librime 会往里面写部署产物 build/ 和用户词库(*.userdb),不要指向正在用的 Rime 目录。
# 许可证:雾凇和白霜是 GPL-3.0,数据只在你本机,不进镜像;再分发前先看 docs/compliance/。
set -euo pipefail

which=${1:?用法: prepare-rime-data.sh <ice|frost|all> [目标目录]}
dest_override=${2:-}
data_root=${PINSHUO_DATA:-${XDG_DATA_HOME:-$HOME/.local/share}/pinshuo}

prepare() {
  local id=$1 url=$2 schema=$3 dest=$4
  if [ -d "$dest/.git" ]; then
    echo "更新 $id:$dest" >&2
    git -C "$dest" pull --ff-only
  elif [ -e "$dest" ] && [ -n "$(ls -A "$dest" 2>/dev/null)" ]; then
    echo "$dest 已存在且不是空目录,也不是 git 检出;不覆盖" >&2
    return 1
  else
    echo "克隆 $id:$url -> $dest" >&2
    mkdir -p "$(dirname "$dest")"
    git clone --depth 1 "$url" "$dest"
  fi
  [ -f "$dest/$schema.schema.yaml" ] || { echo "$dest 里没有 $schema.schema.yaml,上游目录结构变了?" >&2; return 1; }
  # 部署产物目录要能写(librime 在这里生成 build/)。上游仓库可能带着空的 build/.gitkeep,保留即可。
  mkdir -p "$dest/build"
  echo "$id 就绪:$dest(方案 $schema)" >&2
}

case "$which" in
  ice)   prepare rime-ice   https://github.com/iDvel/rime-ice.git     rime_ice   "${dest_override:-$data_root/rime-ice}" ;;
  frost) prepare rime-frost https://github.com/gaboolic/rime-frost.git rime_frost "${dest_override:-$data_root/rime-frost}" ;;
  all)
    [ -z "$dest_override" ] || { echo "all 不接受目标目录" >&2; exit 2; }
    prepare rime-ice   https://github.com/iDvel/rime-ice.git     rime_ice   "$data_root/rime-ice"
    prepare rime-frost https://github.com/gaboolic/rime-frost.git rime_frost "$data_root/rime-frost"
    ;;
  *) echo "未知方案 $which(ice、frost 或 all)" >&2; exit 2 ;;
esac
