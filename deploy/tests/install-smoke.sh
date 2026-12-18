#!/usr/bin/env bash
#
# Smoke test for the one-step install script (deploy/pinshuo-install.sh): starts Gateway and the Wanxiang backend, runs one full path,
# then stops the backend to check that the status becomes unavailable, and restarts it to check recovery. It starts real containers, so it is not part of deploy/tests/install-dry-run.sh.
#
# Usage (run from any directory):
#   deploy/tests/install-smoke.sh                  images come from PINSHUO_REGISTRY and PINSHUO_VERSION (already built in the release pipeline);
#                                                  if they are not set, the local images pinshuo-gateway:local and pinshuo-backend-wanxiang:local are used
#                                                  (run deploy/pinshuo-install.sh build first). Without Wanxiang data, the backend's own test scheme is used:
#                                                  backends/wanxiang/tests/data (mini.schema.yaml, real librime, a dictionary with only a few words)
#   deploy/tests/install-smoke.sh <Wanxiang data dir>    real Wanxiang data: a copy is made in a temp directory first (the backend writes deployment output and lexicons into it), and nihao must produce 你好 as a candidate
#   PINSHUO_SMOKE_DOWNLOAD=1 deploy/tests/install-smoke.sh   the script downloads the real Wanxiang data itself (about 400 MB, needs network)
#
# Verification steps:
#   1. Ready at start  up returns 0 within the time limit (Gateway reachable, Wanxiang backend healthy)
#   2. Backend declares  pinshuo-probe connects to the Wanxiang backend directly: declares pinyin, is healthy, nihao gives candidates
#   3. Through Gateway  pinshuo-latency goes through Gateway with segmented pinyin (resolve) and gets results
#   4. Backend stopped  after the Wanxiang container is stopped, the status exit code is not 0
#   5. Backend recovered  after starting it again, the status exit code is 0 and pinshuo-probe passes again
#
# Prerequisites: rootless podman (or PINSHUO_RUNTIME=docker), cargo (used to build pinshuo-probe and pinshuo-latency).
# It only uses sockets and data in a temp directory. If pinshuo-gateway or pinshuo-wanxiang containers are already running (for example, started by deploy/pinshuo.sh),
# this script leaves them alone and exits.

set -euo pipefail

HERE=$(cd -- "$(dirname -- "${BASH_SOURCE[0]}")" && pwd)
ROOT=$(cd -- "$HERE/../.." && pwd)
INSTALL="$ROOT/deploy/pinshuo-install.sh"
RT=${PINSHUO_RUNTIME:-podman}
WAIT_SECONDS=${PINSHUO_SMOKE_WAIT:-240}

die() { echo "$*" >&2; exit 2; }
command -v "$RT" >/dev/null 2>&1 || die "missing $RT"
command -v cargo >/dev/null 2>&1 || die "missing cargo (needed to build pinshuo-probe and pinshuo-latency)"

if "$RT" ps -a --format '{{.Names}}' | grep -qE '^(pinshuo-gateway|pinshuo-wanxiang)$'; then
  die "pinshuo-gateway or pinshuo-wanxiang container already exists; stop it first (deploy/pinshuo.sh down or pinshuo-install down), then run the smoke test"
fi

TMP=$(mktemp -d "${XDG_RUNTIME_DIR:-${TMPDIR:-/tmp}}/pinshuo-install-smoke.XXXXXX")
export PINSHUO_RUN_DIR="$TMP/run"
DATA="$TMP/data"
# The config and the environment.d file for PINSHUO_GATEWAY_ADDR both live in the temp directory; the real HOME is not touched.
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
  echo "smoke test failed: $*" >&2
  echo "--- recent Wanxiang backend logs ---" >&2
  "$RT" logs --tail 20 pinshuo-wanxiang >&2 2>&1 || true
  echo "--- recent Gateway logs ---" >&2
  "$RT" logs --tail 20 pinshuo-gateway >&2 2>&1 || true
  exit 1
}

