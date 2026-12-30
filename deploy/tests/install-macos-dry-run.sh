#!/usr/bin/env bash
#
# Checks for deploy/macos/pinshuo-install.sh that need neither macOS, a container runtime nor the network.
# Usage: bash deploy/tests/install-macos-dry-run.sh
#
# Puts a fake uname (Darwin), docker, podman and sudo first on PATH, and points HOME at a temporary directory whose name has a space in it
# (like ~/Library/Application Support). A real curl and unzip are used for the data checks, which read file:// URLs, so there is no network access. It checks:
#   - the script parses, shellcheck passes when it is installed, and no GNU-only or bash 4 construct is used (the script must run under macOS bash 3.2 and BSD userland);
#   - the Wanxiang version and both SHA-256 values and URLs equal the ones in deploy/pinshuo-install.sh, and the release-stamp marker is there;
#   - the runtime choice: docker when its daemon answers, podman when only its machine answers, a clear error and nothing changed when neither does, and an explicit --runtime that is not answering;
#   - up with a fake runtime: container names, label, loopback-only port, memory limits, the socket volume, the data directory under Application Support, log options (no max-file=1), no sudo;
#   - the generated Gateway config, and the address file: under XDG_CONFIG_HOME when it is set and not empty, under ~/.config/pinshuo otherwise, one line, no byte order mark;
#   - a same-named container without the label is refused, and our own containers are replaced;
#   - --dry-run runs nothing and writes nothing; uninstall keeps and deletes what it should;
#   - Wanxiang data: extracted when the checksums match, refused when they do not, and someone else's data is never overwritten;
#   - the Gateway readiness probe (bash /dev/tcp, HTTP/2 preface) against three local servers: one that closes at once, one that stays silent, one that answers.
#
# This does NOT test macOS behaviour: Docker Desktop, OrbStack, Podman machine, bash 3.2 itself, the VM's bind mounts and port publishing, or the input method.

# `A && ok || bad` is used throughout: ok never fails, so it is safe here.
# shellcheck disable=SC2015
set -euo pipefail

HERE=$(cd -- "$(dirname -- "${BASH_SOURCE[0]}")" && pwd)
SCRIPT="$HERE/../macos/pinshuo-install.sh"
LINUX_SCRIPT="$HERE/../pinshuo-install.sh"
[ "$(id -u)" != 0 ] || { echo "Do not run this test as root (the script refuses root)" >&2; exit 2; }

WORK=$(mktemp -d)
PROBE_PID=""
cleanup() {
  [ -z "$PROBE_PID" ] || kill "$PROBE_PID" 2>/dev/null || true
  rm -rf "$WORK"
}
trap cleanup EXIT

STUBS="$WORK/stubs"
LINUXBIN="$WORK/linuxbin"
LOG="$WORK/calls.log"
HOME_DIR="$WORK/home dir"
mkdir -p "$STUBS" "$LINUXBIN" "$HOME_DIR"
: >"$LOG"

# Fake container runtime, used as docker and as podman (the name it is called by decides which FAKE_*_DOWN applies).
# FAKE_CONTAINER: empty (no container), ours (started by this script), foreign (same name, no label). FAKE_RUNNING=0 makes an existing one stopped.
cat >"$STUBS/docker-fake" <<'EOF'
#!/usr/bin/env bash
rt=$(basename "$0")
echo "$rt $*" >>"$FAKE_LOG"
if [ "$rt" = docker ]; then down=${FAKE_DOCKER_DOWN:-0}; else down=${FAKE_PODMAN_DOWN:-0}; fi
case "${1:-}" in
  --version) echo "$rt version 0.0.0-fake" ;;
  info) [ "$down" = 1 ] && exit 1; exit 0 ;;
  image|pull|build|stop|rm|volume|rmi|logs|exec) exit 0 ;;
  run) echo fake-container-id ;;
  container) [ -n "${FAKE_CONTAINER:-}" ] && exit 0 || exit 1 ;;
  inspect)
    case "$*" in
      *State.Running*) [ -n "${FAKE_CONTAINER:-}" ] && [ "${FAKE_RUNNING:-1}" = 1 ] && echo true || echo false ;;
      *Labels*) [ "${FAKE_CONTAINER:-}" = ours ] && echo 1 || echo "" ;;
      *State.Status*) echo exited ;;
      *Config.Image*) echo fake-image ;;
      *) echo "" ;;
    esac ;;
  *) exit 0 ;;
