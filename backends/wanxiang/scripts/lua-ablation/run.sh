#!/usr/bin/env bash
# Driver script for the Wanxiang latency ablation experiment. Every variant gets its own container and socket; the production pinshuo-wanxiang is not touched.
#
#   run.sh up   <variant name ...|all>     generates variant data directories and starts containers (4 per batch, waits for the sockets to appear)
#   run.sh down                      stops and removes all plt-* containers
#   run.sh status                    lists variant containers, sockets and memory
#
# Environment variables: PLT_WORK (working directory, default ~/.cache/pinshuo-lua-ablation), PLT_BASE (base Wanxiang data directory),
#          PLT_IMAGE (image; default is the same as production), PLT_MEM (memory limit per container; default 1536m, matches deploy/limits.env).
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
  echo "timeout: the socket for $v did not appear" >&2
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
      for v in "${batch[@]}"; do wait_sock "$v"; echo "ready $v"; done
    done
    ;;
  down)
    podman ps -a --format '{{.Names}}' | grep '^plt-' | xargs -r podman rm -f >/dev/null
    rm -f "$RUN"/*.sock
    echo "cleaned up"
    ;;
  status)
    podman stats --no-stream --format '{{.Name}} {{.MemUsage}} {{.CPUPerc}}' $(podman ps --format '{{.Names}}' | grep '^plt-') 2>/dev/null || true
    ls "$RUN"
    ;;
  *) sed -n 2,10p "$0"; exit 2 ;;
esac