# Data: real data (argument or download) or the test scheme.
SCHEMA=wanxiang
EXPECT=(--expect-candidate nihao=你好)
if [ -n "${1:-}" ]; then
  [ -f "$1/wanxiang.schema.yaml" ] || die "$1 has no wanxiang.schema.yaml"
  cp -a "$1/." "$DATA/"
  echo "Using Wanxiang data (copied to a temp directory): $1"
elif [ "${PINSHUO_SMOKE_DOWNLOAD:-0}" = 1 ]; then
  bash "$INSTALL" data "${args[@]}" || fail "downloading Wanxiang data failed"
else
  SCHEMA=mini
  EXPECT=(--expect-candidate ni=你)
  cp -a "$ROOT/backends/wanxiang/tests/data/." "$DATA/"
  args+=(--schema "$SCHEMA")
  echo "Using the test scheme (not Wanxiang data): $ROOT/backends/wanxiang/tests/data"
fi

echo "== Building pinshuo-probe and pinshuo-latency"
(cd "$ROOT" && cargo build --locked -q -p pinshuo-probe -p pinshuo-latency >&2)
PROBE="$ROOT/target/debug/pinshuo-probe"
LATENCY="$ROOT/target/debug/pinshuo-latency"
[ -x "$PROBE" ] && [ -x "$LATENCY" ] || fail "cannot find $PROBE or $LATENCY"
ADDR="unix:$PINSHUO_RUN_DIR/gateway.sock"
BACKEND_ADDR="unix:$PINSHUO_RUN_DIR/wanxiang.sock"

echo "== 1. Ready at start"
PINSHUO_WAIT_SECONDS=$WAIT_SECONDS bash "$INSTALL" up "${args[@]}" --no-data >&2 || fail "up was not ready within ${WAIT_SECONDS} seconds"
bash "$INSTALL" status "${args[@]}" || fail "status exit code is not 0"

echo "== 2. Direct to the Wanxiang backend"
"$PROBE" "$BACKEND_ADDR" --profile pinyin --require feature.pinshuo.dev/pinyin=1 "${EXPECT[@]}" || fail "pinshuo-probe did not pass"

echo "== 3. Segmented pinyin through Gateway"
# Gateway scans the backend directory every 5 seconds, and Wanxiang joins the list a few seconds late: wait until pinshuo-latency succeeds.
deadline=$((SECONDS + 60))
until "$LATENCY" "$ADDR" --rounds 3 --warmup 1 --pinyin nihao --timeout-ms 5000 >"$TMP/latency.out" 2>&1; do
  [ "$SECONDS" -lt "$deadline" ] || { cat "$TMP/latency.out" >&2; fail "pinyin through Gateway did not succeed within 60 seconds"; }
  sleep 2
done
cat "$TMP/latency.out"

echo "== 4. Status is not 0 after the Wanxiang backend stops"
"$RT" stop --time 15 pinshuo-wanxiang >/dev/null
if bash "$INSTALL" status "${args[@]}" >/dev/null 2>&1; then fail "status exit code is still 0 after the Wanxiang backend stopped"; fi
echo "status exit code is not 0, as expected"

echo "== 5. Wanxiang backend recovers"
"$RT" start pinshuo-wanxiang >/dev/null
deadline=$((SECONDS + WAIT_SECONDS))
until "$PROBE" "$BACKEND_ADDR" --profile pinyin "${EXPECT[@]}" >/dev/null 2>&1; do
  [ "$SECONDS" -lt "$deadline" ] || fail "pinshuo-probe did not pass within ${WAIT_SECONDS} seconds after the backend recovered"
  sleep 2
done
bash "$INSTALL" status "${args[@]}" >/dev/null || fail "status exit code is not 0 after the backend recovered"

echo "smoke test passed: ready at start -> backend declaration and candidates -> results through Gateway -> status not 0 after stop -> available after recovery"
