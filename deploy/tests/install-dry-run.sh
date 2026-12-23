#!/usr/bin/env bash
#
# Static checks for deploy/pinshuo-install.sh: no podman, docker, network or sudo needed.
# Usage: bash deploy/tests/install-dry-run.sh
#
# Puts fake podman, docker, sudo, curl and uname first on PATH, points HOME and the XDG directories at a temp directory, and checks:
#   - the commands printed by install --dry-run on Fedora, Debian, Arch and an unrecognized distro (package names, COPR and APT sources, container args), and that nothing was executed;
#   - docker runtime arguments differ from podman (no --userns, no health check);
#   - Wanxiang data: extracted when the checksum matches, refused when it does not, and never overwrites someone else's data;
#   - refuses to touch a same-named container started by deploy/pinshuo.sh;
#   - --mode host (decision 0076): packages, the generated Gateway config, the systemctl --user and journalctl calls, the paths it refuses,
#     switching between the modes in both directions, and that the mode is saved;
#   - the DEFAULT_VERSION line has the format that release stamp-version recognizes.

set -euo pipefail

HERE=$(cd -- "$(dirname -- "${BASH_SOURCE[0]}")" && pwd)
SCRIPT="$HERE/../pinshuo-install.sh"
[ "$(id -u)" != 0 ] || { echo "Do not run this test as root (the script refuses root)" >&2; exit 2; }

WORK=$(mktemp -d)
trap 'rm -rf "$WORK"' EXIT
STUBS="$WORK/stubs"
mkdir -p "$STUBS"
LOG="$WORK/calls.log"

# Fake container runtimes: record every call. FAKE_CONTAINER=foreign means a same-named container without this script's label already exists;
# FAKE_CONTAINER=ours means this script's containers exist and run.
for rt in podman docker; do
  cat >"$STUBS/$rt" <<'EOF'
#!/usr/bin/env bash
echo "$(basename "$0") $*" >>"$FAKE_LOG"
case "$1" in
  --version) if [ "$(basename "$0")" = podman ]; then echo "podman version 5.4.0"; else echo "Docker version 27.0.0"; fi ;;
  info)
    case "$*" in
      *Rootless*) echo true ;;
      *SecurityOptions*) echo "[name=seccomp,profile=builtin name=rootless]" ;;
    esac
    ;;
  image) exit 1 ;;
  container)
    if [ -n "${FAKE_CONTAINER:-}" ]; then exit 0; else exit 1; fi ;;
  inspect)
    # foreign: the same-named container has no io.pinshuo.installer label
    case "$*" in
      *"{{.State.Running}}"*) [ -n "${FAKE_CONTAINER:-}" ] && echo true || echo false ;;
      *io.pinshuo.installer*) [ "${FAKE_CONTAINER:-}" = ours ] && echo 1 || echo "" ;;
      *) echo "" ;;
    esac
    ;;
  *) exit 0 ;;
esac
EOF
  chmod +x "$STUBS/$rt"
done
# shellcheck disable=SC2016
printf '#!/usr/bin/env bash\necho "sudo $*" >>"$FAKE_LOG"\n' >"$STUBS/sudo"
# shellcheck disable=SC2016
printf '#!/usr/bin/env bash\necho "curl $*" >>"$FAKE_LOG"\nexit 0\n' >"$STUBS/curl"
# shellcheck disable=SC2016
printf '#!/usr/bin/env bash\ncase "${1:-}" in -m) echo x86_64 ;; *) echo Linux ;; esac\n' >"$STUBS/uname"
chmod +x "$STUBS/sudo" "$STUBS/curl" "$STUBS/uname"
# Fake systemd user manager: FAKE_HOST=active means the two host-mode units are running and enabled; FAKE_SYSTEMD=none means no user session.
cat >"$STUBS/systemctl" <<'EOF'
#!/usr/bin/env bash
echo "systemctl $*" >>"$FAKE_LOG"
[ "${FAKE_SYSTEMD:-}" = none ] && exit 1
case "$*" in
  "--user is-active "*) if [ "${FAKE_HOST:-}" = active ]; then echo active; else echo inactive; exit 3; fi ;;
  "--user is-enabled --quiet "*) [ "${FAKE_HOST:-}" = active ] ;;
  "--user is-enabled "*) if [ "${FAKE_HOST:-}" = active ]; then echo enabled; else echo disabled; exit 1; fi ;;
