#!/usr/bin/env bash
#
# 冒烟测试:deploy/pinshuo.sh probe 对假后端的行为。不需要 podman、不需要任何真实引擎。
# 用法: bash deploy/tests/probe-smoke.sh
#
# 起几个假后端(unix socket),写一份临时的 Gateway 配置,检查:
#   - 合规的后端通过,没起的后端跳过,整体退出码 0;
#   - 后端缺少按类型要求的特性(xunfei 要有 exclusive)时失败,退出码 1;
#   - 配置里没有的后端 id 退出码 2。

set -euo pipefail

HERE=$(cd -- "$(dirname -- "${BASH_SOURCE[0]}")" && pwd)
ROOT=$(cd -- "$HERE/../.." && pwd)
cd "$ROOT"

cargo build -q -p pinshuo-backend-fake -p pinshuo-probe
FAKE="$ROOT/target/debug/pinshuo-backend-fake"
export PINSHUO_PROBE_BIN="$ROOT/target/debug/pinshuo-probe"

WORK=$(mktemp -d)
pids=()
cleanup() {
  for pid in "${pids[@]}"; do kill "$pid" 2>/dev/null || true; done
  rm -rf "$WORK"
}
trap cleanup EXIT

export PINSHUO_RUN_DIR="$WORK/run"
mkdir -p "$PINSHUO_RUN_DIR"

start_fake() { # <id> <fake 参数...>
  local id=$1
  shift
  "$FAKE" --listen "unix:$PINSHUO_RUN_DIR/$id.sock" --engine-id "$id" "$@" >/dev/null 2>&1 &
  pids+=("$!")
}

wait_for_socket() {
  local i=0
  while [ ! -S "$PINSHUO_RUN_DIR/$1.sock" ]; do
    i=$((i + 1))
    [ "$i" -lt 50 ] || { echo "等不到 $1.sock" >&2; exit 1; }
    sleep 0.1
  done
}

cat >"$WORK/gateway.toml" <<'TOML'
[gateway]
listen = "unix:/run/pinshuo/gateway.sock"

[[backend]]
id = "doubao"
address = "unix:/run/pinshuo/doubao.sock"

[[backend]]
id = "wanxiang"
address = "unix:/run/pinshuo/wanxiang.sock"

# 没起的后端:应该被跳过,不算失败。
[[backend]]
id = "sogou"
address = "unix:/run/pinshuo/sogou.sock"

[[backend]]
id = "xunfei"
address = "unix:/run/pinshuo/xunfei.sock"
TOML
export PINSHUO_GATEWAY_CONFIG="$WORK/gateway.toml"

start_fake doubao # 缺省声明拼音和语音,同一个引擎,互斥
start_fake wanxiang --capability pinyin
# xunfei 按类型要求拼音、语音和 exclusive;这台假后端只声明语音,应当失败。
start_fake xunfei --capability speech
for id in doubao wanxiang xunfei; do wait_for_socket "$id"; done

fail() { echo "FAIL: $*" >&2; exit 1; }

# 1. 合规的两个后端:通过;sogou 没起:跳过。
out=$(bash deploy/pinshuo.sh probe doubao wanxiang sogou) || fail "合规的后端应该通过"
grep -q '通过 2,失败 0,跳过 1' <<<"$out" || fail "结果统计不对:$out"

# 2. xunfei 缺特性:失败,退出码 1。
set +e
out=$(bash deploy/pinshuo.sh probe xunfei 2>&1)
code=$?
set -e
[ "$code" -eq 1 ] || fail "缺特性的后端应退出 1,实际 $code:$out"
grep -q '失败 1' <<<"$out" || fail "应统计 1 个失败:$out"
grep -q 'feature.pinshuo.dev/pinyin' <<<"$out" || fail "应指出缺的特性:$out"

# 3. 不在配置里的 id:退出码 2。
set +e
bash deploy/pinshuo.sh probe nosuch >/dev/null 2>&1
code=$?
set -e
[ "$code" -eq 2 ] || fail "未知的后端 id 应退出 2,实际 $code"

# 4. -- 之后的选项传给校验程序:json 输出。
out=$(bash deploy/pinshuo.sh probe wanxiang -- --format json) || fail "json 输出应通过"
grep -q '"engine_id": "wanxiang"' <<<"$out" || fail "应带 json 报告:$out"

echo "probe 冒烟测试通过"
