#!/usr/bin/env bash
#
# Smoke test: how deploy/pinshuo.sh probe behaves against fake backends. Needs no podman and no real engine.
# Usage: bash deploy/tests/probe-smoke.sh
#
# Starts a few fake backends (unix sockets), writes a temporary Gateway config, and checks:
#   - compliant backends pass, backends that are not running are skipped, overall exit code 0;
#   - a backend missing a feature required for its type (xunfei needs exclusive) fails, exit code 1;
#   - a backend id not in the config exits with code 2.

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

start_fake() { # <id> <fake args...>
  local id=$1
  shift
  "$FAKE" --listen "unix:$PINSHUO_RUN_DIR/$id.sock" --engine-id "$id" "$@" >/dev/null 2>&1 &
  pids+=("$!")
}

wait_for_socket() {
  local i=0
  while [ ! -S "$PINSHUO_RUN_DIR/$1.sock" ]; do
    i=$((i + 1))
    [ "$i" -lt 50 ] || { echo "timed out waiting for $1.sock" >&2; exit 1; }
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

# Backend not running: should be skipped, not counted as a failure.
[[backend]]
id = "sogou"
address = "unix:/run/pinshuo/sogou.sock"

[[backend]]
id = "xunfei"
address = "unix:/run/pinshuo/xunfei.sock"
TOML
export PINSHUO_GATEWAY_CONFIG="$WORK/gateway.toml"

start_fake doubao # declares pinyin and speech by default, one engine, mutually exclusive
start_fake wanxiang --capability pinyin
# xunfei requires pinyin, speech and exclusive by type; this fake backend declares only speech, so it should fail.
start_fake xunfei --capability speech
for id in doubao wanxiang xunfei; do wait_for_socket "$id"; done

fail() { echo "FAIL: $*" >&2; exit 1; }

# 1. Two compliant backends: pass; sogou is not running: skipped.
out=$(bash deploy/pinshuo.sh probe doubao wanxiang sogou) || fail "compliant backends should pass"
grep -q 'passed 2, failed 0, skipped 1' <<<"$out" || fail "wrong result summary: $out"

# 2. xunfei is missing a feature: fail, exit code 1.
set +e
out=$(bash deploy/pinshuo.sh probe xunfei 2>&1)
code=$?
set -e
[ "$code" -eq 1 ] || fail "a backend missing a feature should exit 1, got $code: $out"
grep -q 'failed 1' <<<"$out" || fail "should count 1 failure: $out"
grep -q 'feature.pinshuo.dev/pinyin' <<<"$out" || fail "should name the missing feature: $out"

# 3. An id not in the config: exit code 2.
set +e
bash deploy/pinshuo.sh probe nosuch >/dev/null 2>&1
code=$?
set -e
[ "$code" -eq 2 ] || fail "an unknown backend id should exit 2, got $code"

# 4. Options after -- go to the probe program: json output.
out=$(bash deploy/pinshuo.sh probe wanxiang -- --format json) || fail "json output should pass"
grep -q '"engine_id": "wanxiang"' <<<"$out" || fail "should include a json report: $out"

echo "probe smoke test passed"