esac
EOF
# shellcheck disable=SC2016
printf '#!/usr/bin/env bash
echo "journalctl $*" >>"$FAKE_LOG"
' >"$STUBS/journalctl"
# rpm -q succeeds for the packages listed in FAKE_PKGS.
# shellcheck disable=SC2016
printf '#!/usr/bin/env bash
[ "$1" = -q ] && case " ${FAKE_PKGS:-} " in *" $2 "*) echo "$2-1.0"; exit 0 ;; esac
exit 1
' >"$STUBS/rpm"
# The health check program of pinshuo-services (PINSHUO_HOST_LIBEXEC points here).
printf '#!/usr/bin/env bash
echo "healthy"
' >"$STUBS/pinshuo-healthcheck"
chmod +x "$STUBS/systemctl" "$STUBS/journalctl" "$STUBS/rpm" "$STUBS/pinshuo-healthcheck"

export FAKE_LOG="$LOG"
export HOME="$WORK/home"
export XDG_CONFIG_HOME="$WORK/home/.config"
export XDG_DATA_HOME="$WORK/home/.local/share"
export XDG_RUNTIME_DIR="$WORK/run"
mkdir -p "$HOME" "$XDG_RUNTIME_DIR"
unset PINSHUO_MODE PINSHUO_RUN_DIR PINSHUO_VERSION PINSHUO_REGISTRY PINSHUO_RUNTIME PINSHUO_WANXIANG_DIR PINSHUO_GATEWAY_CONFIG

# Distro os-release files
mkos() { printf 'ID=%s\nID_LIKE="%s"\n' "$1" "${2:-}" >"$WORK/os-$1"; }
mkos fedora
mkos debian
mkos ubuntu debian
mkos arch
mkos gentoo

PASS=0
FAIL=0
ok() { PASS=$((PASS + 1)); printf '  pass  %s\n' "$1"; }
bad() { FAIL=$((FAIL + 1)); printf '  FAIL  %s\n' "$1"; [ -z "${2:-}" ] || printf '%s\n' "$2" | sed 's/^/        /'; }

# run <name> <command...>: the result goes into OUT and CODE.
run() {
  : >"$LOG"
  set +e
  OUT=$(env PATH="$STUBS:$PATH" "$@" 2>&1)
  CODE=$?
  set -e
}
expect_contains() { # expect_contains <name> <substring>
  if printf '%s\n' "$OUT" | grep -qF -- "$2"; then ok "$1"; else bad "$1 (missing: $2)" "$OUT"; fi
}
expect_not_contains() {
  if printf '%s\n' "$OUT" | grep -qF -- "$2"; then bad "$1 (should not appear: $2)" "$OUT"; else ok "$1"; fi
}
check_that() { # check_that <name> <command...>
  local name=$1
  shift
  if "$@"; then ok "$name"; else bad "$name"; fi
}
expect_code() { if [ "$CODE" = "$2" ]; then ok "$1"; else bad "$1 (exit code $CODE, expected $2)" "$OUT"; fi; }

echo "== Fedora: install --dry-run"
run env PINSHUO_OS_RELEASE="$WORK/os-fedora" bash "$SCRIPT" install --dry-run --frontend fcitx5 --with-voice --with-ui
expect_code "exit code 0" 0
expect_contains "enable COPR" "[dry-run] sudo dnf -y copr enable newbe36524/pinshuo"
expect_contains "install pinyin, voice and UI packages" "[dry-run] sudo dnf -y install pinshuo-fcitx5-pinyin pinshuo-fcitx5-voice pinshuo-ui"
expect_contains "images come from GHCR" "ghcr.io/pinshuo-org/pinshuo-gateway:latest"
expect_contains "backend image" "ghcr.io/pinshuo-org/pinshuo-backend-wanxiang:latest"
expect_contains "containers carry the label" "io.pinshuo.installer=1"
expect_contains "podman uses keep-id" "keep-id:uid=1000"
expect_contains "backend memory limit" "1536m"
expect_contains "health check" "--health-cmd"
expect_contains "backend arguments" "--engine-id wanxiang"
expect_contains "frontend address written to environment.d" "PINSHUO_GATEWAY_ADDR=unix:$WORK/run/pinshuo/gateway.sock"
expect_contains "dry-run says to download when there is no Wanxiang data" "[dry-run] curl https://github.com/amzxyz/rime_wanxiang/releases/download/v18.3.0/rime-wanxiang-base.zip"
if grep -qE '^podman (run|pull|rm|stop) ' "$LOG"; then bad "dry-run did not execute run/pull/rm/stop" "$(cat "$LOG")"; else ok "dry-run did not execute run/pull/rm/stop"; fi
if grep -q '^sudo ' "$LOG"; then bad "dry-run did not call sudo" "$(cat "$LOG")"; else ok "dry-run did not call sudo"; fi
if [ -e "$HOME/.config" ] || [ -e "$HOME/.local" ]; then bad "dry-run wrote no files" "$(find "$HOME" -type f)"; else ok "dry-run wrote no files"; fi

