#!/usr/bin/env bash
#
# 一键部署脚本(deploy/pinshuo-install.sh)的冒烟:用它起 Gateway 和万象后端,走完一条完整路径,
# 再停掉后端验证状态变为不可用,重新启动后验证恢复。要真的起容器,不进 deploy/tests/install-dry-run.sh 那一档。
#
# 用法(在任意目录运行):
#   deploy/tests/install-smoke.sh                  镜像取自 PINSHUO_REGISTRY 和 PINSHUO_VERSION(发布流水线里已经构建好);
#                                                  没有设置时用本机镜像 pinshuo-gateway:local 和 pinshuo-backend-wanxiang:local
#                                                  (先 deploy/pinshuo-install.sh build)。没有万象数据时,用后端自带的测试方案
#                                                  backends/wanxiang/tests/data(mini.schema.yaml,真 librime,只有几个字的词典)
#   deploy/tests/install-smoke.sh <万象数据目录>    用真实万象数据:先复制一份到临时目录(后端会往里写部署产物和词库),并要求 nihao 的候选里有 你好
#   PINSHUO_SMOKE_DOWNLOAD=1 deploy/tests/install-smoke.sh   让脚本自己下载真实万象数据(约 400 MB,联网)
#
# 验证顺序:
#   1. 启动就绪      up 在限期内返回 0(Gateway 可连、万象后端健康)
#   2. 后端声明      pinshuo-probe 直连万象后端:声明有拼音,健康,输入 nihao 有候选
#   3. 经 Gateway    pinshuo-latency 经 Gateway 走分段拼音(resolve),有结果
#   4. 后端停止      停掉万象容器后,status 退出码不为 0
#   5. 后端恢复      再启动,status 退出码 0,pinshuo-probe 再次通过
#
# 前置条件:rootless podman(或 PINSHUO_RUNTIME=docker)、cargo(用它构建 pinshuo-probe 和 pinshuo-latency)。
# 只用临时目录里的 socket 和数据;如果已经有 pinshuo-gateway、pinshuo-wanxiang 容器在运行(例如 deploy/pinshuo.sh 起的),
# 本脚本不动它们,直接退出。

set -euo pipefail

HERE=$(cd -- "$(dirname -- "${BASH_SOURCE[0]}")" && pwd)
ROOT=$(cd -- "$HERE/../.." && pwd)
INSTALL="$ROOT/deploy/pinshuo-install.sh"
RT=${PINSHUO_RUNTIME:-podman}
WAIT_SECONDS=${PINSHUO_SMOKE_WAIT:-240}

die() { echo "$*" >&2; exit 2; }
command -v "$RT" >/dev/null 2>&1 || die "缺少 $RT"
command -v cargo >/dev/null 2>&1 || die "缺少 cargo(用来构建 pinshuo-probe 和 pinshuo-latency)"

if "$RT" ps -a --format '{{.Names}}' | grep -qE '^(pinshuo-gateway|pinshuo-wanxiang)$'; then
  die "已有 pinshuo-gateway 或 pinshuo-wanxiang 容器,先关掉(deploy/pinshuo.sh down 或 pinshuo-install down)再冒烟"
fi

TMP=$(mktemp -d "${XDG_RUNTIME_DIR:-${TMPDIR:-/tmp}}/pinshuo-install-smoke.XXXXXX")
export PINSHUO_RUN_DIR="$TMP/run"
DATA="$TMP/data"
# 配置和 PINSHUO_GATEWAY_ADDR 的 environment.d 文件都放在临时目录里,不动真实的 HOME。
export XDG_CONFIG_HOME="$TMP/config"
mkdir -p "$PINSHUO_RUN_DIR" "$DATA" "$XDG_CONFIG_HOME"
export PINSHUO_RUNTIME=$RT
args=(--wanxiang-dir "$DATA" --runtime "$RT")
if [ -z "${PINSHUO_VERSION:-}" ] && [ -z "${PINSHUO_REGISTRY:-}" ]; then args+=(--local); fi

cleanup() {
  local status=$?
  bash "$INSTALL" down --quiet "${args[@]}" >/dev/null 2>&1 || true
  rm -rf "$TMP"
  exit "$status"
}
trap cleanup EXIT

