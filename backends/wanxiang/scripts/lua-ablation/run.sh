#!/usr/bin/env bash
# 万象延迟消融实验的驱动脚本。所有变体各起一个独立容器和套接字,不碰线上 pinshuo-wanxiang。
#
#   run.sh up   <变体名 ...|all>     生成变体数据目录并起容器(每批 4 个,等套接字出现)
#   run.sh down                      停掉并删除全部 plt-* 容器
#   run.sh status                    列出变体容器、套接字、内存
#
# 环境变量:PLT_WORK(工作目录,默认 ~/.cache/pinshuo-lua-ablation)、PLT_BASE(基础万象数据目录)、
#          PLT_IMAGE(镜像,默认与线上同一个)、PLT_MEM(每个容器内存上限,默认 1536m,与 deploy/limits.env 一致)。
set -euo pipefail
here=$(cd "$(dirname "$0")" && pwd)
WORK=${PLT_WORK:-$HOME/.cache/pinshuo-lua-ablation}
BASE=${PLT_BASE:-$HOME/.local/share/pinshuo/wanxiang}
IMAGE=${PLT_IMAGE:-localhost/pinshuo-backend-wanxiang:local}
MEM=${PLT_MEM:-1536m}
RUN=$WORK/run
DATA=$WORK/data
mkdir -p "$RUN" "$DATA"

all_names() { python3 -I "$here/gen_variants.py" --list | awk '{print $1}'; }

start_one() {
  local v=$1 mc args=()
  mc=$(sed -n 's/^max_candidates=//p' "$DATA/$v/.variant")
  [ -n "$mc" ] && args+=(--max-candidates "$mc")
  podman rm -f "plt-$v" >/dev/null 2>&1 || true
  rm -f "$RUN/$v.sock"
  podman run -d --name "plt-$v" --init --memory "$MEM" --memory-swap "$MEM" --stop-signal SIGINT \
    --userns=keep-id:uid=1000,gid=1000 --security-opt label=disable \
    -v "$RUN:/run/pinshuo" -v "$DATA/$v:/var/lib/pinshuo/wanxiang" \
    "$IMAGE" --listen "unix:/run/pinshuo/$v.sock" --engine-id "$v" \
    --user-data-dir /var/lib/pinshuo/wanxiang "${args[@]}" >/dev/null
}

wait_sock() {
  local v=$1 i
  for i in $(seq 1 300); do
    [ -S "$RUN/$v.sock" ] && return 0
    sleep 1
  done
  echo "超时:$v 的套接字没有出现" >&2
  podman logs "plt-$v" 2>&1 | tail -5 >&2
  return 1
}

case ${1:-} in
  up)
    shift
    names=("$@")
    [ "${names[0]:-}" = all ] && mapfile -t names < <(all_names)
    python3 -I "$here/gen_variants.py" "$BASE" "$DATA" "${names[@]}" >/dev/null
    for ((i = 0; i < ${#names[@]}; i += 4)); do
      batch=("${names[@]:i:4}")
      for v in "${batch[@]}"; do start_one "$v"; done
      for v in "${batch[@]}"; do wait_sock "$v"; echo "就绪 $v"; done
    done
    ;;
  down)
    podman ps -a --format '{{.Names}}' | grep '^plt-' | xargs -r podman rm -f >/dev/null
    rm -f "$RUN"/*.sock
    echo "已清理"
    ;;
  status)
    podman stats --no-stream --format '{{.Name}} {{.MemUsage}} {{.CPUPerc}}' $(podman ps --format '{{.Names}}' | grep '^plt-') 2>/dev/null || true
    ls "$RUN"
    ;;
  *) sed -n 2,10p "$0"; exit 2 ;;
esac