echo "== Fedora: IBus pinyin only"
run env PINSHUO_OS_RELEASE="$WORK/os-fedora" bash "$SCRIPT" frontend --dry-run --frontend ibus
expect_contains "install only the ibus pinyin package" "[dry-run] sudo dnf -y install pinshuo-ibus-pinyin"
expect_not_contains "no voice package" "pinshuo-ibus-voice"

echo "== Debian / Ubuntu: APT source"
run env PINSHUO_OS_RELEASE="$WORK/os-debian" bash "$SCRIPT" frontend --dry-run --frontend fcitx5
expect_contains "fetch the signing key" "curl -fsSL https://pinshuo-org.github.io/pinshuo/pinshuo-archive-keyring.gpg"
expect_contains "key installed to its own path" "/usr/share/keyrings/pinshuo-full-archive-keyring.gpg"
expect_contains "source file installed to its own path" "/etc/apt/sources.list.d/pinshuo-full.list"
expect_contains "install packages" "[dry-run] sudo apt-get install -y pinshuo-fcitx5-pinyin"
run env PINSHUO_OS_RELEASE="$WORK/os-ubuntu" bash "$SCRIPT" frontend --dry-run --frontend ibus --with-ui
expect_contains "Ubuntu also uses APT" "[dry-run] sudo apt-get install -y pinshuo-ibus-pinyin pinshuo-ui"

echo "== Arch and unrecognized distros: skip the frontend"
run env PINSHUO_OS_RELEASE="$WORK/os-arch" bash "$SCRIPT" frontend --dry-run --frontend fcitx5
expect_contains "Arch points to AUR" "yay -S pinshuo-fcitx5"
expect_not_contains "Arch does not call sudo" "dry-run] sudo"
run env PINSHUO_OS_RELEASE="$WORK/os-gentoo" bash "$SCRIPT" frontend --dry-run --frontend fcitx5
expect_contains "unrecognized distro gives a hint" "unrecognized distribution"

echo "== docker runtime"
run env PINSHUO_OS_RELEASE="$WORK/os-fedora" bash "$SCRIPT" up --dry-run --runtime docker --no-data
expect_contains "docker run" "[dry-run] docker run"
expect_not_contains "docker has no keep-id" "keep-id"
expect_not_contains "docker adds no health check" "--health-cmd"
expect_contains "rootless docker uses 0:0" "--user 0:0"

echo "== options"
run bash "$SCRIPT" --bogus
expect_code "unknown option exit code 1" 1
run bash "$SCRIPT" --help
expect_contains "--help prints usage" "Usage: pinshuo-install.sh"
run bash "$SCRIPT" version --version v1.2.3
expect_contains "version drops the v prefix" "pinshuo-gateway:1.2.3"
run bash "$SCRIPT" up --dry-run --local --no-data
expect_contains "--local uses local images" "pinshuo-gateway:local"
expect_not_contains "--local does not pull" "pull"
run env PINSHUO_MEM_WANXIANG=2g bash "$SCRIPT" up --dry-run --no-data
expect_contains "memory limit can be changed" "--memory 2g"
run env PINSHUO_MEM_WANXIANG=lots bash "$SCRIPT" up --dry-run --no-data
expect_code "invalid memory limit format is an error" 1

echo "== same-named container not started by this script"
run env FAKE_CONTAINER=foreign bash "$SCRIPT" up --dry-run --no-data
expect_code "exit code 1" 1
expect_contains "points to deploy/pinshuo.sh down" "deploy/pinshuo.sh down"
run env FAKE_CONTAINER=foreign bash "$SCRIPT" down --dry-run
expect_code "down also leaves it alone" 1

