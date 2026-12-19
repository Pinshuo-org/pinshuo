#!/usr/bin/env bash
# Pinshuo one-step install script (Linux, rootless podman or docker; does not need podman.socket, podman compose or docker compose).
#
# One command installs everything (pinyin input method frontend + Gateway + Wanxiang backend; the script downloads and verifies the Wanxiang data):
#   curl -fsSL https://github.com/Pinshuo-org/pinshuo/releases/latest/download/pinshuo-install.sh | bash -s -- install
# Or download first, verify the checksum (SHA256SUMS is in the same release), then run:
#   bash pinshuo-install.sh install
#
# Usage: pinshuo-install.sh <command> [options]
#
# Commands:
#   install     check environment → download Wanxiang data → pull images and start Gateway and Wanxiang backend → install the input method frontend → install this script as ~/.local/bin/pinshuo-install
#   frontend    install only the input method frontend (options --frontend, --with-voice, --with-ui; for an existing backend, or to reinstall the frontend)
#   data        download only the Wanxiang data into the data directory (does nothing if it is already there; --refresh-data downloads again)
#   up          start the two containers (does nothing if they are already running)
#   down        stop and remove the two containers; keeps the Wanxiang data and user lexicon
#   restart     down, then up
#   status      state of the containers and Gateway; exit code 0 when both containers are healthy
#   logs [gateway|wanxiang] [container runtime logs options, e.g. -f]
#   doctor      check environment, containers, Gateway and frontend item by item, and suggest fixes
#   update      pull new images and recreate the containers (re-downloads the Wanxiang data if its version changed; the frontend is updated by the distro's package manager)
#   build       build images from source (run inside the repo; tag :local); then start with --local
#   autostart on|off|status   start at login (systemd user service)
#   uninstall   stop containers, remove autostart, delete the script and config; --purge also deletes the Wanxiang data, user lexicon and images
#   version     versions of the script and images
#
# Options:
#   --runtime podman|docker       which container runtime to use. Default: podman if present, otherwise docker; specify it if both are installed and you want docker
#   --frontend fcitx5|ibus|none   which frontend to install. Default: fcitx5 if present on this machine, otherwise IBus if present, otherwise only the backend
#   --with-voice                  also install the voice package for the frontend (pinshuo-<frontend>-voice). The voice backend is not in this script; see deploy/README.md
#   --with-ui                     also install the UI helper process pinshuo-ui (candidate card, voice panel, floating toolbar; includes Qt, so it is large)
#   --version X.Y.Z|latest        image tag (default: see DEFAULT_VERSION; the script in a release already has the release version written in)
#   --wanxiang-dir DIR            Wanxiang data directory (writable, default ~/.local/share/pinshuo/wanxiang, shared with deploy/pinshuo.sh).
#                                 If it contains <schema>.schema.yaml it is used as is and nothing is downloaded
#   --schema ID                   schema id (default wanxiang). If it is not wanxiang, no data is downloaded; you must prepare the data directory yourself
#   --gateway-config FILE         use your own Gateway config (mounted read-only) instead of the generated one
#   --no-data                     do not download Wanxiang data (the data directory must be prepared; without the schema file the backend will not start)
#   --refresh-data                data and update download the Wanxiang data again, even if it is already there
#   --local                       use the locally built images (pinshuo-gateway:local, pinshuo-backend-wanxiang:local), no pull
#   --autostart                   also enable start at login during install
#   --purge                       with uninstall, also delete the Wanxiang data (only data this script downloaded), the user lexicon and the images
#   --save                        record --runtime, --version, --wanxiang-dir, --schema, --gateway-config and --local in the config
#                                 (install and update always record them)
#   --no-wait                     do not wait for Gateway to be ready after up
#   --dry-run                     only print the commands that would change the system (download, pull, start containers, install packages, write files); do not run them
#   -h, --help                    show this help
#
# Environment variables (all have defaults):
#   PINSHUO_RUNTIME (podman or docker)  PINSHUO_VERSION  PINSHUO_REGISTRY (default ghcr.io/pinshuo-org)  PINSHUO_GATEWAY_IMAGE  PINSHUO_WANXIANG_IMAGE
#   PINSHUO_RUN_DIR (socket directory, default $XDG_RUNTIME_DIR/pinshuo; the frontend reads its address from here too)  PINSHUO_WAIT_SECONDS (wait for readiness, default 240)
#   PINSHUO_MEM_GATEWAY (default 256m)  PINSHUO_MEM_WANXIANG (default 1536m)  PINSHUO_WANXIANG_AUTO_PHRASE (default false; recreate the container after changing it)
#   PINSHUO_COPR_PROJECT  PINSHUO_APT_URL  PINSHUO_BIN_DIR
#
# What it does and does not do:
#   - It does not touch input method processes. After installing the frontend, you must restart fcitx5 or IBus yourself and add the input method (see the hints printed at the end).
#   - It uses sudo only to install and remove distro packages (Fedora COPR, Debian/Ubuntu APT source); every command is printed before it runs.
#   - The frontend needs the environment variable PINSHUO_GATEWAY_ADDR to know where Gateway is: the script writes ~/.config/environment.d/60-pinshuo.conf and sets it in the current systemd user environment;
#     fcitx5 or IBus that are already running cannot read it, so logging out and back in is the safest.
#   - The container names (pinshuo-gateway, pinshuo-wanxiang), socket directory and Wanxiang data directory are the same as in deploy/pinshuo.sh: the two scripts manage the same set of services and cannot run at the same time.
#     Containers carry the label io.pinshuo.installer=1. If a container with the same name lacks this label, this script leaves it alone and asks you to run deploy/pinshuo.sh down first.
#   - Pinyin only (Gateway + Wanxiang backend). Speech recognition backends are not here; see the "One-step install" section of deploy/README.md.
#   - podman and docker each have their own containers and cannot see each other: run down with the old one before switching runtimes.
#   - docker requires the current user to be able to use it directly (in the docker group, or with rootless docker); do not run this script with sudo.
#   - Windows does not use this script: install the Windows installer from the release, then run deploy/windows/pinshuo-install.ps1 (decision 0055; not yet a release asset).

set -euo pipefail

DEFAULT_VERSION="latest" # release-stamp: release.yml rewrites this to the release version when publishing

REPO_URL="https://github.com/Pinshuo-org/pinshuo"
APT_URL="${PINSHUO_APT_URL:-https://pinshuo-org.github.io/pinshuo}"
COPR_PROJECT="${PINSHUO_COPR_PROJECT:-newbe36524/pinshuo}"
# Named apart from the pinshuo-mini APT source: the two products' sources can coexist, and their key and source files do not overwrite each other.
APT_KEYRING="/usr/share/keyrings/pinshuo-full-archive-keyring.gpg"
APT_LIST="/etc/apt/sources.list.d/pinshuo-full.list"

