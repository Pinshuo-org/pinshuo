#!/usr/bin/env bash
# Pinshuo one-step setup for macOS (Apple silicon and Intel): Gateway and the Wanxiang pinyin backend in two containers, on Docker Desktop, OrbStack or Podman machine.
# The macOS counterpart of deploy/pinshuo-install.sh (Linux) and deploy/windows/pinshuo-install.ps1 (decision 0055), for decision 0074 item 5. The input method itself is the Pinshuo app from the .pkg;
# this script starts the two background services it talks to, and writes the Gateway address the app reads.
#
# Usage: pinshuo-install.sh <command> [options]    (bash 3.2 and BSD userland; no sudo: run it as yourself)
#
# Commands:
#   install     check the runtime -> download Wanxiang data -> pull images -> start both containers -> write the Gateway address for the app
#   data        download only the Wanxiang data (does nothing if it is already there; --refresh-data downloads again)
#   up          start the two containers (does nothing if they are already running)
#   down        stop and remove the two containers; keeps the Wanxiang data and the user lexicon
#   restart     down, then up
#   status      state of the containers and Gateway; exit code 0 when both are healthy
#   logs [gateway|wanxiang] [runtime logs options, e.g. -f]
#   update      pull new images and recreate the containers (re-downloads the Wanxiang data if its pinned version changed)
#   build       build images from source (run inside the repo; tag :local); then start with --local
#   uninstall   stop containers and delete the Gateway address file and generated config; --purge also deletes the Wanxiang data this script downloaded, the user lexicon and the images
#   version     versions of the script and images
#
# Options:
#   --runtime docker|podman   Docker (Docker Desktop or OrbStack) when its daemon answers, otherwise Podman when its machine answers. Default: that choice
#   --version X.Y.Z|latest    image tag (default: DEFAULT_VERSION below; a release copy has the release version written in)
#   --wanxiang-dir DIR        Wanxiang data directory (default: ~/Library/Application Support/pinshuo/wanxiang)
#   --local                   use the locally built images (pinshuo-gateway:local, pinshuo-backend-wanxiang:local), no pull
#   --no-data                 do not download Wanxiang data (the data directory must be prepared; without the schema file the backend will not start)
#   --refresh-data            data and update download the Wanxiang data again, even if it is already there
#   --no-wait                 do not wait for Gateway to be ready after up
#   --purge                   with uninstall, also delete the Wanxiang data (only data this script downloaded), the user lexicon and the images
#   --dry-run                 only print the commands that would change the system (download, pull, start containers, write files); do not run them
#   -h, --help                show this help
#
# Environment variables (all have defaults):
#   PINSHUO_RUNTIME (docker or podman)  PINSHUO_VERSION  PINSHUO_REGISTRY (default ghcr.io/pinshuo-org)  PINSHUO_GATEWAY_IMAGE  PINSHUO_WANXIANG_IMAGE
#   PINSHUO_WANXIANG_DIR  PINSHUO_WAIT_SECONDS (default 240)  PINSHUO_MEM_GATEWAY (default 256m)  PINSHUO_MEM_WANXIANG (default 1536m)
#   PINSHUO_WANXIANG_AUTO_PHRASE (default false; recreate the container after changing it)
#   PINSHUO_WANXIANG_ZIP_URL  PINSHUO_WANXIANG_GRAM_URL  PINSHUO_WANXIANG_ZIP_SHA256  PINSHUO_WANXIANG_GRAM_SHA256 (the same overrides as deploy/pinshuo-install.sh)
#
# What it does and does not do:
#   - The Gateway is published on 127.0.0.1:50151 only. Inside its container it listens on all interfaces (listen_any_interface, ADR 0055), because the runtime cannot publish a port bound to the container's own loopback.
#   - The address the app reads is written to $XDG_CONFIG_HOME/pinshuo/gateway-addr, or ~/.config/pinshuo/gateway-addr when XDG_CONFIG_HOME is unset or empty (the config directory pinshuo-config uses on non-Windows systems).
#     Its first line is 127.0.0.1:50151.
#   - The two containers share their sockets through the named volume pinshuo-run. No Unix socket is bind-mounted from the Mac, because whether one crosses the VM boundary depends on the runtime.
#   - The Wanxiang data and the generated Gateway config live under ~/Library/Application Support/pinshuo. The data directory is bind-mounted into the VM; the runtimes share /Users by default.
#   - It does not install a container runtime, and it does not make Docker Desktop or OrbStack start at sign-in: turn that on in their settings. Podman needs podman machine start.
#   - It does not touch the input method: the app is installed and enabled by the package and the user.
#   - Pinyin only (Gateway + Wanxiang backend). Speech backends are not here.
#   - Containers carry the label io.pinshuo.installer=1. A container with the same name but without the label is left alone, and the script stops.
#   - Docker Desktop 29 refuses --log-opt max-file=1, so the docker branch uses max-file=2 (the same finding as deploy/windows/pinshuo-install.ps1).
#   - Nothing here has been run on a Mac yet. deploy/tests/install-macos-dry-run.sh runs it on Linux with a fake uname, docker and podman.