esac
EOF
ln -s "$STUBS/docker-fake" "$STUBS/docker"
ln -s "$STUBS/docker-fake" "$STUBS/podman"
cat >"$STUBS/uname" <<'EOF'
#!/usr/bin/env bash
case "${1:-}" in -m) echo arm64 ;; *) echo Darwin ;; esac
EOF
cat >"$STUBS/sudo" <<'EOF'
#!/usr/bin/env bash
echo "sudo $*" >>"$FAKE_LOG"
exit 1
EOF
cat >"$LINUXBIN/uname" <<'EOF'
#!/usr/bin/env bash
echo Linux
EOF
chmod +x "$STUBS/docker-fake" "$STUBS/uname" "$STUBS/sudo" "$LINUXBIN/uname"

export FAKE_LOG="$LOG"
export HOME="$HOME_DIR"
unset XDG_CONFIG_HOME PINSHUO_RUNTIME PINSHUO_VERSION PINSHUO_WANXIANG_DIR PINSHUO_MEM_WANXIANG PINSHUO_MEM_GATEWAY XDG_DATA_HOME PINSHUO_VOCABULARY_DIR PINSHUO_HISTORY_DIR

PASS=0
FAIL=0
ok() { PASS=$((PASS + 1)); printf '  pass  %s\n' "$1"; }
bad() { FAIL=$((FAIL + 1)); printf '  FAIL  %s\n' "$1"; [ -z "${2:-}" ] || printf '%s\n' "$2" | sed 's/^/        /'; }

# run <command...>: runs with the fake tools first on PATH and no XDG_CONFIG_HOME unless the command sets it; the result goes into OUT and CODE.
run() {
  : >"$LOG"
  set +e
  OUT=$(env -u XDG_CONFIG_HOME PATH="$STUBS:$PATH" FAKE_LOG="$LOG" "$@" 2>&1)
  CODE=$?
  set -e
}
expect_code() { if [ "$CODE" = "$2" ]; then ok "$1"; else bad "$1 (exit code $CODE, expected $2)" "$OUT"; fi; }
expect_contains() { # expect_contains <name> <text> <needle>
  if printf '%s\n' "$2" | grep -qF -- "$3"; then ok "$1"; else bad "$1 (missing: $3)" "$2"; fi
}
expect_not_contains() {
  if printf '%s\n' "$2" | grep -qF -- "$3"; then bad "$1 (found: $3)" "$2"; else ok "$1"; fi
}
log_has() { grep -qF -- "$1" "$LOG"; }
no_bom() { [ "$(head -c 3 "$1" | od -An -tx1 | tr -d ' ')" != efbbbf ]; }
data_dir="$HOME_DIR/Library/Application Support/pinshuo/wanxiang"
gateway_toml="$HOME_DIR/Library/Application Support/pinshuo/install/gateway.toml"
mk_data() { mkdir -p "$data_dir" && : >"$data_dir/wanxiang.schema.yaml"; }

echo "== static"
bash -n "$SCRIPT" && ok "script parses under bash" || bad "script does not parse"
if command -v shellcheck >/dev/null 2>&1; then
  shellcheck -s bash "$SCRIPT" && ok "shellcheck passes" || bad "shellcheck reports problems"
else
  echo "  skip  shellcheck is not installed"
fi
# Each pattern must not appear outside comments. BSD sed needs -i '', there is no readlink -f, stat -c, date -d, xargs -r, sort -V or grep -P on macOS,
# and bash 3.2 has no associative arrays, mapfile, namerefs or case conversion (${var,,}, ${var^^}).
for p in 'readlink -f' 'stat -c' 'date -d' 'xargs -r' 'sort -V' 'grep -P' 'realpath' 'mapfile' 'readarray' 'declare -A' 'local -n' '[$][{][A-Za-z_]+,,[}]' '[$][{][A-Za-z_]+\^\^[}]' '&>>' '[|]&' 'sudo ' 'sed -i'; do
  hits=$(grep -nE -- "$p" "$SCRIPT" | grep -vE '^[0-9]+:[[:space:]]*#' || true)
  if [ -z "$hits" ]; then ok "no '$p' outside comments"; else bad "uses '$p'" "$hits"; fi