# Container names, image names and the data directory match deploy/pinshuo.sh (two ways to start the same services).
GATEWAY_CONTAINER=pinshuo-gateway
BACKEND_CONTAINER=pinshuo-wanxiang
GATEWAY_IMAGE_NAME=pinshuo-gateway
BACKEND_IMAGE_NAME=pinshuo-backend-wanxiang
GATEWAY_SOCKET_IN_CONTAINER=/run/pinshuo/gateway.sock
BACKEND_SOCKET_IN_CONTAINER=/run/pinshuo/wanxiang.sock
HEALTH_BIN=/usr/local/bin/pinshuo-healthcheck
LABEL_KEY=io.pinshuo.installer

# Wanxiang data: same upstream release as the pinshuo-mini images. When upgrading, change the version and both SHA-256 values (the digest field on the upstream release page);
# on a checksum mismatch the script exits with an error and never swaps the data silently. The LTS grammar model is a rolling release: if upstream re-uploads it, the checksum here goes stale.
# You can then set PINSHUO_WANXIANG_GRAM_SHA256 (the schema package uses PINSHUO_WANXIANG_ZIP_SHA256) as a temporary override, or prepare the data yourself with --wanxiang-dir.
WANXIANG_VERSION="v18.3.0"
WANXIANG_ZIP_SHA256="${PINSHUO_WANXIANG_ZIP_SHA256:-b27218b5f5a417c5f18324d0a02f94e9b51aa9069564c400f435e07077febf9a}"
WANXIANG_GRAM_SHA256="${PINSHUO_WANXIANG_GRAM_SHA256:-8faf066988a00fdd31e0d80f231e0b8db8ea78f3412b3214c700fd3ebb53af0e}"
WANXIANG_ZIP_URL="${PINSHUO_WANXIANG_ZIP_URL:-https://github.com/amzxyz/rime_wanxiang/releases/download/${WANXIANG_VERSION}/rime-wanxiang-base.zip}"
WANXIANG_GRAM_URL="${PINSHUO_WANXIANG_GRAM_URL:-https://github.com/amzxyz/rime-wanxiang-data/releases/download/LTS/wanxiang-lts-zh-hans.gram}"
DATA_MARKER=".pinshuo-install-data"

SELF="${BASH_SOURCE[0]:-}"
CONFIG_HOME="${XDG_CONFIG_HOME:-$HOME/.config}"
DATA_HOME="${XDG_DATA_HOME:-$HOME/.local/share}"
CONFIG_DIR="$CONFIG_HOME/pinshuo-install"
CONFIG_FILE="$CONFIG_DIR/config"
GENERATED_GATEWAY_CONFIG="$CONFIG_DIR/gateway.toml"
ENV_FILE="$CONFIG_HOME/environment.d/60-pinshuo.conf"
BIN_DIR="${PINSHUO_BIN_DIR:-$HOME/.local/bin}"
BIN="$BIN_DIR/pinshuo-install"
UNIT_DIR="$CONFIG_HOME/systemd/user"
UNIT_FILE="$UNIT_DIR/pinshuo-install.service"
UNIT_NAME=pinshuo-install.service
SOCK_PATH_MAX=107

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
# Like act, but drops stdout when running (podman run prints the container ID); with --dry-run the command is still printed.
act_q() {
  if [ "$DRY_RUN" = 1 ]; then act "$@"; else "$@" >/dev/null; fi
}
# Commands that need root: print them, then run them with sudo.
priv() {
  if [ "$DRY_RUN" = 1 ]; then
    printf '[dry-run] sudo'
    printf ' %q' "$@"
    printf '\n'
  elif [ "$(id -u)" = 0 ]; then
    # root (for example when installing the frontend inside a container) does not need sudo.
    printf '+'
    printf ' %q' "$@"
    printf '\n'
    "$@"
  else
    printf '+ sudo'
    printf ' %q' "$@"
    printf '\n'
    sudo "$@"
  fi
}

# ---------- configuration ----------

CFG_VERSION="" CFG_WANXIANG_DIR="" CFG_GATEWAY_CONFIG="" CFG_SCHEMA="" CFG_LOCAL="" CFG_RUNTIME=""

load_config() {
  [ -f "$CONFIG_FILE" ] || return 0
  local k v
  while IFS='=' read -r k v; do
    case "$k" in
      VERSION|WANXIANG_DIR|GATEWAY_CONFIG|SCHEMA|LOCAL|RUNTIME) printf -v "CFG_$k" '%s' "$v" ;;
    esac
  done <"$CONFIG_FILE"
}

save_config() {
  [ "$DRY_RUN" = 1 ] && { say "[dry-run] write $CONFIG_FILE"; return 0; }
  mkdir -p "$CONFIG_DIR"
  {
    echo "# Pinshuo one-step install config, written by pinshuo-install; only these keys are read."
    echo "VERSION=$VERSION"
    echo "WANXIANG_DIR=$WANXIANG_DIR"
    echo "GATEWAY_CONFIG=$USER_GATEWAY_CONFIG"
    echo "SCHEMA=$SCHEMA"
    echo "LOCAL=$LOCAL"
    echo "RUNTIME=${RT:-$RUNTIME_SETTING}"
  } >"$CONFIG_FILE"
}