echo "== host mode: install"
UNITS="pinshuo-wanxiang.service pinshuo-gateway.service"
run env PINSHUO_OS_RELEASE="$WORK/os-fedora" bash "$SCRIPT" install --dry-run --mode host --frontend fcitx5
expect_code "exit code 0" 0
expect_contains "frontend and pinshuo-services in one dnf run" "[dry-run] sudo dnf -y install pinshuo-fcitx5-pinyin pinshuo-services"
expect_contains "enables and starts the two user units" "[dry-run] systemctl --user enable --now $UNITS"
expect_contains "writes the host Gateway config" "[dry-run] write $HOME/.config/pinshuo-install/gateway-host.toml"
expect_contains "same frontend address as the container mode" "PINSHUO_GATEWAY_ADDR=unix:$WORK/run/pinshuo/gateway.sock"
expect_contains "downloads the Wanxiang data" "[dry-run] curl https://github.com/amzxyz/rime_wanxiang/releases/download/v18.3.0/rime-wanxiang-base.zip"
expect_not_contains "pulls no image" "pull"
if grep -qE '^(podman|docker) (run|pull|rm|stop) ' "$LOG"; then bad "starts or removes no container" "$(cat "$LOG")"; else ok "starts or removes no container"; fi
if grep -qE '^sudo |^systemctl --user (enable|start|stop|disable|daemon-reload)' "$LOG"; then bad "dry-run ran no sudo and changed no unit" "$(cat "$LOG")"; else ok "dry-run ran no sudo and changed no unit"; fi
if [ -e "$HOME/.config" ] || [ -e "$HOME/.local" ]; then bad "dry-run wrote no files" "$(find "$HOME" -type f)"; else ok "dry-run wrote no files"; fi
run env PINSHUO_OS_RELEASE="$WORK/os-ubuntu" bash "$SCRIPT" install --dry-run --mode host --frontend none
expect_code "Ubuntu without a frontend: exit code 0" 0
expect_contains "installs only pinshuo-services from the APT source" "[dry-run] sudo apt-get install -y pinshuo-services"
run env PINSHUO_OS_RELEASE="$WORK/os-arch" bash "$SCRIPT" install --dry-run --mode host
expect_code "Arch is refused (not in the AUR yet)" 1
expect_contains "says why" "not in the AUR"
run env PINSHUO_OS_RELEASE="$WORK/os-gentoo" bash "$SCRIPT" install --dry-run --mode host
expect_code "unrecognized distro is refused" 1
run env PINSHUO_OS_RELEASE="$WORK/os-fedora" FAKE_SYSTEMD=none bash "$SCRIPT" install --dry-run --mode host
expect_code "no systemd user session is refused" 1
expect_contains "says to use the container mode" "Use --mode container"
run bash "$SCRIPT" status --mode vm
expect_code "unknown mode is an error" 1

echo "== host mode: fixed paths"
run env PINSHUO_OS_RELEASE="$WORK/os-fedora" bash "$SCRIPT" up --dry-run --mode host --no-data --wanxiang-dir "$WORK/elsewhere"
expect_code "another data directory is refused" 1
run env PINSHUO_OS_RELEASE="$WORK/os-fedora" bash "$SCRIPT" up --dry-run --mode host --no-data --schema rime_ice
expect_code "another schema is refused" 1
run env PINSHUO_OS_RELEASE="$WORK/os-fedora" bash "$SCRIPT" up --dry-run --mode host --no-data --gateway-config "$SCRIPT"
expect_code "--gateway-config is refused" 1
run env PINSHUO_OS_RELEASE="$WORK/os-fedora" PINSHUO_RUN_DIR="$WORK/other-run" bash "$SCRIPT" up --dry-run --mode host --no-data
expect_code "another socket directory is refused" 1

