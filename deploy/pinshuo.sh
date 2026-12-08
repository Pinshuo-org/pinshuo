#!/usr/bin/env bash
#
# 拼说容器编排脚本(rootless podman,不依赖 podman.socket 或 docker-compose)。
# 用法: bash deploy/pinshuo.sh <build|up|down|status|logs> [选项]

set -euo pipefail

DEPLOY_DIR=$(cd -- "$(dirname -- "${BASH_SOURCE[0]}")" && pwd)
ROOT=$(cd -- "$DEPLOY_DIR/.." && pwd)

GATEWAY_IMAGE=${PINSHUO_GATEWAY_IMAGE:-pinshuo-gateway:local}
DOUBAO_IMAGE=${PINSHUO_DOUBAO_IMAGE:-pinshuo-backend-doubao:saga-test}
GATEWAY_CONTAINER=${PINSHUO_GATEWAY_CONTAINER:-pinshuo-gateway}
DOUBAO_CONTAINER=${PINSHUO_DOUBAO_CONTAINER:-pinshuo-doubao}
ASR_IMAGE=${PINSHUO_ASR_IMAGE:-pinshuo-backend-asr:local}
# 语音适配后端的引擎:引擎标识 = 宿主机上识别服务的 socket 目录名(在 $XDG_RUNTIME_DIR 下,socket 固定为 api.sock)。
# 容器名为 pinshuo-asr-<引擎标识>,Gateway 配置里的后端 id 与引擎标识相同。
ASR_ENGINES_DEFAULT="local funasr azure xunfei qwen"

UID_NUM=$(id -u)
DEFAULT_RUNTIME_DIR=${XDG_RUNTIME_DIR:-/run/user/$UID_NUM}
DEFAULT_DATA_DIR=${XDG_DATA_HOME:-$HOME/.local/share}

RUN_DIR=${PINSHUO_RUN_DIR:-$DEFAULT_RUNTIME_DIR/pinshuo}
GATEWAY_CONFIG=${PINSHUO_GATEWAY_CONFIG:-$DEPLOY_DIR/gateway.toml}
PREFIX_DIR=${PINSHUO_PREFIX:-$DEFAULT_DATA_DIR/pinshuo/prefix}
BRIDGE_EXE=${PINSHUO_BRIDGE:-$DEFAULT_DATA_DIR/pinshuo/bridge.exe}
PULSE_SOCKET=${PINSHUO_PULSE_SOCKET:-$DEFAULT_RUNTIME_DIR/pulse/native}

ENGINE_REL="drive_c/Doubao/versions/v1.1.1.12/ImeService.exe"
SOCK_PATH_MAX=107

usage() {
  cat <<'USAGE'
用法: bash deploy/pinshuo.sh <命令> [参数]

命令:
  build [all|gateway|doubao|asr]   构建镜像(默认 all)
  up [--gateway-only]          启动容器编排(--gateway-only 只启动 Gateway,不启动任何后端)
  down                         停止并清理容器,以及遗留的 Unix socket
  status                       查看容器状态与 socket 通路
  logs <gateway|doubao|引擎标识>  查看容器日志

常用环境变量:
  PINSHUO_RUN_DIR         共享 socket 目录(默认 $XDG_RUNTIME_DIR/pinshuo)
  PINSHUO_GATEWAY_CONFIG  Gateway 配置路径(默认 deploy/gateway.toml)
  PINSHUO_PREFIX          拼说专用 Wine 前缀目录(默认 $XDG_DATA_HOME/pinshuo/prefix)
  PINSHUO_BRIDGE          bridge.exe 路径(默认 $XDG_DATA_HOME/pinshuo/bridge.exe)
  PINSHUO_PULSE_SOCKET    PulseAudio/PipeWire 套接字(默认 $XDG_RUNTIME_DIR/pulse/native)
  PINSHUO_GATEWAY_IMAGE   Gateway 镜像(默认 pinshuo-gateway:local)
  PINSHUO_DOUBAO_IMAGE    豆包后端镜像(默认 pinshuo-backend-doubao:saga-test)
  PINSHUO_ASR_IMAGE       语音适配后端镜像(默认 pinshuo-backend-asr:local)
  PINSHUO_ASR_ENGINES     要启动的语音适配后端,空格分隔(local funasr azure xunfei qwen);none 为不启动;
                          未设置时启动宿主机识别服务 socket 存在的那些
USAGE
}