done
hits=$(grep -nE 'sed -i' "$SCRIPT" | grep -vE "sed -i ''" || true)
[ -z "$hits" ] && ok "sed -i (if any) takes the BSD '' argument" || bad "sed -i without the BSD '' argument" "$hits"
grep -q 'shasum -a 256' "$SCRIPT" && ok "SHA-256 uses shasum -a 256 first (ships with macOS)" || bad "SHA-256 does not use shasum -a 256"
[ "$(grep -vE '^[[:space:]]*#' "$SCRIPT" | grep -c 'sha256sum')" = 1 ] && ok "sha256sum only as the fallback in sha256_of" || bad "sha256sum used more than as the fallback"

echo "== pinned data equals deploy/pinshuo-install.sh"
pins() { grep -E '^WANXIANG_(VERSION|ZIP_SHA256|GRAM_SHA256|ZIP_URL|GRAM_URL)=' "$1"; }
if diff <(pins "$LINUX_SCRIPT") <(pins "$SCRIPT") >/dev/null; then ok "version, both SHA-256 values and both URLs are the same"; else bad "pinned Wanxiang values differ" "$(diff <(pins "$LINUX_SCRIPT") <(pins "$SCRIPT") || true)"; fi
grep -qE '^DEFAULT_VERSION="[^"]*" # release-stamp' "$SCRIPT" && ok "DEFAULT_VERSION line has the release-stamp marker" || bad "DEFAULT_VERSION line lost its release-stamp marker"

echo "== runtime choice"
mk_data
run env PATH="$LINUXBIN:$STUBS:$PATH" bash "$SCRIPT" up --dry-run
expect_code "not macOS: refused" 1 && expect_contains "not macOS: says where to go" "$OUT" "this script is for macOS"

run bash "$SCRIPT" up --no-wait
expect_code "docker answers: up succeeds" 0
log_has "docker run --detach" && ok "docker is used when its daemon answers" || bad "docker run not called" "$(cat "$LOG")"
log_has "--log-opt max-file=2" && ok "docker logging uses max-file=2 (Docker Desktop 29 refuses 1)" || bad "docker logging options wrong" "$(cat "$LOG")"
if log_has "max-file=1" || log_has "k8s-file"; then bad "docker branch uses a podman or max-file=1 option" "$(cat "$LOG")"; else ok "docker branch has no podman option and no max-file=1"; fi

run env FAKE_DOCKER_DOWN=1 bash "$SCRIPT" up --no-wait
expect_code "docker down, podman answers: up succeeds" 0
log_has "podman run --detach" && ok "podman is used when only its machine answers" || bad "podman not used" "$(cat "$LOG")"
log_has "--security-opt label=disable" && log_has "--log-driver k8s-file" && ok "podman branch uses the podman options (as on Linux and Windows)" || bad "podman options missing" "$(cat "$LOG")"
if log_has "docker run"; then bad "docker run called while docker is down" "$(cat "$LOG")"; else ok "docker not called while docker is down"; fi

run env FAKE_DOCKER_DOWN=1 FAKE_PODMAN_DOWN=1 bash "$SCRIPT" up --no-wait
expect_code "neither answers: exit code 1" 1
expect_contains "says a runtime is installed but not answering" "$OUT" "not answering"
expect_contains "says nothing was changed" "$OUT" "Nothing was changed"
if grep -q ' run ' "$LOG"; then bad "containers started with no runtime" "$(cat "$LOG")"; else ok "nothing was started with no runtime"; fi

run env FAKE_DOCKER_DOWN=1 bash "$SCRIPT" up --no-wait --runtime docker
expect_code "explicit --runtime docker while down: exit code 1" 1
expect_contains "explicit runtime says how to start it" "$OUT" "cannot reach docker"

run bash "$SCRIPT" up --no-wait --runtime nerdctl
expect_code "unknown runtime is refused" 1

echo "== up with a fake docker"
mk_data
run env FAKE_CONTAINER= bash "$SCRIPT" up --no-wait
expect_code "up exit code 0" 0
for needle in "--name pinshuo-wanxiang" "--name pinshuo-gateway" "--memory 1536m --memory-swap 1536m" "--memory 256m --memory-swap 256m" \
  "-p 127.0.0.1:50151:50151" "--user 0:0" "--label io.pinshuo.installer=1" "--restart unless-stopped" "--stop-signal SIGINT" \
  "-v pinshuo-run:/run/pinshuo" "--listen unix:/run/pinshuo/wanxiang.sock" "--engine-id wanxiang" "--schema wanxiang" \
  "--config /etc/pinshuo/gateway.toml" "volume rm -f pinshuo-run"; do
  if log_has "$needle"; then ok "docker call has: $needle"; else bad "docker call lacks: $needle" "$(cat "$LOG")"; fi