echo "== switching modes"
run env PINSHUO_OS_RELEASE="$WORK/os-fedora" FAKE_CONTAINER=ours bash "$SCRIPT" install --dry-run --mode host --frontend none
expect_code "container mode present: exit code 0" 0
expect_contains "removes this script's containers first" "[dry-run] podman rm -f pinshuo-gateway"
run env PINSHUO_OS_RELEASE="$WORK/os-fedora" FAKE_CONTAINER=foreign bash "$SCRIPT" up --dry-run --mode host --no-data
expect_code "containers of deploy/pinshuo.sh are left alone" 1
expect_contains "points to deploy/pinshuo.sh down" "deploy/pinshuo.sh down"
run env FAKE_HOST=active bash "$SCRIPT" up --dry-run --no-data
expect_code "host mode present: container up exit code 0" 0
expect_contains "the container mode stops and disables the units first" "[dry-run] systemctl --user disable --now $UNITS"
expect_contains "then starts the containers" "[dry-run] podman run"
run bash "$SCRIPT" up --dry-run --no-data
expect_not_contains "no host mode: the units are left alone" "systemctl --user disable"

echo "== host mode: saved, and the other commands"
host_env=(PINSHUO_OS_RELEASE="$WORK/os-fedora" FAKE_PKGS=pinshuo-services PINSHUO_HOST_LIBEXEC="$STUBS")
run env "${host_env[@]}" bash "$SCRIPT" up --mode host --no-data --no-wait --save
expect_code "up --mode host exit code 0" 0
check_that "mode saved in the config" grep -qx 'MODE=host' "$HOME/.config/pinshuo-install/config"
HOST_TOML="$HOME/.config/pinshuo-install/gateway-host.toml"
check_that "config listens in the socket directory" grep -qxF "listen = \"unix:$WORK/run/pinshuo/gateway.sock\"" "$HOST_TOML"
check_that "config discovers the socket directory" grep -qxF "discover = \"$WORK/run/pinshuo\"" "$HOST_TOML"
check_that "config shows the backends as processes" grep -qx 'discover_hosting = "process"' "$HOST_TOML"
check_that "starts the units" grep -qx "systemctl --user start $UNITS" "$LOG"
if grep -qE '^systemctl --user enable' "$LOG"; then bad "up does not enable the units (that is install and autostart)"; else ok "up does not enable the units (that is install and autostart)"; fi
run env "${host_env[@]}" FAKE_HOST=active bash "$SCRIPT" status
expect_code "status uses the saved host mode and is healthy" 0
expect_contains "status lists the units" "pinshuo-gateway.service"
expect_contains "status asks the health check" "gateway: healthy"
run env "${host_env[@]}" bash "$SCRIPT" status
expect_code "status fails when the units are stopped" 1
run env "${host_env[@]}" bash "$SCRIPT" logs gateway -n 5
check_that "logs read the journal" grep -qx 'journalctl --user -u pinshuo-gateway.service -n 5' "$LOG"
run env "${host_env[@]}" bash "$SCRIPT" down
check_that "down stops the units" grep -qx "systemctl --user stop $UNITS" "$LOG"
run env "${host_env[@]}" bash "$SCRIPT" autostart off
check_that "autostart off disables the units" grep -qx "systemctl --user disable $UNITS" "$LOG"
run env "${host_env[@]}" FAKE_HOST=active bash "$SCRIPT" doctor
expect_contains "doctor checks the package" "[ok] pinshuo-services installed"
expect_contains "doctor checks the units" "[ok] pinshuo-gateway.service is running"
run env "${host_env[@]}" FAKE_HOST=active bash "$SCRIPT" uninstall --dry-run
expect_code "uninstall without a container runtime in use: exit code 0" 0
expect_contains "uninstall disables and stops the units" "[dry-run] systemctl --user disable --now $UNITS"
rm -rf "$HOME/.config" "$WORK/run/pinshuo"

echo "== Wanxiang data"
DATA_SRC="$WORK/src"
mkdir -p "$DATA_SRC/pkg/custom" "$DATA_SRC/pkg/lua"
echo "schema: wanxiang" >"$DATA_SRC/pkg/wanxiang.schema.yaml"
echo x >"$DATA_SRC/pkg/custom/banner.jpg"
echo x >"$DATA_SRC/pkg/custom/keep.yaml"
if command -v zip >/dev/null 2>&1; then
  (cd "$DATA_SRC/pkg" && zip -qr ../wanxiang.zip .)
elif command -v python3 >/dev/null 2>&1; then
  python3 -I - "$DATA_SRC/pkg" "$DATA_SRC/wanxiang.zip" <<'PY'