die() {
  printf 'pinshuo: %s\n' "$*" >&2
  exit 1
}

die_usage() {
  printf 'pinshuo: %s\n' "$*" >&2
  exit 2
}

require_podman() {
  command -v podman >/dev/null 2>&1 || die_usage "找不到 podman"
}

container_running() {
  local name=$1
  podman container exists "$name" && [ "$(podman inspect -f '{{.State.Running}}' "$name")" = "true" ]
}

remove_stopped_container() {
  local name=$1
  if podman container exists "$name"; then
    if [ "$(podman inspect -f '{{.State.Running}}' "$name")" = "true" ]; then
      return 1
    fi
    podman rm "$name" >/dev/null
  fi
  return 0
}

stop_and_remove_container() {
  local name=$1
  if ! podman container exists "$name"; then
    return 0
  fi
  if [ "$(podman inspect -f '{{.State.Running}}' "$name")" = "true" ]; then
    podman stop -t 10 "$name" >/dev/null
  fi
  podman rm "$name" >/dev/null
}

check_sock_len() {
  local path=$1
  local len=${#path}
  if [ "$len" -gt "$SOCK_PATH_MAX" ]; then
    die_usage "Unix socket 路径过长($len > $SOCK_PATH_MAX 字节): $path,请缩短 PINSHUO_RUN_DIR"
  fi
}

asr_service_dir() {
  case "$1" in
    local) printf 'local-asr-service' ;;
    funasr) printf 'funasr-asr-service' ;;
    azure) printf 'azure-speech-service' ;;
    xunfei) printf 'xunfei-speech-service' ;;
    qwen) printf 'qwen-asr-service' ;;
    *) return 1 ;;
  esac
}

# 要启动的语音适配后端。PINSHUO_ASR_ENGINES 给出(空格分隔,none 表示不启动);
# 未设置时取默认清单里宿主机识别服务 socket 存在的那些。
asr_engines() {
  local list=${PINSHUO_ASR_ENGINES-}
  local id dir
  if [ -n "$list" ]; then
    [ "$list" = "none" ] && return 0
    printf '%s\n' $list
    return 0
  fi
  for id in $ASR_ENGINES_DEFAULT; do
    dir=$(asr_service_dir "$id")
    if [ -S "$DEFAULT_RUNTIME_DIR/$dir/api.sock" ]; then
      printf '%s\n' "$id"
    fi
  done
}

asr_container() {
  printf 'pinshuo-asr-%s' "$1"
}

start_asr_engine() {
  local id=$1
  local dir
  dir=$(asr_service_dir "$id") || die_usage "未知语音引擎: $id(可选 ${ASR_ENGINES_DEFAULT// /|})"
  local host_dir="$DEFAULT_RUNTIME_DIR/$dir"
  local sock="$RUN_DIR/$id.sock"
  local name
  name=$(asr_container "$id")
  [ -S "$host_dir/api.sock" ] || die_usage "找不到 $id 识别服务的 socket: $host_dir/api.sock(先启动它的 systemd 用户服务)"
  podman image exists "$ASR_IMAGE" || die_usage "镜像不存在: $ASR_IMAGE(先运行 bash deploy/pinshuo.sh build asr)"
  check_sock_len "$sock"
  if container_running "$name"; then
    die_usage "容器已在运行: $name(如需重启请先运行 bash deploy/pinshuo.sh down)"
  fi
  remove_stopped_container "$name"
  if [ -e "$sock" ] || [ -L "$sock" ]; then
    die_usage "发现残留的 socket 路径: $sock(请先运行 bash deploy/pinshuo.sh down 或手动清理)"
  fi
  local mounts=(-v "$RUN_DIR:/run/pinshuo" -v "$host_dir:/run/asr")
  local envs=()
  local cmd=(--listen "unix:/run/pinshuo/$id.sock" --engine-id "$id" --socket /run/asr/api.sock)
  if [ -S "$PULSE_SOCKET" ]; then
    mounts+=(-v "$PULSE_SOCKET:/tmp/pulse-native")
    envs+=(-e PULSE_SERVER=unix:/tmp/pulse-native)
    cmd+=(--level-command "parec --raw --format=s16le --rate=8000 --channels=1 --latency-msec=40")
  fi
  podman run -d --name "$name" \
    --stop-signal SIGINT \
    --userns=keep-id:uid=1000,gid=1000 --security-opt label=disable \
    "${mounts[@]}" "${envs[@]}" \
    "$ASR_IMAGE" "${cmd[@]}" >/dev/null
}