# Priority: command line > environment variables > config file > defaults. Command-line options are applied again after parse_args.
resolve_settings() {
  RUNTIME_SETTING="${OPT_RUNTIME:-${PINSHUO_RUNTIME:-$CFG_RUNTIME}}"
  case "$RUNTIME_SETTING" in ""|podman|docker) ;; *) die "the container runtime must be podman or docker, got: $RUNTIME_SETTING" ;; esac
  VERSION="${OPT_VERSION:-${PINSHUO_VERSION:-${CFG_VERSION:-$DEFAULT_VERSION}}}"
  WANXIANG_DIR="${OPT_WANXIANG_DIR:-${PINSHUO_WANXIANG_DIR:-${CFG_WANXIANG_DIR:-$DATA_HOME/pinshuo/wanxiang}}}"
  USER_GATEWAY_CONFIG="${OPT_GATEWAY_CONFIG:-${PINSHUO_GATEWAY_CONFIG:-$CFG_GATEWAY_CONFIG}}"
  SCHEMA="${OPT_SCHEMA:-${PINSHUO_WANXIANG_SCHEMA:-${CFG_SCHEMA:-wanxiang}}}"
  LOCAL="${OPT_LOCAL:-${CFG_LOCAL:-0}}"
  REGISTRY="${PINSHUO_REGISTRY:-ghcr.io/pinshuo-org}"
  RUN_DIR="${PINSHUO_RUN_DIR:-${XDG_RUNTIME_DIR:-/run/user/$(id -u)}/pinshuo}"
  WAIT_SECONDS="${PINSHUO_WAIT_SECONDS:-240}"
  GATEWAY_MEMORY="${PINSHUO_MEM_GATEWAY:-256m}"
  BACKEND_MEMORY="${PINSHUO_MEM_WANXIANG:-1536m}"
  case "$GATEWAY_MEMORY$BACKEND_MEMORY" in *[!0-9kKmMgG]*) die "invalid memory limit format (use values like 512m or 1g): PINSHUO_MEM_GATEWAY=$GATEWAY_MEMORY PINSHUO_MEM_WANXIANG=$BACKEND_MEMORY" ;; esac
  if [ "$LOCAL" = 1 ]; then
    GATEWAY_IMAGE="${PINSHUO_GATEWAY_IMAGE:-$GATEWAY_IMAGE_NAME:local}"
    BACKEND_IMAGE="${PINSHUO_WANXIANG_IMAGE:-$BACKEND_IMAGE_NAME:local}"
  else
    GATEWAY_IMAGE="${PINSHUO_GATEWAY_IMAGE:-$REGISTRY/$GATEWAY_IMAGE_NAME:$VERSION}"
    BACKEND_IMAGE="${PINSHUO_WANXIANG_IMAGE:-$REGISTRY/$BACKEND_IMAGE_NAME:$VERSION}"
  fi
  case "$WANXIANG_DIR" in /*) ;; *) WANXIANG_DIR="$PWD/$WANXIANG_DIR" ;; esac
  if [ -n "$USER_GATEWAY_CONFIG" ]; then
    [ -f "$USER_GATEWAY_CONFIG" ] || die "--gateway-config is not a file: $USER_GATEWAY_CONFIG"
    USER_GATEWAY_CONFIG=$(cd -- "$(dirname -- "$USER_GATEWAY_CONFIG")" && pwd)/$(basename -- "$USER_GATEWAY_CONFIG")
    GATEWAY_CONFIG="$USER_GATEWAY_CONFIG"
  else
    GATEWAY_CONFIG="$GENERATED_GATEWAY_CONFIG"
  fi
}

# ---------- environment checks ----------

need_linux() {
  [ "$(uname -s)" = Linux ] || die "this script only supports Linux. On Windows, use the installer from the release."
}

# Container runtime: RT is the command name (podman or docker); RT_ROOTLESS is 1 for rootless, 0 when the daemon runs as root (only docker can).
RT="" RT_ROOTLESS=1

detect_runtime() {
  case "$RUNTIME_SETTING" in
    podman|docker) RT="$RUNTIME_SETTING" ;;
    *)
      if command -v podman >/dev/null 2>&1; then RT=podman
      elif command -v docker >/dev/null 2>&1; then RT=docker
      else die "podman or docker not found. Fedora: sudo dnf install podman; Debian/Ubuntu: sudo apt install podman."
      fi
      ;;
  esac
}

runtime_install_hint() {
  case "$RT" in
    podman) echo "Fedora: sudo dnf install podman;Debian/Ubuntu: sudo apt install podman" ;;
    *) echo "For installation see https://docs.docker.com/engine/install/ ; after installing, let the current user use it, or switch to rootless docker" ;;
  esac
}

need_runtime() {
  need_linux
  [ "$(id -u)" != 0 ] || die "do not run as root: containers use rootless podman or the current user's docker, and the script calls sudo itself where the frontend needs it."
  detect_runtime
  command -v "$RT" >/dev/null 2>&1 || die "$RT not found. $(runtime_install_hint)."
  case "$RT" in
    podman)
      local major
      major=$(podman --version | sed -n 's/^podman version \([0-9]*\)\..*/\1/p')
      [ "${major:-0}" -ge 4 ] || die "podman is too old ($(podman --version)); 4.x or newer is required."
      [ "$(podman info --format '{{.Host.Security.Rootless}}' 2>/dev/null)" = true ] \
        || die "podman is not in rootless mode. Run as a normal user, and make sure this user is listed in /etc/subuid and /etc/subgid."
      RT_ROOTLESS=1
      ;;
    docker)
      if docker --version 2>/dev/null | grep -qi podman; then
        die "this docker command is podman's compatibility shim (podman-docker). Use --runtime podman."
      fi
      docker info >/dev/null 2>&1 \
        || die "cannot connect to docker: the daemon is not running, or the current user has no permission (join the docker group and log in again, or switch to rootless docker)."
      case "$(docker info --format '{{.SecurityOptions}}' 2>/dev/null)" in
        *rootless*) RT_ROOTLESS=1 ;;
        *) RT_ROOTLESS=0 ;;
      esac
      ;;
  esac
}