import os, sys, zipfile
root, out = sys.argv[1:3]
with zipfile.ZipFile(out, "w") as z:
    for d, _, fs in os.walk(root):
        for f in fs:
            p = os.path.join(d, f)
            z.write(p, os.path.relpath(p, root))
PY
fi
echo "fake gram" >"$DATA_SRC/wanxiang.gram"
ZIP_SUM=$(sha256sum "$DATA_SRC/wanxiang.zip" | cut -d' ' -f1)
GRAM_SUM=$(sha256sum "$DATA_SRC/wanxiang.gram" | cut -d' ' -f1)
# The real curl: the data tests use file:// URLs, so there is no network access.
REAL_CURL=$(command -v curl || true)
rm -f "$STUBS/curl"
if [ -n "$REAL_CURL" ]; then
  data_env=(PINSHUO_WANXIANG_ZIP_URL="file://$DATA_SRC/wanxiang.zip" PINSHUO_WANXIANG_GRAM_URL="file://$DATA_SRC/wanxiang.gram"
    PINSHUO_WANXIANG_ZIP_SHA256="$ZIP_SUM" PINSHUO_WANXIANG_GRAM_SHA256="$GRAM_SUM")
  D1="$WORK/data1"
  run env "${data_env[@]}" bash "$SCRIPT" data --wanxiang-dir "$D1"
  expect_code "checksum matches: exit code 0" 0
  check_that "schema file extracted" test -f "$D1/wanxiang.schema.yaml"
  check_that "grammar model placed in the data directory" test -f "$D1/wanxiang-lts-zh-hans.gram"
  check_that "images in custom removed" test ! -e "$D1/custom/banner.jpg"
  check_that "other files in custom kept" test -f "$D1/custom/keep.yaml"
  check_that "marker file written" grep -q '^version=v18.3.0$' "$D1/.pinshuo-install-data"
  check_that "notice file written" test -f "$D1/PINSHUO-DATA-NOTICE.txt"
  run env "${data_env[@]}" bash "$SCRIPT" data --wanxiang-dir "$D1"
  expect_contains "existing data is not downloaded again" "not downloading"
  run env "${data_env[@]}" bash "$SCRIPT" data --wanxiang-dir "$D1" --refresh-data
  expect_code "data it downloaded itself can be refreshed" 0

  D2="$WORK/data2"
  run env "${data_env[@]}" PINSHUO_WANXIANG_GRAM_SHA256=0000000000000000000000000000000000000000000000000000000000000000 bash "$SCRIPT" data --wanxiang-dir "$D2"
  expect_code "grammar model checksum mismatch: exit code 1" 1
  expect_contains "explains what to do" "SHA-256 mismatch"
  check_that "no data left after a checksum failure" test ! -e "$D2/wanxiang.schema.yaml"

  D3="$WORK/data3"
  mkdir -p "$D3"
  echo mine >"$D3/something"
  run env "${data_env[@]}" bash "$SCRIPT" data --wanxiang-dir "$D3"
  expect_code "does not put data in someone else's non-empty directory" 1

  D4="$WORK/data4"
  mkdir -p "$D4"
  echo "schema: mine" >"$D4/wanxiang.schema.yaml"
  run env "${data_env[@]}" bash "$SCRIPT" data --wanxiang-dir "$D4" --refresh-data
  expect_code "does not overwrite data you prepared" 1

  D5="$WORK/data5"
  run env "${data_env[@]}" bash "$SCRIPT" data --wanxiang-dir "$D5" --schema other
  expect_code "does not download when the schema is not wanxiang" 1
else
  echo "  skip  no curl, download not tested"
fi

echo "== release version stamp"
if grep -qE '^DEFAULT_VERSION="[^"]*" # release-stamp' "$SCRIPT"; then ok "DEFAULT_VERSION line has the release-stamp marker"; else bad "DEFAULT_VERSION line has the release-stamp marker"; fi
STAMPED="$WORK/stamped.sh"
sed -E 's/^DEFAULT_VERSION="[^"]*"( # release-stamp.*)$/DEFAULT_VERSION="9.9.9"\1/' "$SCRIPT" >"$STAMPED"
run bash "$STAMPED" version
expect_contains "script uses the stamped version by default" "Default script version: 9.9.9"
expect_contains "image tag follows the version" "pinshuo-gateway:9.9.9"

echo
echo "passed $PASS, failed $FAIL"
[ "$FAIL" = 0 ]