done
log_has "-v $data_dir:/var/lib/pinshuo/wanxiang" && ok "the data directory under Application Support is mounted (path with a space)" || bad "data directory mount wrong" "$(cat "$LOG")"
if grep -E ' -p ' "$LOG" | grep -q 'pinshuo-wanxiang'; then bad "the backend publishes a port" "$(cat "$LOG")"; else ok "only the Gateway publishes a port"; fi
if grep -q '^docker sudo\|^sudo ' "$LOG"; then bad "sudo was called" "$(cat "$LOG")"; else ok "no sudo"; fi
[ -f "$gateway_toml" ] && ok "Gateway config written under Application Support" || bad "Gateway config missing at $gateway_toml"
if [ -f "$gateway_toml" ]; then
  for line in 'listen = "tcp:0.0.0.0:50151"' 'listen_any_interface = true' 'discover = "/run/pinshuo"' 'address = "unix:/run/pinshuo/wanxiang.sock"'; do
    grep -qxF "$line" "$gateway_toml" && ok "Gateway config has: $line" || bad "Gateway config lacks: $line"
  done
  if grep -q $'\r' "$gateway_toml"; then bad "Gateway config has CR line ends"; else ok "Gateway config has LF line ends"; fi
fi
for needle in "-v $HOME_DIR/.local/share/pinshuo/vocabulary:/vocabulary:ro" "-v $HOME_DIR/.config/pinshuo:/settings:ro" "-v $HOME_DIR/.local/share/pinshuo/history:/var/lib/pinshuo/history"; do
  log_has "$needle" && ok "the user's data is mounted: ${needle##*:}" || bad "docker call lacks: $needle" "$(cat "$LOG")"
done
for line in 'vocabulary_dir = "/vocabulary"' 'settings_dir = "/settings"' 'lexicon_path = "/var/lib/pinshuo/history/lexicon.jsonl"'; do
  grep -qxF "$line" "$gateway_toml" && ok "Gateway config has: $line" || bad "Gateway config lacks: $line"
done
addr="$HOME_DIR/.config/pinshuo/gateway-addr"
if [ -f "$addr" ] && [ "$(cat "$addr")" = "127.0.0.1:50151" ] && no_bom "$addr"; then ok "address file (no XDG_CONFIG_HOME): 127.0.0.1:50151, no BOM"; else bad "address file under ~/.config wrong"; fi
[ "$(wc -l <"$addr" | tr -d ' ')" = 1 ] && ok "address file has one line" || bad "address file has more than one line"

rm -rf "$HOME_DIR/.config"
run env XDG_CONFIG_HOME="$WORK/xdg" bash "$SCRIPT" up --no-wait
expect_code "up with XDG_CONFIG_HOME exit code 0" 0
[ "$(cat "$WORK/xdg/pinshuo/gateway-addr" 2>/dev/null)" = "127.0.0.1:50151" ] && ok "XDG_CONFIG_HOME set: address file under \$XDG_CONFIG_HOME/pinshuo" || bad "address file not under XDG_CONFIG_HOME"
[ -e "$HOME_DIR/.config/pinshuo/gateway-addr" ] && bad "address file also written under ~/.config" || ok "and not under ~/.config"

run env XDG_CONFIG_HOME= bash "$SCRIPT" up --no-wait
[ "$(cat "$HOME_DIR/.config/pinshuo/gateway-addr" 2>/dev/null)" = "127.0.0.1:50151" ] && ok "empty XDG_CONFIG_HOME: falls back to ~/.config/pinshuo, as pinshuo-config does" || bad "empty XDG_CONFIG_HOME not treated as unset"

run env FAKE_CONTAINER=foreign bash "$SCRIPT" up --no-wait
expect_code "same-named container without the label: refused" 1
expect_contains "explains the label" "$OUT" "io.pinshuo.installer"
if grep -q 'rm -f pinshuo' "$LOG"; then bad "removed a container that is not ours" "$(cat "$LOG")"; else ok "did not remove it"; fi

run env FAKE_CONTAINER=ours FAKE_RUNNING=0 bash "$SCRIPT" up --no-wait
expect_code "our own stopped containers are replaced, not refused" 0
log_has "rm -f pinshuo-gateway" && ok "old Gateway container removed before the new one starts" || bad "old containers not removed" "$(cat "$LOG")"