container_running() { [ "$("$RT" inspect -f '{{.State.Running}}' "$1" 2>/dev/null || true)" = true ]; }
container_exists() { "$RT" container inspect "$1" >/dev/null 2>&1; }
image_exists() { "$RT" image inspect "$1" >/dev/null 2>&1; }
container_ours() { [ "$("$RT" inspect -f "{{index .Config.Labels \"$LABEL_KEY\"}}" "$1" 2>/dev/null || true)" = 1 ]; }

check_sock_len() {
  local path=$1
  [ "${#path}" -le "$SOCK_PATH_MAX" ] || die "Unix socket path too long (${#path} > $SOCK_PATH_MAX bytes): $path; shorten PINSHUO_RUN_DIR"
}

# ---------- Wanxiang data ----------

# Is there a schema file in the data directory; a marker file means this script downloaded it.
data_ready() { [ -f "$WANXIANG_DIR/$SCHEMA.schema.yaml" ]; }
data_ours() { [ -f "$WANXIANG_DIR/$DATA_MARKER" ]; }
data_marker_version() { sed -n 's/^version=//p' "$WANXIANG_DIR/$DATA_MARKER" 2>/dev/null | head -n 1; }

unzip_to() { # unzip_to <zip> <directory>
  if command -v unzip >/dev/null 2>&1; then unzip -q -o "$1" -d "$2"
  elif command -v bsdtar >/dev/null 2>&1; then bsdtar -xf "$1" -C "$2"
  elif command -v python3 >/dev/null 2>&1; then python3 -c 'import sys, zipfile; zipfile.ZipFile(sys.argv[1]).extractall(sys.argv[2])' "$1" "$2"
  else return 1
  fi
}

cmd_data() {
  need_linux
  local refresh=0
  [ "${1:-}" = refresh ] && refresh=1
  if data_ready && [ "$refresh" = 0 ]; then
    say "Wanxiang data is already in $WANXIANG_DIR ($SCHEMA.schema.yaml), not downloading."
    return 0
  fi
  [ "$OPT_NO_DATA" = 1 ] && { say "--no-data given, not downloading Wanxiang data."; return 0; }
  [ "$SCHEMA" = wanxiang ] || die "the schema is $SCHEMA: the script only downloads Wanxiang (wanxiang) data. Put $SCHEMA.schema.yaml and the other data files into $WANXIANG_DIR, or point --wanxiang-dir somewhere else."
  if data_ready && ! data_ours; then
    die "the Wanxiang data in $WANXIANG_DIR was not downloaded by this script (no $DATA_MARKER), so it is not overwritten. To use it, drop --refresh-data; to switch to the script's version, delete it first or point --wanxiang-dir somewhere else."
  fi
  if ! data_ready && [ -d "$WANXIANG_DIR" ] && [ -n "$(ls -A "$WANXIANG_DIR" 2>/dev/null)" ] && ! data_ours; then
    die "$WANXIANG_DIR is not empty and has no $SCHEMA.schema.yaml, so the script will not put data in it. Empty it, or point --wanxiang-dir somewhere else."
  fi
  step "Downloading Wanxiang data (rime_wanxiang $WANXIANG_VERSION, about 400 MB)"
  command -v curl >/dev/null 2>&1 || die "curl is required: sudo dnf install curl (Debian/Ubuntu: sudo apt install curl ca-certificates)"
  command -v sha256sum >/dev/null 2>&1 || die "sha256sum (coreutils) is required"
  if ! command -v unzip >/dev/null 2>&1 && ! command -v bsdtar >/dev/null 2>&1 && ! command -v python3 >/dev/null 2>&1; then
    die "unzip (or bsdtar or python3) is required to extract: sudo dnf install unzip (Debian/Ubuntu: sudo apt install unzip)"
  fi
  if [ "$DRY_RUN" = 1 ]; then
    say "[dry-run] curl $WANXIANG_ZIP_URL"
    say "[dry-run] curl $WANXIANG_GRAM_URL"
    say "[dry-run] sha256sum -c both files; extract to $WANXIANG_DIR, write $DATA_MARKER and the notice file"
    return 0
  fi
  local tmp progress=(--progress-bar)
  [ "$QUIET" = 1 ] && progress=(--silent --show-error)
  tmp=$(mktemp -d "${TMPDIR:-/tmp}/pinshuo-data.XXXXXX")
  # shellcheck disable=SC2064
  trap "rm -rf '$tmp'" EXIT
  curl -fL --retry 5 --retry-delay 3 "${progress[@]}" -o "$tmp/wanxiang.zip" "$WANXIANG_ZIP_URL" \
    || die "download failed: $WANXIANG_ZIP_URL (no network, or the upstream release moved). You can also prepare the data yourself and point --wanxiang-dir at it."
  echo "$WANXIANG_ZIP_SHA256  $tmp/wanxiang.zip" | sha256sum -c --status - \
    || die "SHA-256 mismatch for the schema package (expected $WANXIANG_ZIP_SHA256), not using it. Upstream may have re-uploaded the release: use a newer script, or prepare the data yourself with --wanxiang-dir."
  curl -fL --retry 5 --retry-delay 3 "${progress[@]}" -o "$tmp/wanxiang.gram" "$WANXIANG_GRAM_URL" \
    || die "download failed: $WANXIANG_GRAM_URL"
  echo "$WANXIANG_GRAM_SHA256  $tmp/wanxiang.gram" | sha256sum -c --status - \
    || die "SHA-256 mismatch for the grammar model (expected $WANXIANG_GRAM_SHA256), not using it. The upstream LTS release is a rolling release and may have been re-uploaded: use a newer script, or set PINSHUO_WANXIANG_GRAM_SHA256 to the new value (after checking the digest on the upstream release page yourself), or prepare the data yourself with --wanxiang-dir."
  mkdir -p "$tmp/data" "$WANXIANG_DIR"
  unzip_to "$tmp/wanxiang.zip" "$tmp/data" || die "failed to extract the schema package"
  [ -f "$tmp/data/wanxiang.schema.yaml" ] || die "the schema package has no wanxiang.schema.yaml; did the upstream directory layout change?"
  rm -f "$tmp"/data/custom/*.jpg
  mv -f "$tmp/wanxiang.gram" "$tmp/data/wanxiang-lts-zh-hans.gram"
  # When replacing with a new version, the old build output must be discarded; librime will redeploy. The user lexicon (*.userdb) is kept.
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
    act "$RT" pull "$img" || die "failed to pull $img: no network, the version does not exist, or this package is not public yet. You can run deploy/pinshuo-install.sh build in the repo and then use --local for the local images."
  done
}

have_images() {
  image_exists "$BACKEND_IMAGE" && image_exists "$GATEWAY_IMAGE"
}

cmd_build() {
  need_runtime
  if [ -z "$SELF" ] || [ ! -f "$SELF" ]; then die "build must run from deploy/pinshuo-install.sh in the repo."; fi
  local repo
  repo=$(cd -- "$(dirname -- "$SELF")/.." && pwd)
  if [ ! -f "$repo/gateway/Containerfile" ] || [ ! -f "$repo/backends/wanxiang/Containerfile" ]; then
    die "$repo is not the root of the Pinshuo repo."
  fi
  step "Building images"
  act "$RT" build -f "$repo/backends/wanxiang/Containerfile" -t "$BACKEND_IMAGE_NAME:local" "$repo"
  act "$RT" build -f "$repo/gateway/Containerfile" -t "$GATEWAY_IMAGE_NAME:local" "$repo"
  say "Build complete. Start with the local images: pinshuo-install.sh up --local"
}

# ---------- containers ----------

NO_WAIT=0

stop_and_remove() {
  local c
  for c in "$GATEWAY_CONTAINER" "$BACKEND_CONTAINER"; do
    if container_exists "$c"; then
      container_ours "$c" || die "container $c was not started by this script (no label $LABEL_KEY). If deploy/pinshuo.sh started it, first run bash deploy/pinshuo.sh down in the repo."
      act "$RT" stop -t 10 "$c" >/dev/null 2>&1 || true
      act_q "$RT" rm -f "$c"
    fi
  done
}

# Anything outside the containers is not managed by this script: if a same-named container carries someone else's label (or none), error out before up and leave it alone.
refuse_foreign_containers() {
  local c
  for c in "$GATEWAY_CONTAINER" "$BACKEND_CONTAINER"; do
    if container_exists "$c" && ! container_ours "$c"; then
      die "container $c already exists but was not started by this script (no label $LABEL_KEY). If deploy/pinshuo.sh started it, first run bash deploy/pinshuo.sh down in the repo; the two scripts manage the same set of services and cannot run at the same time."
    fi
  done
}

cmd_down() {
  need_runtime
  step "Stopping containers"
  stop_and_remove
  # A container that stops normally removes its socket; if it was killed, the socket is left behind and would make the next start fail.
  act rm -f "$RUN_DIR/gateway.sock" "$RUN_DIR/wanxiang.sock"
  say "Stopped. Wanxiang data and user lexicon are kept in $WANXIANG_DIR."
}

# The containers have no shell and no command-line client: use the health check program in the image. Gateway is only checked for a connectable socket (it speaks the client protocol); the backend is asked with GetHealth.
gateway_ok() { "$RT" exec "$GATEWAY_CONTAINER" "$HEALTH_BIN" --connect-only "$GATEWAY_SOCKET_IN_CONTAINER" 2>&1; }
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
    if gateway_ok >/dev/null && backend_ok >/dev/null; then
      say "Ready (took ${waited} seconds). Gateway scans the backends every 5 seconds, so Wanxiang will be added to the pinyin list within a few seconds."
      return 0
    fi
    sleep 2
    waited=$((waited + 2))
  done
  warn "waited ${WAIT_SECONDS} seconds, still not ready. See the logs: pinshuo-install logs wanxiang"
  # On timeout, print the backend's recent logs: the reason for a backend failure (for example a data directory that is not writable) is only written to its stderr.
  warn "recent backend logs:"
  "$RT" logs --tail 40 "$BACKEND_CONTAINER" >&2 2>&1 || true
  backend_ok >&2 || true
  return 1
}

# Generated Gateway config: auto-registers the backends in the socket directory (voice backends placed in the same directory later are registered without changing the config), and gives Wanxiang a longer timeout.
write_gateway_config() {
  [ "$GATEWAY_CONFIG" = "$GENERATED_GATEWAY_CONFIG" ] || return 0
  if [ "$DRY_RUN" = 1 ]; then say "[dry-run] write $GENERATED_GATEWAY_CONFIG"; return 0; fi
  mkdir -p "$CONFIG_DIR"
  cat >"$GENERATED_GATEWAY_CONFIG" <<'EOF'
# Generated by pinshuo-install; overwritten on every up. To use your own config, pass --gateway-config (see deploy/gateway.example.toml).
[gateway]
listen = "unix:/run/pinshuo/gateway.sock"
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
  chmod 0644 "$GENERATED_GATEWAY_CONFIG"
}

# podman health check: the image has no shell, so pinshuo-healthcheck is called in exec form; 3 consecutive failures restart the container (same as deploy/pinshuo.sh).
health_opts() { # health_opts <socket> <start period> [--connect-only]
  local check
  if [ "${3:-}" = --connect-only ]; then
    check="[\"CMD\",\"$HEALTH_BIN\",\"--connect-only\",\"$1\"]"
  else
    check="[\"CMD\",\"$HEALTH_BIN\",\"$1\"]"
  fi
  HEALTH_OPTS=(--health-cmd "$check" --health-interval 30s --health-timeout 5s --health-retries 3
    --health-start-period "$2" --health-on-failure restart)
}

cmd_up() {
  need_runtime
  step "Starting Gateway and the Wanxiang backend"
  refuse_foreign_containers
  if container_running "$GATEWAY_CONTAINER" && container_running "$BACKEND_CONTAINER"; then
    say "Both containers are already running."
    return 0
  fi
  if ! have_images; then
    if [ "$LOCAL" = 1 ]; then
      die "$GATEWAY_IMAGE_NAME:local and $BACKEND_IMAGE_NAME:local are not on this machine. First run: pinshuo-install.sh build"
    fi
    cmd_pull
  fi
  data_ready || [ "$OPT_NO_DATA" = 1 ] || [ "$DRY_RUN" = 1 ] || die "$WANXIANG_DIR has no $SCHEMA.schema.yaml; the backend cannot start. First run pinshuo-install.sh data (downloads the Wanxiang data), or use --wanxiang-dir to point at prepared data."
  check_sock_len "$RUN_DIR/gateway.sock"
  stop_and_remove
  act mkdir -p -m 0700 "$RUN_DIR"
  act mkdir -p "$WANXIANG_DIR"
  # Delete the socket left over from the last run before starting: a crash or kill does not remove it, and leaving it makes the next start fail.
  act rm -f "$RUN_DIR/gateway.sock" "$RUN_DIR/wanxiang.sock"
  write_gateway_config

  # The two runtimes differ only here:
  # - podman (rootless) uses keep-id to map your user to uid 1000 in the container, so the ownership of the socket and data directories matches.
  # - docker has no keep-id: when the daemon runs as root, the container runs directly as your uid:gid; in rootless docker the container's root is you, so 0:0 is used.
  # The image has no shell and its entrypoint is the binary itself: the entrypoint is not overridden, and arguments follow the image name directly.
  local common=(--detach --restart on-failure --security-opt label=disable --stop-signal SIGINT --label "$LABEL_KEY=1" -v "$RUN_DIR:/run/pinshuo")
  case "$RT" in
    podman) common+=(--userns 'keep-id:uid=1000,gid=1000' --log-driver k8s-file --log-opt max-size=10mb) ;;
    docker)
      common+=(--log-driver json-file --log-opt max-size=10m --log-opt max-file=1)
      if [ "$RT_ROOTLESS" = 1 ]; then common+=(--user 0:0); else common+=(--user "$(id -u):$(id -g)"); fi
      ;;
  esac

  local backend=("${common[@]}" --name "$BACKEND_CONTAINER" --init --memory "$BACKEND_MEMORY" --memory-swap "$BACKEND_MEMORY"
    -e "PINSHUO_WANXIANG_AUTO_PHRASE=${PINSHUO_WANXIANG_AUTO_PHRASE:-false}"
    -v "$WANXIANG_DIR:/var/lib/pinshuo/wanxiang")
  local gateway=("${common[@]}" --name "$GATEWAY_CONTAINER" --memory "$GATEWAY_MEMORY" --memory-swap "$GATEWAY_MEMORY"
    -v "$GATEWAY_CONFIG:/etc/pinshuo/gateway.toml:ro")
  if [ "$RT" = podman ]; then
    health_opts "$BACKEND_SOCKET_IN_CONTAINER" 60s
    backend+=("${HEALTH_OPTS[@]}")
    health_opts "$GATEWAY_SOCKET_IN_CONTAINER" 20s --connect-only
    gateway+=("${HEALTH_OPTS[@]}")
  fi
  backend+=("$BACKEND_IMAGE" --listen "unix:$BACKEND_SOCKET_IN_CONTAINER" --engine-id wanxiang --schema "$SCHEMA"
    --user-data-dir /var/lib/pinshuo/wanxiang)
  gateway+=("$GATEWAY_IMAGE" --config /etc/pinshuo/gateway.toml)

  act_q "$RT" run "${backend[@]}"
  act_q "$RT" run "${gateway[@]}"
  [ "$DRY_RUN" = 1 ] || say "Containers started."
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
  local c ok=1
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
  printf 'socket directory   %s\n' "$RUN_DIR"
  printf 'Wanxiang data dir  %s\n' "$WANXIANG_DIR"
  local out
  if container_running "$GATEWAY_CONTAINER"; then
    out=$(gateway_ok) || ok=0
    printf 'gateway: %s\n' "$out"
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
  # The Wanxiang data was downloaded by this script and this version of the script wants a different version (or --refresh-data): replace it. Data you prepared yourself is not touched.
  if [ "$OPT_REFRESH_DATA" = 1 ] || { data_ours && [ "$(data_marker_version)" != "$WANXIANG_VERSION" ]; }; then
    cmd_data refresh
  fi
  cmd_pull
  step "Recreating containers with the new images"
  stop_and_remove
  cmd_up
  save_config
  say "The frontend is not updated here: on Fedora use sudo dnf upgrade 'pinshuo-*', on Debian/Ubuntu use sudo apt install --only-upgrade 'pinshuo-*'."
}

# ---------- frontend ----------

OPT_FRONTEND=""
OPT_WITH_VOICE=0
OPT_WITH_UI=0
OPT_NO_DATA=0
OPT_REFRESH_DATA=0

# shellcheck disable=SC1090
os_field() { ( . "${PINSHUO_OS_RELEASE:-/etc/os-release}" 2>/dev/null && eval "printf '%s' \"\${$1:-}\"" ); }

# Prints fedora, debian, arch or unsupported.
os_family() {
  local id like
  id=$(os_field ID); like=$(os_field ID_LIKE)
  case " $id $like " in
    *" fedora "*) [ "$id" = fedora ] && { echo fedora; return; } ;;
  esac
  case " $id $like " in
    *" debian "*|*" ubuntu "*) echo debian; return ;;
  esac
  case " $id $like " in
    *" arch "*) echo arch; return ;;
  esac
  echo unsupported
}

choose_frontend() {
  case "$OPT_FRONTEND" in
    fcitx5|ibus|none) echo "$OPT_FRONTEND"; return ;;
    "") ;;
    *) die "--frontend must be fcitx5, ibus or none, got: $OPT_FRONTEND" ;;
  esac
  local hint="${GTK_IM_MODULE:-}${QT_IM_MODULE:-}${XMODIFIERS:-}"
  if command -v fcitx5 >/dev/null 2>&1 && ! { [[ "$hint" == *ibus* ]] && command -v ibus-daemon >/dev/null 2>&1; }; then
    echo fcitx5
  elif command -v ibus-daemon >/dev/null 2>&1; then
    echo ibus
  else
    echo none
  fi
}

# Packages to install: the pinyin package (common is pulled in as a dependency), plus the optional voice package and UI helper.
frontend_packages() { # frontend_packages <frontend>
  PACKAGES=("pinshuo-$1-pinyin")
  [ "$OPT_WITH_VOICE" = 1 ] && PACKAGES+=("pinshuo-$1-voice")
  [ "$OPT_WITH_UI" = 1 ] && PACKAGES+=(pinshuo-ui)
  return 0
}

systemd_user_ok() { command -v systemctl >/dev/null 2>&1 && systemctl --user show-environment >/dev/null 2>&1; }

# The frontend does not fall back to a default address: without PINSHUO_GATEWAY_ADDR the plugin and engine refuse to load. Write it to environment.d (effective at the next login),
# and also set it in the current systemd user environment (so fcitx5 and IBus started later by systemd or DBus activation can read it).
setup_gateway_env() {
  local addr="unix:$RUN_DIR/gateway.sock"
  step "Setting PINSHUO_GATEWAY_ADDR"
  check_sock_len "$RUN_DIR/gateway.sock"
  if [ "$DRY_RUN" = 1 ]; then
    say "[dry-run] write $ENV_FILE: PINSHUO_GATEWAY_ADDR=$addr"
    say "[dry-run] systemctl --user set-environment PINSHUO_GATEWAY_ADDR=$addr"
    return 0
  fi
  mkdir -p "$(dirname "$ENV_FILE")"
  {
    echo "# Written by pinshuo-install: the address the frontend (the Pinshuo plugin for fcitx5 and IBus) uses to connect to Gateway. Takes effect at the next login."
    echo "PINSHUO_GATEWAY_ADDR=$addr"
  } >"$ENV_FILE"
  say "Wrote $ENV_FILE (takes effect at the next login)."
  if systemd_user_ok; then
    systemctl --user set-environment "PINSHUO_GATEWAY_ADDR=$addr" && say "Also set in the current systemd user environment."
  fi
}

install_frontend() {
  local fe family arch
  fe=$(choose_frontend)
  if [ "$fe" = none ]; then
    if [ "$OPT_FRONTEND" = none ]; then
      say "--frontend none given, not installing the frontend."
    else
      say "No frontend selected (neither fcitx5 nor IBus found on this machine). Only the backend was installed."
      say "To install a frontend: install fcitx5 (or IBus) first, then run pinshuo-install frontend --frontend fcitx5."
    fi
    return 0
  fi
  family=$(os_family)
  arch=$(uname -m)
  frontend_packages "$fe"
  step "Installing frontend ${PACKAGES[*]} ($family)"
  case "$arch" in x86_64|amd64) ;; *) warn "frontend packages are only built for x86_64. The current arch is $arch; skipping the frontend."; return 0 ;; esac
  case "$family" in
    fedora)
      priv dnf -y copr enable "$COPR_PROJECT"
      priv dnf -y install "${PACKAGES[@]}"
      ;;
    debian)
      command -v curl >/dev/null 2>&1 || die "curl is needed to fetch the APT source signing key: sudo apt install curl ca-certificates"
      local tmp
      tmp=$(mktemp -d)
      if [ "$DRY_RUN" = 1 ]; then
        say "[dry-run] curl -fsSL $APT_URL/pinshuo-archive-keyring.gpg"
      else
        curl -fsSL "$APT_URL/pinshuo-archive-keyring.gpg" -o "$tmp/keyring.gpg"
      fi
      printf 'deb [signed-by=%s] %s stable main\n' "$APT_KEYRING" "$APT_URL" >"$tmp/pinshuo.list"
      priv install -m 0644 "$tmp/keyring.gpg" "$APT_KEYRING"
      priv install -m 0644 "$tmp/pinshuo.list" "$APT_LIST"
      priv apt-get update
      priv apt-get install -y "${PACKAGES[@]}"
      rm -rf "$tmp"
      ;;
    arch)
      warn "Arch/Manjaro packages are in the AUR (pinshuo-$fe$([ "$OPT_WITH_UI" = 1 ] && echo ', pinshuo-ui')). This script does not call an AUR helper, so the frontend is skipped. The backend is installed: use an AUR helper, e.g. yay -S pinshuo-$fe."
      return 0
      ;;
    *)
      warn "unrecognized distribution ($(os_field ID)); skipping the frontend. The backend is installed. Supported: Fedora 44+, Debian 13+, Ubuntu 25.04+."
      return 0
      ;;
  esac
  FRONTEND_INSTALLED=$fe
}

FRONTEND_INSTALLED=""

frontend_next_steps() {
  case "$1" in
    fcitx5) cat <<'EOF'
Next steps (frontend):
  1. Log out and back in: this makes fcitx5 reload the plugin and read PINSHUO_GATEWAY_ADDR (on KDE Wayland do not kill fcitx5 directly, input would be lost)
  2. In the fcitx5 settings, add "Pinshuo" (拼说) to the input method list; switch to it and type nihao in any text box; 你好 should appear
  3. No candidates: pinshuo-install doctor; to start the backend automatically after a reboot: pinshuo-install autostart on
EOF
      ;;
    ibus) cat <<'EOF'
Next steps (frontend):
  1. Log out and back in (or run ibus restart in an environment that can read PINSHUO_GATEWAY_ADDR)
  2. In the system input source settings, add "Pinshuo" (拼说); switch to it and type nihao in any text box; 你好 should appear
  3. No candidates: pinshuo-install doctor; to start the backend automatically after a reboot: pinshuo-install autostart on
EOF
      ;;
  esac
}

# ---------- the script itself, autostart ----------

install_self() {
  step "Installing the pinshuo-install command"
  if [ "$DRY_RUN" = 1 ]; then say "[dry-run] install the script to $BIN"; return 0; fi
  mkdir -p "$BIN_DIR"
  if [ -n "$SELF" ] && [ -f "$SELF" ]; then
    [ "$(readlink -f "$SELF")" = "$(readlink -f "$BIN" 2>/dev/null || true)" ] || install -m 0755 "$SELF" "$BIN"
  else
    # Run through curl | bash there is no script file, so fetch a copy from the release (same version).
    local url="$REPO_URL/releases/latest/download/pinshuo-install.sh"
    [ "$DEFAULT_VERSION" = latest ] || url="$REPO_URL/releases/download/v$DEFAULT_VERSION/pinshuo-install.sh"
    if curl -fsSL "$url" -o "$BIN.tmp"; then
      chmod 0755 "$BIN.tmp" && mv -f "$BIN.tmp" "$BIN"
    else
      rm -f "$BIN.tmp"
      warn "could not download the script ($url), so the pinshuo-install command was not installed. Download it again and run bash pinshuo-install.sh install."
      return 0
    fi
  fi
  say "Installed to $BIN"
  case ":$PATH:" in *":$BIN_DIR:"*) ;; *) say "Note: $BIN_DIR is not in PATH; use the full path when needed, or add it to PATH." ;; esac
}

installed_command() {
  if [ -x "$BIN" ]; then echo "$BIN"
  elif [ -n "$SELF" ] && [ -f "$SELF" ]; then readlink -f "$SELF"
  else return 1
  fi
}

cmd_autostart() {
  local action="${1:-status}"
  need_linux
  case "$action" in
    on)
      local cmd
      cmd=$(installed_command) || die "the installed pinshuo-install command was not found. Run install first."
      systemd_user_ok || die "this machine has no usable systemd user session, so autostart cannot be enabled."
      if [ "$DRY_RUN" = 1 ]; then say "[dry-run] write $UNIT_FILE and systemctl --user enable"; return 0; fi
      mkdir -p "$UNIT_DIR"
      cat >"$UNIT_FILE" <<EOF
[Unit]
Description=Pinshuo: Gateway and Wanxiang backend (podman or docker containers)
Documentation=$REPO_URL

[Service]
Type=oneshot
RemainAfterExit=yes
ExecStart=$cmd up --quiet
ExecStop=$cmd down --quiet
TimeoutStartSec=600

[Install]
WantedBy=default.target
EOF
      systemctl --user daemon-reload
      systemctl --user enable "$UNIT_NAME"
      say "Enabled: starts at login. To turn it off, use pinshuo-install autostart off."
      ;;
    off)
      if [ -f "$UNIT_FILE" ]; then
        if [ "$DRY_RUN" = 1 ]; then say "[dry-run] systemctl --user disable $UNIT_NAME and delete $UNIT_FILE"; return 0; fi
        systemctl --user disable "$UNIT_NAME" >/dev/null 2>&1 || true
        rm -f "$UNIT_FILE"
        systemctl --user daemon-reload 2>/dev/null || true
      fi
      say "Autostart disabled."
      ;;
    status)
      if [ -f "$UNIT_FILE" ]; then
        say "Autostart: configured ($UNIT_FILE), $(systemctl --user is-enabled "$UNIT_NAME" 2>/dev/null || echo "not enabled")"
      else
        say "Autostart: off (pinshuo-install autostart on)"
      fi
      ;;
    *) die "autostart takes on, off or status" ;;
  esac
}

# ---------- install / uninstall / doctor / version ----------

OPT_AUTOSTART=0
OPT_PURGE=0
OPT_SAVE=0

cmd_install() {
  need_runtime
  [ "$DRY_RUN" = 1 ] && say "(--dry-run: the commands below are only printed, not run)"
  step "Environment"
  say "$RT: $("$RT" --version)$([ "$RT_ROOTLESS" = 1 ] && echo ',rootless'); image version: $([ "$LOCAL" = 1 ] && echo 'local build' || echo "$VERSION")"
  install_self
  cmd_data
  cmd_up
  save_config
  setup_gateway_env
  install_frontend
  [ "$OPT_AUTOSTART" = 1 ] && cmd_autostart on
  step "Done"
  [ "$DRY_RUN" = 1 ] || say "Gateway and Wanxiang backend: $(container_running "$GATEWAY_CONTAINER" && container_running "$BACKEND_CONTAINER" && echo running || echo 'not running')"
  [ -n "$FRONTEND_INSTALLED" ] && frontend_next_steps "$FRONTEND_INSTALLED"
  say "Common commands: pinshuo-install status | doctor | logs wanxiang -f | down | update | autostart on"
  say "To use your own Wanxiang data: pinshuo-install restart --wanxiang-dir <dir> (add --save to remember it; up, update and autostart will then use it)"
  say "The speech recognition backends are not here; see the \"One-step install\" section of $REPO_URL/blob/main/deploy/README.md."
}

cmd_uninstall() {
  need_runtime
  step "Uninstalling"
  stop_and_remove
  act rm -f "$RUN_DIR/gateway.sock" "$RUN_DIR/wanxiang.sock"
  cmd_autostart off
  act rm -f "$BIN" "$ENV_FILE"
  act rm -rf "$CONFIG_DIR"
  if systemd_user_ok; then act systemctl --user unset-environment PINSHUO_GATEWAY_ADDR || true; fi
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
    say "Kept the Wanxiang data, the user lexicon in $WANXIANG_DIR, and the images. To delete them too: pinshuo-install uninstall --purge"
  fi
  case "$(os_family)" in
    fedora) say "Remove the frontend yourself: sudo dnf remove 'pinshuo-*'" ;;
    debian) say "Remove the frontend yourself: sudo apt remove 'pinshuo-*'" ;;
  esac
}

cmd_frontend() {
  need_linux
  [ "$DRY_RUN" = 1 ] && say "(--dry-run: the commands below are only printed, not run)"
  # The frontend is installed on this machine; whether Gateway runs or not does not matter, but the address the frontend needs has to be decided first.
  setup_gateway_env
  install_frontend
  [ -z "$FRONTEND_INSTALLED" ] || frontend_next_steps "$FRONTEND_INSTALLED"
  return 0
}

cmd_version() {
  say "Default script version: $DEFAULT_VERSION"
  say "Backend image: $BACKEND_IMAGE"
  say "Gateway image: $GATEWAY_IMAGE"
  say "Wanxiang data: rime_wanxiang $WANXIANG_VERSION($WANXIANG_DIR)"
}

DOCTOR_FAIL=0
check() { # check <name> <command...>: the command succeeding means pass
  local name="$1"; shift
  if "$@" >/dev/null 2>&1; then printf '  [ok] %s\n' "$name"; else printf '  [fail] %s\n' "$name"; DOCTOR_FAIL=1; return 1; fi
}
hint() { printf '         → %s\n' "$*"; }

pkg_installed() {
  { command -v rpm >/dev/null 2>&1 && rpm -q "$1" >/dev/null 2>&1; } \
    || { command -v dpkg >/dev/null 2>&1 && dpkg -s "$1" >/dev/null 2>&1; }
}

cmd_doctor() {
  need_linux
  echo "Environment"
  # detect_runtime exits when neither is installed; doctor must report that instead of exiting.
  if [ -n "$RUNTIME_SETTING" ] || command -v podman >/dev/null 2>&1 || command -v docker >/dev/null 2>&1; then detect_runtime; else RT=podman; fi
  check "container runtime installed ($RT)" command -v "$RT" || hint "$(runtime_install_hint); to use the other runtime, add --runtime podman or --runtime docker"
  if command -v "$RT" >/dev/null 2>&1; then
    case "$RT" in
      podman)
        check "podman is rootless" test "$(podman info --format '{{.Host.Security.Rootless}}' 2>/dev/null)" = true \
          || hint "run as a normal user, and make sure this user is listed in /etc/subuid and /etc/subgid"
        ;;
      docker)
        check "can connect to the docker daemon" docker info || hint "the daemon is not running, or the current user has no permission (join the docker group and log in again, or switch to rootless docker)"
        ;;
    esac
  fi
  check "not the root user" test "$(id -u)" != 0 || hint "run as a normal user"
  check "socket directory exists ($RUN_DIR)" test -d "$RUN_DIR" || hint "pinshuo-install up creates it; it disappears after a reboot and must be brought up again (autostart on does this automatically)"
  check "Wanxiang data present ($WANXIANG_DIR/$SCHEMA.schema.yaml)" test -f "$WANXIANG_DIR/$SCHEMA.schema.yaml" || hint "pinshuo-install data downloads the Wanxiang data, or use --wanxiang-dir to point at your own"

  echo "Containers"
  local c
  for c in "$BACKEND_CONTAINER" "$GATEWAY_CONTAINER"; do
    check "$c is running" container_running "$c" || hint "pinshuo-install up; if it is already up, see the logs: pinshuo-install logs"
  done
  check "gateway.sock exists" test -S "$RUN_DIR/gateway.sock" || hint "Gateway is not up, or the socket directory is not the default (PINSHUO_RUN_DIR)"
  if container_running "$GATEWAY_CONTAINER"; then
    check "Gateway is reachable" gateway_ok || hint "pinshuo-install logs gateway"
  fi
  if container_running "$BACKEND_CONTAINER"; then
    check "Wanxiang backend is healthy" backend_ok || {
      hint "if it just started, the first run deploys the Wanxiang scheme: wait a minute or two and try again"
      hint "still failing: pinshuo-install logs wanxiang"
    }
  fi

  echo "Frontend"
  local found=0 fe
  for fe in fcitx5 ibus; do
    if pkg_installed "pinshuo-$fe-pinyin"; then found=1; echo "  [ok] pinshuo-$fe-pinyin installed"; fi
  done
  if [ "$found" = 0 ]; then
    echo "  [fail] no frontend package found"
    hint "pinshuo-install frontend --frontend fcitx5 (or ibus)"
    DOCTOR_FAIL=1
  fi
  check "PINSHUO_GATEWAY_ADDR is written ($ENV_FILE)" grep -q "^PINSHUO_GATEWAY_ADDR=unix:$RUN_DIR/gateway.sock\$" "$ENV_FILE" \
    || hint "pinshuo-install frontend writes it; after writing, log out and back in: running fcitx5 and IBus cannot read the new environment"
  if [ -n "${PINSHUO_GATEWAY_ADDR:-}" ]; then
    echo "  PINSHUO_GATEWAY_ADDR in the current shell=$PINSHUO_GATEWAY_ADDR"
  fi

  echo "Other"
  cmd_autostart status | sed 's/^/  /'
  if [ "$DOCTOR_FAIL" = 0 ]; then echo "All good."; else echo "Problems found; see the hints above."; fi
  return "$DOCTOR_FAIL"
}

# ---------- arguments ----------

OPT_RUNTIME="" OPT_VERSION="" OPT_WANXIANG_DIR="" OPT_GATEWAY_CONFIG="" OPT_SCHEMA="" OPT_LOCAL=""
CMD="" ARGS=()

usage() {
  if [ -n "$SELF" ] && [ -f "$SELF" ]; then
    sed -n '2,/^set -euo/p' "$SELF" | sed '$d' | sed 's/^# \{0,1\}//'
  else
    echo "Usage: pinshuo-install.sh <install|frontend|data|up|down|restart|status|logs|doctor|update|build|autostart|uninstall|version> [options]"
    echo "Full documentation: $REPO_URL/blob/main/deploy/README.md"
  fi
}

parse_args() {
  while [ "$#" -gt 0 ]; do
    # Arguments after logs are passed unchanged to the container runtime's logs (for example -f, --tail 50).
    if [ "$CMD" = logs ]; then ARGS+=("$@"); break; fi
    case "$1" in
      -h|--help) usage; exit 0 ;;
      --runtime) [ "$#" -ge 2 ] || die "--runtime needs an argument"; OPT_RUNTIME="$2"; shift 2 ;;
      --runtime=*) OPT_RUNTIME="${1#*=}"; shift ;;
      --frontend) [ "$#" -ge 2 ] || die "--frontend needs an argument"; OPT_FRONTEND="$2"; shift 2 ;;
      --frontend=*) OPT_FRONTEND="${1#*=}"; shift ;;
      --with-voice) OPT_WITH_VOICE=1; shift ;;
      --with-ui) OPT_WITH_UI=1; shift ;;
      --version) [ "$#" -ge 2 ] || die "--version needs an argument"; OPT_VERSION="${2#v}"; shift 2 ;;
      --version=*) OPT_VERSION="${1#*=}"; OPT_VERSION="${OPT_VERSION#v}"; shift ;;
      --wanxiang-dir) [ "$#" -ge 2 ] || die "--wanxiang-dir needs an argument"; OPT_WANXIANG_DIR="$2"; shift 2 ;;
      --wanxiang-dir=*) OPT_WANXIANG_DIR="${1#*=}"; shift ;;
      --schema) [ "$#" -ge 2 ] || die "--schema needs an argument"; OPT_SCHEMA="$2"; shift 2 ;;
      --schema=*) OPT_SCHEMA="${1#*=}"; shift ;;
      --gateway-config) [ "$#" -ge 2 ] || die "--gateway-config needs an argument"; OPT_GATEWAY_CONFIG="$2"; shift 2 ;;
      --gateway-config=*) OPT_GATEWAY_CONFIG="${1#*=}"; shift ;;
      --no-data) OPT_NO_DATA=1; shift ;;
      --refresh-data) OPT_REFRESH_DATA=1; shift ;;
      --local) OPT_LOCAL=1; shift ;;
      --autostart) OPT_AUTOSTART=1; shift ;;
      --purge) OPT_PURGE=1; shift ;;
      --save) OPT_SAVE=1; shift ;;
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
  load_config
  resolve_settings
  case "$CMD" in
    install) cmd_install ;;
    frontend) cmd_frontend ;;
    data) if [ "$OPT_REFRESH_DATA" = 1 ]; then cmd_data refresh; else cmd_data; fi ;;
    up) cmd_up ;;
    down) cmd_down ;;
    restart) cmd_restart ;;
    status) cmd_status ;;
    logs) cmd_logs "${ARGS[@]+"${ARGS[@]}"}" ;;
    doctor) cmd_doctor ;;
    update) cmd_update ;;
    build) cmd_build ;;
    autostart) cmd_autostart "${ARGS[0]:-status}" ;;
    uninstall) cmd_uninstall ;;
    version) cmd_version ;;
    help) usage ;;
    *) die "unknown command: $CMD (see --help)" ;;
  esac
  case "$CMD" in up|restart) [ "$OPT_SAVE" = 1 ] && save_config ;; esac
  return 0
}

main "$@"