cmd_build() {
  require_podman
  local target=${1:-all}
  case "$target" in
    all)
      podman build -f "$ROOT/gateway/Containerfile" -t "$GATEWAY_IMAGE" "$ROOT"
      podman build -f "$ROOT/backends/doubao/Containerfile" -t "$DOUBAO_IMAGE" "$ROOT"
      podman build -f "$ROOT/backends/asr/Containerfile" -t "$ASR_IMAGE" "$ROOT"
      ;;
    gateway)
      podman build -f "$ROOT/gateway/Containerfile" -t "$GATEWAY_IMAGE" "$ROOT"
      ;;
    doubao)
      podman build -f "$ROOT/backends/doubao/Containerfile" -t "$DOUBAO_IMAGE" "$ROOT"
      ;;
    asr)
      podman build -f "$ROOT/backends/asr/Containerfile" -t "$ASR_IMAGE" "$ROOT"
      ;;
    *)
      die_usage "未知构建目标: $target(可选 all|gateway|doubao|asr)"
      ;;
  esac
}

cmd_up() {
  require_podman
  local gateway_only=0
  while [ "$#" -gt 0 ]; do
    case "$1" in
      --gateway-only)
        gateway_only=1
        shift
        ;;
      *)
        die_usage "未知参数: $1"
        ;;
    esac
  done

  [ -f "$GATEWAY_CONFIG" ] || die_usage "Gateway 配置文件不存在: $GATEWAY_CONFIG"
  podman image exists "$GATEWAY_IMAGE" || die_usage "镜像不存在: $GATEWAY_IMAGE(先运行 bash deploy/pinshuo.sh build gateway)"

  mkdir -p -m 0700 "$RUN_DIR"
  local gw_sock="$RUN_DIR/gateway.sock"
  local db_sock="$RUN_DIR/doubao.sock"
  check_sock_len "$gw_sock"
  check_sock_len "$db_sock"

  if container_running "$GATEWAY_CONTAINER"; then
    die_usage "容器已在运行: $GATEWAY_CONTAINER(如需重启请先运行 bash deploy/pinshuo.sh down)"
  fi
  remove_stopped_container "$GATEWAY_CONTAINER"

  if [ -e "$gw_sock" ] || [ -L "$gw_sock" ]; then
    die_usage "发现残留的 socket 路径: $gw_sock(请先运行 bash deploy/pinshuo.sh down 或手动清理)"
  fi

  if [ "$gateway_only" -eq 0 ]; then
    podman image exists "$DOUBAO_IMAGE" || die_usage "镜像不存在: $DOUBAO_IMAGE(先运行 bash deploy/pinshuo.sh build doubao)"
    if container_running "$DOUBAO_CONTAINER"; then
      die_usage "容器已在运行: $DOUBAO_CONTAINER(如需重启请先运行 bash deploy/pinshuo.sh down)"
    fi
    remove_stopped_container "$DOUBAO_CONTAINER"

    if [ -e "$db_sock" ] || [ -L "$db_sock" ]; then
      die_usage "发现残留的 socket 路径: $db_sock(请先运行 bash deploy/pinshuo.sh down 或手动清理)"
    fi

    [ -f "$PREFIX_DIR/$ENGINE_REL" ] || die_usage "缺少拼说专用豆包前缀($PREFIX_DIR/$ENGINE_REL);可用 PINSHUO_PREFIX 指定,或加 --gateway-only 仅启动 Gateway"
    [ -f "$BRIDGE_EXE" ] || die_usage "缺少 bridge.exe: $BRIDGE_EXE;可用 PINSHUO_BRIDGE 指定,或加 --gateway-only 仅启动 Gateway"
    [ -S "$PULSE_SOCKET" ] || die_usage "缺少音频套接字: $PULSE_SOCKET(可用 PINSHUO_PULSE_SOCKET 指定)"

    podman run -d --name "$DOUBAO_CONTAINER" --init \
      --stop-signal SIGINT \
      --userns=keep-id:uid=1000,gid=1000 --security-opt label=disable \
      -v "$RUN_DIR:/run/pinshuo" \
      -v "$PREFIX_DIR:/var/lib/pinshuo/prefix" \
      -v "$BRIDGE_EXE:/opt/pinshuo/bridge/bridge.exe:ro" \
      -v "$PULSE_SOCKET:/tmp/pulse-native" \
      -e PULSE_SERVER=unix:/tmp/pulse-native \
      "$DOUBAO_IMAGE" >/dev/null

    local engine
    while IFS= read -r engine; do
      [ -n "$engine" ] || continue
      start_asr_engine "$engine"
    done < <(asr_engines)
  fi

  podman run -d --name "$GATEWAY_CONTAINER" \
    --stop-signal SIGINT \
    --userns=keep-id:uid=1000,gid=1000 --security-opt label=disable \
    -v "$RUN_DIR:/run/pinshuo" \
    -v "$GATEWAY_CONFIG:/etc/pinshuo/gateway.toml:ro" \
    "$GATEWAY_IMAGE" >/dev/null

  local i=0
  while [ ! -S "$gw_sock" ]; do
    if ! container_running "$GATEWAY_CONTAINER"; then
      podman logs "$GATEWAY_CONTAINER" >&2 || true
      die "Gateway 启动失败并已退出"
    fi
    i=$((i + 1))
    [ "$i" -lt 50 ] || die "等待 Gateway socket 超时: $gw_sock"
    sleep 0.2
  done

  printf '已启动。前端连接环境变量:\n  export PINSHUO_GATEWAY_ADDR=unix:%s\n' "$gw_sock"
}