echo "== speech (decision 0085)"
run bash "$SCRIPT" up --dry-run
expect_not_contains "without the SenseVoice model, no speech container" "$OUT" "pinshuo-asr-sensevoice"
voice_dir="$HOME_DIR/Library/Application Support/pinshuo/sense-voice"
mkdir -p "$voice_dir" && : >"$voice_dir/model.int8.onnx" && : >"$voice_dir/tokens.txt"
run bash "$SCRIPT" up --dry-run
expect_contains "with model and image, up starts the speech container" "$OUT" "--name pinshuo-asr-sensevoice"
expect_contains "the speech container takes pushed audio" "$OUT" "--audio-input"
run bash "$SCRIPT" build --voice --dry-run
expect_contains "build --voice builds the speech image" "$OUT" "ENGINE=sensevoice"
rm -rf "$voice_dir"

echo "== down, uninstall"
run env FAKE_CONTAINER=ours bash "$SCRIPT" down
expect_code "down exit code 0" 0
log_has "rm -f pinshuo-gateway" && log_has "volume rm -f pinshuo-run" && ok "down removes both containers and the socket volume" || bad "down incomplete" "$(cat "$LOG")"
[ -d "$data_dir" ] && ok "down keeps the Wanxiang data" || bad "down removed the data"

run env FAKE_CONTAINER=ours bash "$SCRIPT" uninstall --dry-run
expect_contains "uninstall --dry-run prints the removal" "$OUT" "[dry-run]"
[ -f "$addr" ] && ok "uninstall --dry-run keeps the address file" || bad "uninstall --dry-run deleted the address file"
run env FAKE_CONTAINER=ours bash "$SCRIPT" uninstall
expect_code "uninstall exit code 0" 0
[ ! -e "$addr" ] && ok "uninstall deletes the address file" || bad "address file kept by uninstall"
[ -e "$gateway_toml" ] && bad "generated Gateway config kept by uninstall" || ok "generated Gateway config removed by uninstall"
[ -d "$data_dir" ] && ok "uninstall without --purge keeps the Wanxiang data" || bad "uninstall deleted the data without --purge"

echo "== dry-run"
FRESH="$WORK/fresh home"
mkdir -p "$FRESH"
run env HOME="$FRESH" bash "$SCRIPT" up --dry-run --runtime docker
expect_code "up --dry-run exit code 0" 0
expect_contains "prints the docker run" "$OUT" "[dry-run] docker run"
if grep -q ' run \| pull ' "$LOG"; then bad "--dry-run ran a runtime command that changes things" "$(cat "$LOG")"; else ok "--dry-run runs no run or pull"; fi
[ -z "$(find "$FRESH" -type f 2>/dev/null)" ] && ok "--dry-run writes no files" || bad "--dry-run wrote files" "$(find "$FRESH" -type f)"
run env HOME="$FRESH" bash "$SCRIPT" install --dry-run --runtime docker
expect_code "install --dry-run exit code 0" 0
expect_contains "install --dry-run shows the data download" "$OUT" "[dry-run] curl"
[ -z "$(find "$FRESH" -type f 2>/dev/null)" ] && ok "install --dry-run writes no files" || bad "install --dry-run wrote files" "$(find "$FRESH" -type f)"

echo "== arguments"
run bash "$SCRIPT" --bogus
expect_code "unknown option: exit code 1" 1
run bash "$SCRIPT" --help
expect_contains "--help prints the usage" "$OUT" "Commands:"
run env PINSHUO_MEM_WANXIANG=lots bash "$SCRIPT" up --dry-run
expect_code "invalid memory limit: exit code 1" 1
run env PINSHUO_MEM_WANXIANG=2g bash "$SCRIPT" up --dry-run --no-wait --runtime docker
expect_contains "memory limit can be changed" "$OUT" "--memory 2g"
run bash "$SCRIPT" version --version v1.2.3
expect_contains "version drops the v prefix" "$OUT" "pinshuo-gateway:1.2.3"

echo "== Wanxiang data"
PKG="$WORK/pkg"
mkdir -p "$PKG/custom"
echo "schema: {}" >"$PKG/wanxiang.schema.yaml"
echo jpg >"$PKG/custom/a.jpg"
python3 -I - "$PKG" "$WORK/pkg.zip" <<'PY'
import os, sys, zipfile
root, out = sys.argv[1:3]
with zipfile.ZipFile(out, "w") as z:
    for d, _, fs in os.walk(root):
        for f in fs:
            p = os.path.join(d, f)
            z.write(p, os.path.relpath(p, root))