fail() {
  echo "冒烟失败:$*" >&2
  echo "--- 万象后端最近的日志 ---" >&2
  "$RT" logs --tail 20 pinshuo-wanxiang >&2 2>&1 || true
  echo "--- Gateway 最近的日志 ---" >&2
  "$RT" logs --tail 20 pinshuo-gateway >&2 2>&1 || true
  exit 1
}

# 数据:真实数据(参数或下载)或测试方案。
SCHEMA=wanxiang
EXPECT=(--expect-candidate nihao=你好)
if [ -n "${1:-}" ]; then
  [ -f "$1/wanxiang.schema.yaml" ] || die "$1 里没有 wanxiang.schema.yaml"
  cp -a "$1/." "$DATA/"
  echo "使用万象数据(复制到临时目录): $1"
elif [ "${PINSHUO_SMOKE_DOWNLOAD:-0}" = 1 ]; then
  bash "$INSTALL" data "${args[@]}" || fail "下载万象数据失败"
else
  SCHEMA=mini
  EXPECT=(--expect-candidate ni=你)
  cp -a "$ROOT/backends/wanxiang/tests/data/." "$DATA/"
  args+=(--schema "$SCHEMA")
  echo "使用测试方案(不是万象数据): $ROOT/backends/wanxiang/tests/data"
fi

echo "== 构建 pinshuo-probe 和 pinshuo-latency"
(cd "$ROOT" && cargo build --locked -q -p pinshuo-probe -p pinshuo-latency >&2)
PROBE="$ROOT/target/debug/pinshuo-probe"
LATENCY="$ROOT/target/debug/pinshuo-latency"
[ -x "$PROBE" ] && [ -x "$LATENCY" ] || fail "找不到 $PROBE 或 $LATENCY"
ADDR="unix:$PINSHUO_RUN_DIR/gateway.sock"
BACKEND_ADDR="unix:$PINSHUO_RUN_DIR/wanxiang.sock"

echo "== 1. 启动就绪"
PINSHUO_WAIT_SECONDS=$WAIT_SECONDS bash "$INSTALL" up "${args[@]}" --no-data >&2 || fail "up 没有在 ${WAIT_SECONDS} 秒内就绪"
bash "$INSTALL" status "${args[@]}" || fail "status 退出码不为 0"

echo "== 2. 直连万象后端"
"$PROBE" "$BACKEND_ADDR" --profile pinyin --require feature.pinshuo.dev/pinyin=1 "${EXPECT[@]}" || fail "pinshuo-probe 没有通过"

echo "== 3. 经 Gateway 走分段拼音"
# Gateway 每 5 秒扫描一次后端目录,万象晚到几秒才进列表:等到 pinshuo-latency 能跑通。
deadline=$((SECONDS + 60))
until "$LATENCY" "$ADDR" --rounds 3 --warmup 1 --pinyin nihao --timeout-ms 5000 >"$TMP/latency.out" 2>&1; do
  [ "$SECONDS" -lt "$deadline" ] || { cat "$TMP/latency.out" >&2; fail "经 Gateway 的拼音没有在 60 秒内跑通"; }
  sleep 2
done
cat "$TMP/latency.out"

echo "== 4. 停止万象后端后状态不为 0"
"$RT" stop --time 15 pinshuo-wanxiang >/dev/null
if bash "$INSTALL" status "${args[@]}" >/dev/null 2>&1; then fail "万象后端停止后 status 退出码仍是 0"; fi
echo "status 退出码不为 0,符合预期"

echo "== 5. 万象后端恢复"
"$RT" start pinshuo-wanxiang >/dev/null
deadline=$((SECONDS + WAIT_SECONDS))
until "$PROBE" "$BACKEND_ADDR" --profile pinyin "${EXPECT[@]}" >/dev/null 2>&1; do
  [ "$SECONDS" -lt "$deadline" ] || fail "后端恢复后 pinshuo-probe 没有在 ${WAIT_SECONDS} 秒内通过"
  sleep 2
done
bash "$INSTALL" status "${args[@]}" >/dev/null || fail "后端恢复后 status 退出码不为 0"

echo "冒烟通过:启动就绪 → 后端声明和候选 → 经 Gateway 出结果 → 停止后状态不为 0 → 恢复后可用"