set -euo pipefail

# Release stamp: release.yml writes the release version into this line (the same marker deploy/pinshuo-install.sh uses).
DEFAULT_VERSION="latest" # release-stamp: release.yml rewrites this to the release version when publishing

REPO_URL="https://github.com/Pinshuo-org/pinshuo"

# Container names, labels, socket volume and images match deploy/pinshuo-install.sh and deploy/windows/pinshuo-install.ps1.
GATEWAY_CONTAINER=pinshuo-gateway
BACKEND_CONTAINER=pinshuo-wanxiang
GATEWAY_IMAGE_NAME=pinshuo-gateway
BACKEND_IMAGE_NAME=pinshuo-backend-wanxiang
RUN_VOLUME=pinshuo-run
LABEL_KEY=io.pinshuo.installer
HOST_PORT=50151
BACKEND_SOCKET_IN_CONTAINER=/run/pinshuo/wanxiang.sock
HEALTH_BIN=/usr/local/bin/pinshuo-healthcheck
DATA_MARKER=".pinshuo-install-data"

# Wanxiang data: keep these five lines equal to the ones in deploy/pinshuo-install.sh (deploy/tests/install-macos-dry-run.sh checks it).
WANXIANG_VERSION="v18.3.0"
WANXIANG_ZIP_SHA256="${PINSHUO_WANXIANG_ZIP_SHA256:-b27218b5f5a417c5f18324d0a02f94e9b51aa9069564c400f435e07077febf9a}"
WANXIANG_GRAM_SHA256="${PINSHUO_WANXIANG_GRAM_SHA256:-8faf066988a00fdd31e0d80f231e0b8db8ea78f3412b3214c700fd3ebb53af0e}"
WANXIANG_ZIP_URL="${PINSHUO_WANXIANG_ZIP_URL:-https://github.com/amzxyz/rime_wanxiang/releases/download/${WANXIANG_VERSION}/rime-wanxiang-base.zip}"
WANXIANG_GRAM_URL="${PINSHUO_WANXIANG_GRAM_URL:-https://github.com/amzxyz/rime-wanxiang-data/releases/download/LTS/wanxiang-lts-zh-hans.gram}"

SELF="${BASH_SOURCE[0]:-}"
APP_SUPPORT="$HOME/Library/Application Support/pinshuo"
INSTALL_DIR="$APP_SUPPORT/install"
GATEWAY_CONFIG="$INSTALL_DIR/gateway.toml"
DEFAULT_WANXIANG_DIR="$APP_SUPPORT/wanxiang"
# The config directory of pinshuo-config on non-Windows systems: $XDG_CONFIG_HOME/pinshuo, or ~/.config/pinshuo when XDG_CONFIG_HOME is unset or empty.
if [ -n "${XDG_CONFIG_HOME:-}" ]; then CONFIG_DIR="$XDG_CONFIG_HOME/pinshuo"; else CONFIG_DIR="$HOME/.config/pinshuo"; fi
ADDR_FILE="$CONFIG_DIR/gateway-addr"

# ---------- output ----------

QUIET=0
say() { [ "$QUIET" = 1 ] || printf '%s\n' "$*"; }
step() { [ "$QUIET" = 1 ] || printf '\n== %s\n' "$*"; }
warn() { printf 'Warning: %s\n' "$*" >&2; }
die() { printf 'Error: %s\n' "$*" >&2; exit 1; }

DRY_RUN=0
# Every command that changes the system goes through here: with --dry-run it only prints.
act() {
  if [ "$DRY_RUN" = 1 ]; then
    printf '[dry-run]'
    printf ' %q' "$@"
    printf '\n'
  else
    "$@"
  fi
}
# Like act, but drops stdout when running (docker run prints the container ID); with --dry-run the command is still printed.
act_q() {
  if [ "$DRY_RUN" = 1 ]; then act "$@"; else "$@" >/dev/null; fi
}

# ---------- settings ----------

RUNTIME_SETTING="" OPT_RUNTIME="" OPT_VERSION="" OPT_WANXIANG_DIR="" OPT_LOCAL="" OPT_NO_DATA=0 OPT_REFRESH_DATA=0 OPT_PURGE=0 NO_WAIT=0
CMD="" ARGS=()