PY
echo "gram" >"$WORK/pkg.gram"
ZSUM=$(shasum -a 256 "$WORK/pkg.zip" | awk '{print $1}')
GSUM=$(shasum -a 256 "$WORK/pkg.gram" | awk '{print $1}')
DATA_ENV=(PINSHUO_WANXIANG_ZIP_URL="file://$WORK/pkg.zip" PINSHUO_WANXIANG_GRAM_URL="file://$WORK/pkg.gram")
D1="$WORK/data one"
run env "${DATA_ENV[@]}" PINSHUO_WANXIANG_ZIP_SHA256="$ZSUM" PINSHUO_WANXIANG_GRAM_SHA256="$GSUM" bash "$SCRIPT" data --wanxiang-dir "$D1"
expect_code "checksums match: exit code 0" 0
[ -f "$D1/wanxiang.schema.yaml" ] && [ -f "$D1/wanxiang-lts-zh-hans.gram" ] && [ -f "$D1/.pinshuo-install-data" ] && [ -f "$D1/PINSHUO-DATA-NOTICE.txt" ] && ok "schema, grammar model, marker and notice in place" || bad "data files missing"
[ ! -e "$D1/custom/a.jpg" ] && ok "images in custom/ dropped" || bad "custom/*.jpg kept"

D2="$WORK/data two"
run env "${DATA_ENV[@]}" PINSHUO_WANXIANG_ZIP_SHA256="$(printf '0%.0s' {1..64})" PINSHUO_WANXIANG_GRAM_SHA256="$GSUM" bash "$SCRIPT" data --wanxiang-dir "$D2"
expect_code "schema checksum mismatch: exit code 1" 1
expect_contains "reports the mismatch" "$OUT" "SHA-256 mismatch"
[ ! -e "$D2/wanxiang.schema.yaml" ] && ok "nothing extracted after a mismatch" || bad "data extracted after a mismatch"

D3="$WORK/data three"
mkdir -p "$D3"
echo mine >"$D3/wanxiang.schema.yaml"
run env "${DATA_ENV[@]}" PINSHUO_WANXIANG_ZIP_SHA256="$ZSUM" PINSHUO_WANXIANG_GRAM_SHA256="$GSUM" bash "$SCRIPT" data --wanxiang-dir "$D3" --refresh-data
expect_code "someone else's data is not overwritten" 1
[ "$(cat "$D3/wanxiang.schema.yaml")" = mine ] && ok "their file is intact" || bad "their file changed"

echo "== Gateway readiness probe"
# The function is taken from the script itself and run against three local servers (HOST_PORT is the port it reads).
cat >"$WORK/probe-server.py" <<'PY'
import socket, sys, time
mode, portfile = sys.argv[1], sys.argv[2]
s = socket.socket()
s.setsockopt(socket.SOL_SOCKET, socket.SO_REUSEADDR, 1)
s.bind(("127.0.0.1", 0))
s.listen(5)
with open(portfile, "w") as f:
    f.write(str(s.getsockname()[1]))
while True:
    c, _ = s.accept()
    if mode == "close":
        c.close()
    elif mode == "silent":
        time.sleep(5)
        c.close()
    else:
        c.recv(64)
        c.sendall(b"\x00\x00\x00\x04\x00\x00\x00\x00\x00")
        time.sleep(5)
        c.close()
PY
sed -n '/^gateway_ok() {/,/^}/p' "$SCRIPT" >"$WORK/probe-fn.sh"
for mode in close silent answers; do
  rm -f "$WORK/port"
  python3 -I "$WORK/probe-server.py" "$mode" "$WORK/port" &
  PROBE_PID=$!
  for _ in $(seq 1 50); do [ -s "$WORK/port" ] && break; sleep 0.1; done
  # shellcheck disable=SC2034 # read by the sourced gateway_ok
  HOST_PORT=$(cat "$WORK/port")
  # shellcheck disable=SC1091
  . "$WORK/probe-fn.sh"
  if gateway_ok; then result=ready; else result=not-ready; fi
  kill "$PROBE_PID" 2>/dev/null || true
  wait "$PROBE_PID" 2>/dev/null || true
  PROBE_PID=""
  case "$mode" in
    close|silent) [ "$result" = not-ready ] && ok "$mode server (forwarder before the Gateway is up): not ready" || bad "$mode server reported ready" ;;
    answers) [ "$result" = ready ] && ok "answering server (the Gateway): ready" || bad "answering server reported not ready" ;;
  esac
done

echo
echo "passed $PASS, failed $FAIL"
[ "$FAIL" = 0 ]