cmd_down() {
  require_podman
  stop_and_remove_container "$GATEWAY_CONTAINER"
  stop_and_remove_container "$DOUBAO_CONTAINER"
  local id
  for id in $ASR_ENGINES_DEFAULT; do
    stop_and_remove_container "$(asr_container "$id")"
  done
  for sock in "$RUN_DIR/gateway.sock" "$RUN_DIR/doubao.sock" "$RUN_DIR"/{local,funasr,azure,xunfei,qwen}.sock; do
    if [ -S "$sock" ]; then
      rm -f -- "$sock"
    fi
  done
  printf '已停止并清理拼说容器。\n'
}

cmd_status() {
  require_podman
  podman ps -a --filter "name=^(${GATEWAY_CONTAINER}|${DOUBAO_CONTAINER}|pinshuo-asr-.*)$" \
    --format 'table {{.Names}}\t{{.Status}}\t{{.Image}}'
  printf '\nRun dir: %s\n' "$RUN_DIR"
  for sock in gateway.sock doubao.sock local.sock funasr.sock azure.sock xunfei.sock qwen.sock; do
    if [ -S "$RUN_DIR/$sock" ]; then
      printf '  %s: present (%s)\n' "$sock" "$(stat -c '%a %U:%G' "$RUN_DIR/$sock")"
    else
      printf '  %s: absent\n' "$sock"
    fi
  done
}

cmd_logs() {
  require_podman
  local target=${1:-}
  case "$target" in
    gateway)
      podman logs "$GATEWAY_CONTAINER"
      ;;
    doubao)
      printf '提示:豆包容器原始日志可能包含 bridge.exe 的 stderr,请勿直接外传。\n' >&2
      podman logs "$DOUBAO_CONTAINER"
      ;;
    local|funasr|azure|xunfei|qwen)
      podman logs "$(asr_container "$target")"
      ;;
    *)
      die_usage "请指定 logs 目标: gateway、doubao 或语音引擎(local funasr azure xunfei qwen)"
      ;;
  esac
}

case "${1:-}" in
  build)
    shift
    cmd_build "$@"
    ;;
  up)
    shift
    cmd_up "$@"
    ;;
  down)
    shift
    cmd_down "$@"
    ;;
  status)
    shift
    cmd_status "$@"
    ;;
  logs)
    shift
    cmd_logs "$@"
    ;;
  -h|--help|"")
    usage
    ;;
  *)
    usage >&2
    exit 2
    ;;
esac