resolve_settings() {
  RUNTIME_SETTING="${OPT_RUNTIME:-${PINSHUO_RUNTIME:-}}"
  case "$RUNTIME_SETTING" in ""|docker|podman) ;; *) die "the container runtime must be docker or podman, got: $RUNTIME_SETTING" ;; esac
  VERSION="${OPT_VERSION:-${PINSHUO_VERSION:-$DEFAULT_VERSION}}"
  VERSION="${VERSION#v}"
  WANXIANG_DIR="${OPT_WANXIANG_DIR:-${PINSHUO_WANXIANG_DIR:-$DEFAULT_WANXIANG_DIR}}"
  case "$WANXIANG_DIR" in /*) ;; *) WANXIANG_DIR="$PWD/$WANXIANG_DIR" ;; esac
  LOCAL="${OPT_LOCAL:-0}"
  REGISTRY="${PINSHUO_REGISTRY:-ghcr.io/pinshuo-org}"
  WAIT_SECONDS="${PINSHUO_WAIT_SECONDS:-240}"
  GATEWAY_MEMORY="${PINSHUO_MEM_GATEWAY:-256m}"
  BACKEND_MEMORY="${PINSHUO_MEM_WANXIANG:-1536m}"
  AUTO_PHRASE="${PINSHUO_WANXIANG_AUTO_PHRASE:-false}"
  case "$GATEWAY_MEMORY$BACKEND_MEMORY" in *[!0-9kKmMgG]*) die "invalid memory limit format (use values like 512m or 1g): PINSHUO_MEM_GATEWAY=$GATEWAY_MEMORY PINSHUO_MEM_WANXIANG=$BACKEND_MEMORY" ;; esac
  if [ "$LOCAL" = 1 ]; then
    GATEWAY_IMAGE="${PINSHUO_GATEWAY_IMAGE:-$GATEWAY_IMAGE_NAME:local}"
    BACKEND_IMAGE="${PINSHUO_WANXIANG_IMAGE:-$BACKEND_IMAGE_NAME:local}"
  else
    GATEWAY_IMAGE="${PINSHUO_GATEWAY_IMAGE:-$REGISTRY/$GATEWAY_IMAGE_NAME:$VERSION}"
    BACKEND_IMAGE="${PINSHUO_WANXIANG_IMAGE:-$REGISTRY/$BACKEND_IMAGE_NAME:$VERSION}"
  fi
}

# ---------- environment checks ----------

need_macos() {
  [ "$(uname -s)" = Darwin ] || die "this script is for macOS. On Linux use deploy/pinshuo-install.sh; on Windows use deploy/windows/pinshuo-install.ps1."
}

# RT is the command name: docker (Docker Desktop, OrbStack) or podman (Podman machine).
RT=""

detect_runtime() {
  case "$RUNTIME_SETTING" in
    docker|podman) RT="$RUNTIME_SETTING" ;;
    *)
      if command -v docker >/dev/null 2>&1 && docker info >/dev/null 2>&1; then RT=docker
      elif command -v podman >/dev/null 2>&1 && podman info >/dev/null 2>&1; then RT=podman
      elif command -v docker >/dev/null 2>&1 || command -v podman >/dev/null 2>&1; then
        die "a container runtime is installed but not answering. Start Docker Desktop or OrbStack and wait until it is running, or run podman machine start (then add --runtime podman). Nothing was changed."
      else
        die "no container runtime found. Install and start Docker Desktop (https://www.docker.com/products/docker-desktop/) or OrbStack, or Podman (brew install podman; podman machine init; podman machine start; then --runtime podman). Nothing was changed."
      fi
      ;;
  esac
}

need_runtime() {
  need_macos
  [ "$(id -u)" != 0 ] || die "do not run as root: the containers are started by your own Docker Desktop, OrbStack or Podman machine."
  detect_runtime
  command -v "$RT" >/dev/null 2>&1 || die "$RT not found. Install Docker Desktop or OrbStack, or Podman, then run this again."
  "$RT" info >/dev/null 2>&1 || die "cannot reach $RT: start Docker Desktop or OrbStack (docker), or podman machine start (podman), then run this again."
}

container_running() { [ "$("$RT" inspect -f '{{.State.Running}}' "$1" 2>/dev/null || true)" = true ]; }
container_exists() { "$RT" container inspect "$1" >/dev/null 2>&1; }
image_exists() { "$RT" image inspect "$1" >/dev/null 2>&1; }
container_ours() { [ "$("$RT" inspect -f "{{index .Config.Labels \"$LABEL_KEY\"}}" "$1" 2>/dev/null || true)" = 1 ]; }
have_images() { image_exists "$BACKEND_IMAGE" && image_exists "$GATEWAY_IMAGE"; }

# ---------- Wanxiang data ----------

# A schema file in the data directory is ready data; the marker file means this script downloaded it.
data_ready() { [ -f "$WANXIANG_DIR/wanxiang.schema.yaml" ]; }
data_ours() { [ -f "$WANXIANG_DIR/$DATA_MARKER" ]; }
data_marker_version() { sed -n 's/^version=//p' "$WANXIANG_DIR/$DATA_MARKER" 2>/dev/null | head -n 1; }

# SHA-256 of a file: shasum ships with macOS (sha256sum only where coreutils is installed).
sha256_of() {
  if command -v shasum >/dev/null 2>&1; then shasum -a 256 "$1" | awk '{print $1}'
  else sha256sum "$1" | awk '{print $1}'
  fi
}

unzip_to() { # unzip_to <zip> <directory>
  if command -v unzip >/dev/null 2>&1; then unzip -q -o "$1" -d "$2"
  elif command -v ditto >/dev/null 2>&1; then ditto -x -k "$1" "$2"
  else return 1
  fi
}

cmd_data() {
  need_macos
  local refresh=0
  [ "${1:-}" = refresh ] && refresh=1
  if data_ready && [ "$refresh" = 0 ]; then
    say "Wanxiang data is already in $WANXIANG_DIR (wanxiang.schema.yaml), not downloading."
    return 0
  fi
  [ "$OPT_NO_DATA" = 1 ] && { say "--no-data given, not downloading Wanxiang data."; return 0; }
  if data_ready && ! data_ours; then
    die "the Wanxiang data in $WANXIANG_DIR was not downloaded by this script (no $DATA_MARKER), so it is not overwritten. To use it, drop --refresh-data; to switch to the script's version, delete it first or point --wanxiang-dir somewhere else."
  fi
  if ! data_ready && [ -d "$WANXIANG_DIR" ] && [ -n "$(ls -A "$WANXIANG_DIR" 2>/dev/null)" ] && ! data_ours; then
    die "$WANXIANG_DIR is not empty and has no wanxiang.schema.yaml, so the script will not put data in it. Empty it, or point --wanxiang-dir somewhere else."
  fi
  step "Downloading Wanxiang data (rime_wanxiang $WANXIANG_VERSION, about 400 MB)"
  command -v curl >/dev/null 2>&1 || die "curl is required (it ships with macOS)."
  command -v unzip >/dev/null 2>&1 || command -v ditto >/dev/null 2>&1 || die "unzip or ditto is required to extract the package (both ship with macOS)."
  if [ "$DRY_RUN" = 1 ]; then
    say "[dry-run] curl $WANXIANG_ZIP_URL"
    say "[dry-run] curl $WANXIANG_GRAM_URL"
    say "[dry-run] check the SHA-256 of both files; extract to $WANXIANG_DIR, write $DATA_MARKER and the notice file"
    return 0
  fi
  local tmp progress
  progress="--progress-bar"
  [ "$QUIET" = 1 ] && progress="--silent"
  tmp=$(mktemp -d "${TMPDIR:-/tmp}/pinshuo-data.XXXXXX")
  # shellcheck disable=SC2064
  trap "rm -rf '$tmp'" EXIT
  # shellcheck disable=SC2086
  curl -fL --retry 5 --retry-delay 3 $progress -o "$tmp/wanxiang.zip" "$WANXIANG_ZIP_URL" \
    || die "download failed: $WANXIANG_ZIP_URL (no network, or the upstream release moved). You can also prepare the data yourself and point --wanxiang-dir at it."
  [ "$(sha256_of "$tmp/wanxiang.zip")" = "$WANXIANG_ZIP_SHA256" ] \
    || die "SHA-256 mismatch for the schema package (expected $WANXIANG_ZIP_SHA256), not using it. Upstream may have re-uploaded the release: use a newer script, or prepare the data yourself with --wanxiang-dir."
  curl -fL --retry 5 --retry-delay 3 $progress -o "$tmp/wanxiang.gram" "$WANXIANG_GRAM_URL" \
    || die "download failed: $WANXIANG_GRAM_URL"
  [ "$(sha256_of "$tmp/wanxiang.gram")" = "$WANXIANG_GRAM_SHA256" ] \
    || die "SHA-256 mismatch for the grammar model (expected $WANXIANG_GRAM_SHA256), not using it. The upstream LTS release is a rolling release and may have been re-uploaded: use a newer script, or set PINSHUO_WANXIANG_GRAM_SHA256 to the new value (after checking the digest on the upstream release page yourself), or prepare the data yourself with --wanxiang-dir."
  mkdir -p "$tmp/data" "$WANXIANG_DIR"
  unzip_to "$tmp/wanxiang.zip" "$tmp/data" || die "failed to extract the schema package"
  [ -f "$tmp/data/wanxiang.schema.yaml" ] || die "the schema package has no wanxiang.schema.yaml; did the upstream directory layout change?"
  rm -f "$tmp"/data/custom/*.jpg
  mv -f "$tmp/wanxiang.gram" "$tmp/data/wanxiang-lts-zh-hans.gram"
  # A new version replaces the build output (librime redeploys); the user lexicon (*.userdb) is kept.
  rm -rf "$WANXIANG_DIR/build"
  cp -a "$tmp/data/." "$WANXIANG_DIR/"
  {
    echo "version=$WANXIANG_VERSION"
    echo "gram_sha256=$WANXIANG_GRAM_SHA256"
  } >"$WANXIANG_DIR/$DATA_MARKER"
  cat >"$WANXIANG_DIR/PINSHUO-DATA-NOTICE.txt" <<EOF
Wanxiang Pinyin (rime_wanxiang) schema data and grammar model, downloaded from upstream by pinshuo-install; not distributed with Pinshuo.

Authors: amzxyz and others, https://github.com/amzxyz/rime_wanxiang
Schema package: rime-wanxiang-base.zip, $WANXIANG_VERSION
Grammar model: https://github.com/amzxyz/rime-wanxiang-data (wanxiang-lts-zh-hans.gram from the LTS release)
License: CC BY 4.0, https://creativecommons.org/licenses/by/4.0/legalcode
Changes: none to the content. To reduce the size, the images (*.jpg) in the custom/ directory of the schema package were deleted.

This directory is writable by the Wanxiang backend: the deployment output build/ and the user lexicon (*.userdb) are also written here.
EOF
  say "Wanxiang data ready: $WANXIANG_DIR"
}

# ---------- images ----------

cmd_pull() {
  [ "$LOCAL" = 1 ] && { say "using locally built images, not pulling."; return 0; }
  step "Pulling images (version $VERSION)"
  local img
  for img in "$BACKEND_IMAGE" "$GATEWAY_IMAGE"; do
    act "$RT" pull "$img" || die "failed to pull $img: no network, the version does not exist, or this package is not public yet. You can run deploy/macos/pinshuo-install.sh build in the repo and then use --local for the local images."
  done
}

cmd_build() {
  need_runtime
  if [ -z "$SELF" ] || [ ! -f "$SELF" ]; then die "build must run from deploy/macos/pinshuo-install.sh in the repo."; fi
  local repo
  repo=$(cd -- "$(dirname -- "$SELF")/../.." && pwd)
  if [ ! -f "$repo/gateway/Containerfile" ] || [ ! -f "$repo/backends/wanxiang/Containerfile" ]; then
    die "$repo is not the root of the Pinshuo repo."
  fi
  step "Building images"
  act "$RT" build -f "$repo/backends/wanxiang/Containerfile" -t "$BACKEND_IMAGE_NAME:local" "$repo"
  act "$RT" build -f "$repo/gateway/Containerfile" -t "$GATEWAY_IMAGE_NAME:local" "$repo"
  say "Build complete. Start with the local images: pinshuo-install.sh up --local"
}

# ---------- containers ----------

# Anything not started by this script is left alone: a same-named container without the label stops the script before anything is changed.
refuse_foreign_containers() {
  local c
  for c in "$GATEWAY_CONTAINER" "$BACKEND_CONTAINER"; do
    if container_exists "$c" && ! container_ours "$c"; then
      die "container $c already exists but was not started by this script (no label $LABEL_KEY). If deploy/pinshuo.sh started it, first run bash deploy/pinshuo.sh down in the repo; the scripts manage the same set of services and cannot run at the same time."
    fi
  done
}

stop_and_remove() {
  local c
  for c in "$GATEWAY_CONTAINER" "$BACKEND_CONTAINER"; do
    if container_exists "$c"; then
      container_ours "$c" || die "container $c was not started by this script (no label $LABEL_KEY)."
      act_q "$RT" stop -t 10 "$c" 2>/dev/null || true
      act_q "$RT" rm -f "$c"
    fi
  done
}

# The socket volume is recreated on every up: a socket left by the last run would stop the new backend from starting.
remove_run_volume() {
  act_q "$RT" volume rm -f "$RUN_VOLUME" 2>/dev/null || true
}

cmd_down() {
  need_runtime
  step "Stopping containers"
  stop_and_remove
  remove_run_volume
  say "Stopped. Wanxiang data and user lexicon are kept in $WANXIANG_DIR."
}

# The Gateway listens on a TCP port inside its container, and the Gateway image has no shell or client to ask it with. The port is probed from the Mac instead:
# the runtime's forwarder accepts the connection even before the Gateway is up and then closes it, so a reply to the HTTP/2 client preface is what shows the Gateway is there.
gateway_ok() {
  (
    exec 3<>"/dev/tcp/127.0.0.1/$HOST_PORT" || exit 1
    printf 'PRI * HTTP/2.0\r\n\r\nSM\r\n\r\n' >&3 2>/dev/null || exit 1
    read -r -t 2 -n 1 _ <&3 2>/dev/null || exit 1
  )
}
# The backend is asked with GetHealth through the health check program in its image (exec form: the image has no shell).
backend_ok() { "$RT" exec "$BACKEND_CONTAINER" "$HEALTH_BIN" "$BACKEND_SOCKET_IN_CONTAINER" 2>&1; }

wait_ready() {
  [ "$DRY_RUN" = 1 ] && return 0
  [ "$NO_WAIT" = 1 ] && return 0
  say "Waiting for Gateway and the Wanxiang backend to be ready (the first run deploys the Wanxiang scheme, which can take a minute or two; waiting up to ${WAIT_SECONDS} seconds)..."
  local waited=0 c
  while [ "$waited" -lt "$WAIT_SECONDS" ]; do
    for c in "$BACKEND_CONTAINER" "$GATEWAY_CONTAINER"; do
      if ! container_running "$c"; then
        warn "container $c is not running. Recent logs:"
        "$RT" logs --tail 20 "$c" >&2 2>&1 || true
        return 1
      fi
    done
    if gateway_ok && backend_ok >/dev/null; then
      say "Ready (took ${waited} seconds). Gateway scans the backends every 5 seconds, so Wanxiang will be added to the pinyin list within a few seconds."
      return 0
    fi
    sleep 2
    waited=$((waited + 2))
  done
  warn "waited ${WAIT_SECONDS} seconds, still not ready. See the logs: pinshuo-install logs wanxiang"
  warn "recent backend logs:"
  "$RT" logs --tail 40 "$BACKEND_CONTAINER" >&2 2>&1 || true
  backend_ok >&2 || true
  return 1
}

# Generated Gateway config: the same backend list and timeouts as deploy/windows/pinshuo-install.ps1. Overwritten on every up.
write_gateway_config() {
  if [ "$DRY_RUN" = 1 ]; then say "[dry-run] write $GATEWAY_CONFIG"; return 0; fi
  mkdir -p "$INSTALL_DIR"
  cat >"$GATEWAY_CONFIG" <<'EOF'
# Generated by pinshuo-install (macOS); overwritten on every up.
[gateway]
listen = "tcp:0.0.0.0:50151"
listen_any_interface = true
# Auto-register: scans /run/pinshuo for <backend id>.sock every 5 seconds, so a backend that starts late is fine.
discover = "/run/pinshuo"
discover_hosting = "container"
discover_interval_ms = 5000
speech_final_timeout_ms = 10000

# Wanxiang candidates update quickly; the 1000 ms timeout leaves room for the first session setup and occasional redeployments.
[[backend]]
id = "wanxiang"
address = "unix:/run/pinshuo/wanxiang.sock"
hosting = "container"
request_timeout_ms = 1000
connect_timeout_ms = 1000
health_interval_ms = 1000
retry_initial_ms = 200
retry_max_ms = 5000
EOF
  chmod 0644 "$GATEWAY_CONFIG"
}

# The address file the app reads: one line, UTF-8 without a byte order mark, LF line end.
write_addr_file() {
  if [ "$DRY_RUN" = 1 ]; then say "[dry-run] write $ADDR_FILE: 127.0.0.1:$HOST_PORT"; return 0; fi
  mkdir -p "$CONFIG_DIR"
  printf '127.0.0.1:%s\n' "$HOST_PORT" >"$ADDR_FILE"
  say "Gateway address for the app: $ADDR_FILE"
}

cmd_up() {
  need_runtime
  step "Starting Gateway and the Wanxiang backend"
  refuse_foreign_containers
  if container_running "$GATEWAY_CONTAINER" && container_running "$BACKEND_CONTAINER"; then
    say "Both containers are already running."
    [ "$DRY_RUN" = 1 ] || write_addr_file
    return 0
  fi
  if ! have_images; then
    if [ "$LOCAL" = 1 ]; then
      die "$GATEWAY_IMAGE_NAME:local and $BACKEND_IMAGE_NAME:local are not on this machine. First run: pinshuo-install.sh build"
    fi
    cmd_pull
  fi
  data_ready || [ "$OPT_NO_DATA" = 1 ] || [ "$DRY_RUN" = 1 ] || die "$WANXIANG_DIR has no wanxiang.schema.yaml; the backend cannot start. First run pinshuo-install.sh data (downloads the Wanxiang data), or use --wanxiang-dir to point at prepared data."
  stop_and_remove
  remove_run_volume
  act mkdir -p "$WANXIANG_DIR"
  write_gateway_config

  # The two runtimes differ only in the logging options. Both run the containers as root inside the VM (--user 0:0), so the shared socket volume needs no permission setup (as on Windows).
  local -a common
  common=(--detach --restart unless-stopped --stop-signal SIGINT --user 0:0 --label "$LABEL_KEY=1" -v "$RUN_VOLUME:/run/pinshuo")
  case "$RT" in
    podman) common+=(--security-opt label=disable --log-driver k8s-file --log-opt max-size=10mb) ;;
    docker) common+=(--log-opt max-size=10m --log-opt max-file=2) ;;
  esac

  local -a backend gateway
  backend=("${common[@]}" --name "$BACKEND_CONTAINER" --init --memory "$BACKEND_MEMORY" --memory-swap "$BACKEND_MEMORY"
    -e "PINSHUO_WANXIANG_AUTO_PHRASE=$AUTO_PHRASE" -v "$WANXIANG_DIR:/var/lib/pinshuo/wanxiang"
    "$BACKEND_IMAGE" --listen "unix:$BACKEND_SOCKET_IN_CONTAINER" --engine-id wanxiang --schema wanxiang --user-data-dir /var/lib/pinshuo/wanxiang)
  gateway=("${common[@]}" --name "$GATEWAY_CONTAINER" --memory "$GATEWAY_MEMORY" --memory-swap "$GATEWAY_MEMORY"
    -p "127.0.0.1:$HOST_PORT:$HOST_PORT" -v "$GATEWAY_CONFIG:/etc/pinshuo/gateway.toml:ro"
    "$GATEWAY_IMAGE" --config /etc/pinshuo/gateway.toml)

  act_q "$RT" run "${backend[@]}"
  act_q "$RT" run "${gateway[@]}"
  [ "$DRY_RUN" = 1 ] || say "Containers started."
  write_addr_file
  wait_ready
}

cmd_restart() {
  need_runtime
  # Confirm the images are available before stopping the containers: if the pull fails, do not stop the running containers.
  if ! have_images; then
    [ "$LOCAL" = 1 ] && die "$GATEWAY_IMAGE_NAME:local and $BACKEND_IMAGE_NAME:local are not on this machine. First run: pinshuo-install.sh build"
    cmd_pull
  fi
  cmd_down
  cmd_up
}

cmd_status() {
  need_runtime
  local c ok=1 out
  for c in "$BACKEND_CONTAINER" "$GATEWAY_CONTAINER"; do
    if container_running "$c"; then
      printf '%-18s running  %s\n' "$c" "$("$RT" inspect -f '{{.Config.Image}}' "$c")"
    elif container_exists "$c"; then
      printf '%-18s stopped (%s)\n' "$c" "$("$RT" inspect -f '{{.State.Status}}' "$c")"
      ok=0
    else
      printf '%-18s missing\n' "$c"
      ok=0
    fi
  done
  printf 'Wanxiang data dir  %s\n' "$WANXIANG_DIR"
  printf 'address file       %s\n' "$ADDR_FILE"
  if container_running "$GATEWAY_CONTAINER"; then
    if gateway_ok; then printf 'gateway: accepting connections on 127.0.0.1:%s\n' "$HOST_PORT"; else printf 'gateway: not answering on 127.0.0.1:%s\n' "$HOST_PORT"; ok=0; fi
  fi
  if container_running "$BACKEND_CONTAINER"; then
    out=$(backend_ok) || ok=0
    printf 'wanxiang: %s\n' "$out"
  fi
  [ "$ok" = 1 ] || return 1
}

cmd_logs() {
  need_runtime
  local which="${1:-}"
  case "$which" in
    gateway) shift; "$RT" logs "$@" "$GATEWAY_CONTAINER" ;;
    wanxiang|backend) shift; "$RT" logs "$@" "$BACKEND_CONTAINER" ;;
    *) "$RT" logs "$@" "$GATEWAY_CONTAINER"; echo "---- wanxiang ----"; "$RT" logs "$@" "$BACKEND_CONTAINER" ;;
  esac
}

cmd_update() {
  need_runtime
  [ "$LOCAL" = 1 ] && die "locally built images are updated with build, not update."
  # Data this script downloaded is replaced when this version of the script pins a different one (or with --refresh-data). Data you prepared yourself is not touched.
  if [ "$OPT_REFRESH_DATA" = 1 ] || { data_ours && [ "$(data_marker_version)" != "$WANXIANG_VERSION" ]; }; then
    cmd_data refresh
  fi
  cmd_pull
  step "Recreating containers with the new images"
  stop_and_remove
  cmd_up
}

# ---------- install / uninstall / version ----------

cmd_install() {
  need_runtime
  [ "$DRY_RUN" = 1 ] && say "(--dry-run: the commands below are only printed, not run)"
  step "Environment"
  say "$RT: $("$RT" --version 2>/dev/null | head -n 1); image version: $([ "$LOCAL" = 1 ] && echo 'local build' || echo "$VERSION")"
  cmd_data
  cmd_up
  step "Done"
  [ "$DRY_RUN" = 1 ] || say "Gateway and Wanxiang backend: $(container_running "$GATEWAY_CONTAINER" && container_running "$BACKEND_CONTAINER" && echo running || echo 'not running')"
  say "Common commands: pinshuo-install.sh status | logs wanxiang -f | down | update"
  say "Docker Desktop and OrbStack start their containers at sign-in only if you turn that on in their settings; Podman needs podman machine start."
  say "The speech recognition backends are not here; see $REPO_URL/blob/main/deploy/README.md."
}

cmd_uninstall() {
  need_runtime
  step "Uninstalling"
  stop_and_remove
  remove_run_volume
  act rm -f "$ADDR_FILE" "$GATEWAY_CONFIG"
  if [ "$OPT_PURGE" = 1 ]; then
    if data_ours; then
      act rm -rf "$WANXIANG_DIR"
      say "Deleted the Wanxiang data and user lexicon: $WANXIANG_DIR"
    elif [ -d "$WANXIANG_DIR" ]; then
      say "Did not delete $WANXIANG_DIR: the data in it was not downloaded by this script (no $DATA_MARKER); please handle it yourself."
    fi
    act "$RT" rmi -f "$GATEWAY_IMAGE" "$BACKEND_IMAGE" >/dev/null 2>&1 || true
    say "Deleted the images."
  else
    say "Kept the Wanxiang data, the user lexicon in $WANXIANG_DIR, and the images. To delete them too: pinshuo-install.sh uninstall --purge"
  fi
}

cmd_version() {
  say "Default script version: $DEFAULT_VERSION"
  say "Backend image: $BACKEND_IMAGE"
  say "Gateway image: $GATEWAY_IMAGE"
  say "Wanxiang data: rime_wanxiang $WANXIANG_VERSION ($WANXIANG_DIR)"
}

usage() {
  if [ -n "$SELF" ] && [ -f "$SELF" ]; then
    sed -n '2,/^set -euo/p' "$SELF" | sed '$d' | sed 's/^# \{0,1\}//'
  else
    echo "Usage: pinshuo-install.sh <install|data|up|down|restart|status|logs|update|build|uninstall|version> [options]"
    echo "Full documentation: $REPO_URL/blob/main/deploy/README.md"
  fi
}

# ---------- arguments ----------

parse_args() {
  while [ "$#" -gt 0 ]; do
    # Arguments after logs are passed unchanged to the container runtime's logs (for example -f, --tail 50).
    if [ "$CMD" = logs ]; then ARGS+=("$@"); break; fi
    case "$1" in
      -h|--help) usage; exit 0 ;;
      --runtime) [ "$#" -ge 2 ] || die "--runtime needs an argument"; OPT_RUNTIME="$2"; shift 2 ;;
      --runtime=*) OPT_RUNTIME="${1#*=}"; shift ;;
      --version) [ "$#" -ge 2 ] || die "--version needs an argument"; OPT_VERSION="$2"; shift 2 ;;
      --version=*) OPT_VERSION="${1#*=}"; shift ;;
      --wanxiang-dir) [ "$#" -ge 2 ] || die "--wanxiang-dir needs an argument"; OPT_WANXIANG_DIR="$2"; shift 2 ;;
      --wanxiang-dir=*) OPT_WANXIANG_DIR="${1#*=}"; shift ;;
      --local) OPT_LOCAL=1; shift ;;
      --no-data) OPT_NO_DATA=1; shift ;;
      --refresh-data) OPT_REFRESH_DATA=1; shift ;;
      --purge) OPT_PURGE=1; shift ;;
      --no-wait) NO_WAIT=1; shift ;;
      --quiet) QUIET=1; shift ;;
      --dry-run) DRY_RUN=1; shift ;;
      --) shift; ARGS+=("$@"); break ;;
      -*) die "unknown option: $1 (see --help)" ;;
      *) if [ -z "$CMD" ]; then CMD="$1"; else ARGS+=("$1"); fi; shift ;;
    esac
  done
}

main() {
  parse_args "$@"
  [ -n "$CMD" ] || { usage; exit 2; }
  resolve_settings
  case "$CMD" in
    install) cmd_install ;;
    data) if [ "$OPT_REFRESH_DATA" = 1 ]; then cmd_data refresh; else cmd_data; fi ;;
    up) cmd_up ;;
    down) cmd_down ;;
    restart) cmd_restart ;;
    status) cmd_status ;;
    logs) cmd_logs "${ARGS[@]+"${ARGS[@]}"}" ;;
    update) cmd_update ;;
    build) cmd_build ;;
    uninstall) cmd_uninstall ;;
    version) cmd_version ;;
    help) usage ;;
    *) die "unknown command: $CMD (see --help)" ;;
  esac
  return 0
}

main "$@"
