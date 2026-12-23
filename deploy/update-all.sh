#!/usr/bin/env bash
#
# Updates everything Pinshuo on this machine to the latest version in one run, with a sound before and after.
#
# Usage: bash deploy/update-all.sh [--no-pull] [--no-sound] [-h|--help]
#
#   --no-pull    do not pull the sources, build and install what is in the working tree
#   --no-sound   play no sound (also: PINSHUO_UPDATE_SOUND=off)
#
# Steps (the first two decide whether anything is touched at all):
#   1. pull      git fetch and fast-forward merge in this repository and in pinshuo-ime-adapters (if present)
#   2. images    podman build of the Gateway, the open backends, the speech engines, the collector and the records center
#                (the running containers are not touched yet; if a build fails, the script stops here)
#   3. cli       cargo build --release -p pinshuo-cli, installed to ~/.local/bin/pinshuo#   4. containers  restart pinshuo-stack.service (deploy/pinshuo.sh down + up with the same environment as at login);
#                  without that unit it runs deploy/pinshuo.sh down and up directly
#   5. frontend  frontends/fcitx5/scripts/pinshuo-fcitx5.sh install (fcitx5 plugins; restarts fcitx5 only when the libraries changed)
#   6. helper    frontends/fcitx5/scripts/pinshuo-fcitx5.sh install-ui (pinshuo-ui; almost always replaces it and restarts the helper)
#   7. cleanup   remove the images this update replaced: those that had a localhost/pinshuo* tag before step 2 and have none now.
#                Only when step 4 succeeded; `podman rmi` without --force, so an image a container still uses is kept. Other untagged
#                images and the build cache are left alone. PINSHUO_UPDATE_PRUNE=off keeps the replaced images.
#
# Steps 3 to 7 keep going after a failure and the summary at the end lists what failed (exit code 1).
#
# Commercial backends: sogou, wetype, baidu and qqpinyin (Wine) are built and recreated from the compose definitions in pinshuo-ime-adapters
#   (deploy/commercial.sh build|up; step 2 builds them, so a failed build stops before anything is touched, and step 4b recreates the
#   containers; their Wine prefixes are host directories and stay as they are). PINSHUO_UPDATE_COMMERCIAL=off skips both.
# `down` does not stop the commercial containers, and the Gateway finds them again by itself.
#
# Sounds: the start sound plays before step 1, the end sound after the last step (a different one if something failed).
#   PINSHUO_UPDATE_SOUND=off          no sound
#   PINSHUO_UPDATE_SOUND_START=FILE   start sound (default: freedesktop window-attention)
#   PINSHUO_UPDATE_SOUND_DONE=FILE    end sound, success (default: freedesktop complete)
#   PINSHUO_UPDATE_SOUND_FAIL=FILE    end sound, failure (default: freedesktop dialog-error)
# A sound that cannot be played never fails the update.
#
# Interruption: fcitx5 is restarted and the Gateway is down for a short time, so typing and speech stop for a moment. Run it when you are not typing.
# The script builds what is in the working tree, including uncommitted changes (it warns when the tree is dirty).
# Log: $XDG_STATE_HOME/pinshuo/update-all-<time>.log (the latest 10 are kept).

set -euo pipefail

SCRIPT_DIR=$(cd -- "$(dirname -- "${BASH_SOURCE[0]}")" && pwd)
ROOT=$(cd -- "$SCRIPT_DIR/.." && pwd)
ADAPTERS_ROOT=${PINSHUO_ADAPTERS_DIR:-$ROOT/../pinshuo-ime-adapters}

STATE_HOME=${XDG_STATE_HOME:-$HOME/.local/state}
STATE_DIR=$STATE_HOME/pinshuo
RUNTIME_DIR=${XDG_RUNTIME_DIR:-/run/user/$(id -u)}
BIN_DIR=${PINSHUO_BIN_DIR:-$HOME/.local/bin}
STACK_UNIT=pinshuo-stack.service
SOUND_DIR=/usr/share/sounds/freedesktop/stereo
KEEP_LOGS=10

# rustup puts cargo in ~/.cargo/bin, which a non-login shell (an agent, a timer) may not have on PATH.
case ":$PATH:" in *":$HOME/.cargo/bin:"*) ;; *) PATH=$PATH:$HOME/.cargo/bin ;; esac

DO_PULL=1
SOUND=${PINSHUO_UPDATE_SOUND:-on}

FAILED=()
STARTED_WORK=0

say() { printf '%s\n' "$*"; }
step() { printf '\n==> %s\n' "$*"; }
warn() { printf 'warning: %s\n' "$*" >&2; }
die_usage() { printf 'update-all: %s\n' "$*" >&2; exit 2; }

usage() { sed -n '3,/^# Log:/p' "${BASH_SOURCE[0]}" | sed 's/^# \{0,1\}//'; }

while [ "$#" -gt 0 ]; do
  case "$1" in
    --no-pull) DO_PULL=0 ;;
    --no-sound) SOUND=off ;;
    -h|--help) usage; exit 0 ;;
    *) die_usage "unknown argument: $1 (try --help)" ;;
  esac
  shift
done

# ---- sound ---------------------------------------------------------------

# play_sound <file>: plays one sound and waits for it (at most 10 seconds). Always returns 0.
play_sound() {
  local file=$1
  [ "$SOUND" = off ] && return 0
  [ -r "$file" ] || { printf '\a' >&2; return 0; }
  if command -v paplay >/dev/null 2>&1; then
    timeout 10 paplay "$file" >/dev/null 2>&1 && return 0
  fi
  if command -v pw-play >/dev/null 2>&1; then
    timeout 10 pw-play "$file" >/dev/null 2>&1 && return 0
  fi
  printf '\a' >&2
  return 0
}

sound_start() { play_sound "${PINSHUO_UPDATE_SOUND_START:-$SOUND_DIR/window-attention.oga}" || true; }
sound_done() { play_sound "${PINSHUO_UPDATE_SOUND_DONE:-$SOUND_DIR/complete.oga}" || true; }
sound_fail() { play_sound "${PINSHUO_UPDATE_SOUND_FAIL:-$SOUND_DIR/dialog-error.oga}" || true; }

# ---- log and lock --------------------------------------------------------

mkdir -p "$STATE_DIR"
chmod 0700 "$STATE_DIR"
LOG=$STATE_DIR/update-all-$(date +%Y%m%d-%H%M%S).log
exec > >(tee -a "$LOG") 2>&1

# An update must not overlap another one: two builds and two restarts at the same time would break each other.
# The lock is a file descriptor (9): a step that starts a long-lived process (fcitx5, pinshuo-ui) closes it (`9>&-`), or the process keeps the lock for as long as it lives and the next update refuses to run.
exec 9>"$STATE_DIR/update-all.lock"
if ! flock -n 9; then
  die_usage "another update is already running (lock: $STATE_DIR/update-all.lock)"
fi

# The exit handler plays the end sound, whatever the reason for ending (a failed step, set -e, Ctrl-C).
finish() {
  local code=$?
  trap - EXIT
  if [ "${#FAILED[@]}" -gt 0 ]; then
    step "Failed steps: ${FAILED[*]}"
    code=1
  fi
  if [ "$STARTED_WORK" -eq 1 ]; then
    if [ "$code" -eq 0 ]; then
      say "Update finished. Log: $LOG"
      sound_done
    else
      say "Update did NOT finish cleanly (exit $code). Log: $LOG"
      sound_fail
    fi
  fi
  # Keep the latest logs only.
  # shellcheck disable=SC2012
  ls -1t "$STATE_DIR"/update-all-*.log 2>/dev/null | tail -n +"$((KEEP_LOGS + 1))" | xargs -r rm -f --
  exit "$code"
}
trap finish EXIT

# ---- steps ---------------------------------------------------------------

pull_repo() {
  local dir=$1 name branch
  name=$(basename "$dir")
  [ -d "$dir/.git" ] || [ -f "$dir/.git" ] || { warn "$name: not a git checkout, skipped"; return 0; }
  branch=$(git -C "$dir" branch --show-current)
  [ -n "$branch" ] || { warn "$name: detached HEAD, skipped"; return 0; }
  if [ -n "$(git -C "$dir" status --porcelain --untracked-files=no)" ]; then
    warn "$name: the working tree has uncommitted changes; they are built as they are"
  fi
  # fetch + merge --ff-only instead of pull: it never creates a merge commit, never rewrites local history, and (unlike a pull
  # with pull.rebase set) it also works with uncommitted changes, as long as they do not touch the files being updated.
  say "$name ($branch): fetch origin, fast-forward only"
  git -C "$dir" fetch origin "$branch" || return 1
  git -C "$dir" merge --ff-only FETCH_HEAD || return 1
}

step_pull() {
  pull_repo "$ROOT" || return 1
  if [ -d "$ADAPTERS_ROOT" ]; then
    pull_repo "$ADAPTERS_ROOT" || return 1
  else
    warn "pinshuo-ime-adapters not found at $ADAPTERS_ROOT; the commercial backend sources are not updated"
  fi
}

# Same speech engine list as the user service, so the build covers exactly what the stack starts.
asr_engines() {
  local line
  if [ -n "${PINSHUO_ASR_ENGINES:-}" ]; then
    printf '%s' "$PINSHUO_ASR_ENGINES"
    return
  fi
  line=$(systemctl --user show "$STACK_UNIT" -p Environment --value 2>/dev/null || true)
  # Environment entries with spaces are quoted: "PINSHUO_ASR_ENGINES=a b c".
  printf '%s' "$line" | sed -n 's/.*"PINSHUO_ASR_ENGINES=\([^"]*\)".*/\1/p;s/.*[ ^]PINSHUO_ASR_ENGINES=\([^ "]*\).*/\1/p' | head -n 1
}

step_images() {
  local engines
  engines=$(asr_engines)
  [ -z "$engines" ] || say "speech engines: $engines"
  # Every command needs its own `|| return 1`: run_step calls this function in an `||` context, where `set -e` is ignored
  # (also inside the subshell), so without it a failed build in the middle was lost and only the last command decided the result.
  (
    cd "$ROOT" || exit 1
    [ -z "$engines" ] || export PINSHUO_ASR_ENGINES=$engines
    bash deploy/pinshuo.sh build all || exit 1
    bash deploy/pinshuo.sh build collector || exit 1
    bash deploy/pinshuo.sh build records || exit 1
  ) || return 1
  commercial_script && { bash "$ADAPTERS_ROOT/deploy/commercial.sh" build || return 1; }
  return 0
}

# The compose-managed commercial backends (sogou, wetype, baidu, qqpinyin) of pinshuo-ime-adapters, when present and not switched off.
commercial_script() {
  [ "${PINSHUO_UPDATE_COMMERCIAL:-on}" != off ] && [ -f "$ADAPTERS_ROOT/deploy/commercial.sh" ]
}

step_commercial() {
  bash "$ADAPTERS_ROOT/deploy/commercial.sh" up || return 1
  bash "$ADAPTERS_ROOT/deploy/commercial.sh" status
}

step_cli() {
  local src=$ROOT/target/release/pinshuo dest=$BIN_DIR/pinshuo
  (cd "$ROOT" && cargo build --release --locked -p pinshuo-cli) || return 1
  [ -x "$src" ] || { warn "cargo did not produce $src"; return 1; }
  mkdir -p "$BIN_DIR"
  if [ -f "$dest" ] && cmp -s "$src" "$dest"; then
    say "pinshuo command line: unchanged"
    return 0
  fi
  # Write next to the target and rename: replaces a binary that is in use without "text file busy".
  install -m 0755 "$src" "$dest.new"
  mv -f -- "$dest.new" "$dest"
  say "pinshuo command line: installed to $dest"
}

step_containers() {
  if systemctl --user cat "$STACK_UNIT" >/dev/null 2>&1; then
    say "systemctl --user restart $STACK_UNIT"
    systemctl --user restart "$STACK_UNIT" || return 1
    systemctl --user is-active --quiet "$STACK_UNIT" || return 1
  else
    warn "$STACK_UNIT not found; running deploy/pinshuo.sh down and up directly"
    (
      cd "$ROOT" || exit 1
      bash deploy/pinshuo.sh down || exit 1
      bash deploy/pinshuo.sh up || exit 1
    ) || return 1
  fi
  (cd "$ROOT" && bash deploy/pinshuo.sh status) || return 1
}

# IDs of every image that carries a localhost/pinshuo* tag (the stack, the commercial backends, the test images).
pinshuo_image_ids() {
  podman images --no-trunc --filter 'reference=localhost/pinshuo*' --format '{{.ID}}' 2>/dev/null | sort -u
}

# Removes the images this update replaced (see step 7 in the header). Never fails the update: a removal that is refused is only counted.
step_cleanup() {
  local id tags removed=0 kept=0
  if [ "${PINSHUO_UPDATE_PRUNE:-on}" = off ]; then
    say "PINSHUO_UPDATE_PRUNE=off: replaced images are kept"
    return 0
  fi
  for id in $OLD_IMAGES; do
    tags=$(podman image inspect --format '{{len .RepoTags}}' "$id" 2>/dev/null) || continue
    [ "$tags" = 0 ] || continue
    if podman rmi "$id" >/dev/null 2>&1; then
      removed=$((removed + 1))
    else
      kept=$((kept + 1))
    fi
  done
  say "replaced images removed: $removed; refused (still in use): $kept"
  return 0
}

step_frontend() {
  bash "$ROOT/frontends/fcitx5/scripts/pinshuo-fcitx5.sh" install 9>&-
}

step_helper() {
  bash "$ROOT/frontends/fcitx5/scripts/pinshuo-fcitx5.sh" install-ui 9>&-
}

# run_step <name> <function>: records a failure and goes on.
run_step() {
  local name=$1 fn=$2
  step "$name"
  if ! "$fn"; then
    warn "step failed: $name"
    FAILED+=("$name")
    return 1
  fi
}

# ---- main ----------------------------------------------------------------

command -v podman >/dev/null 2>&1 || die_usage "podman not found"
command -v cargo >/dev/null 2>&1 || die_usage "cargo not found"
[ -n "$RUNTIME_DIR" ] || die_usage "XDG_RUNTIME_DIR is not set (run this from your desktop session)"

say "Pinshuo update started $(date '+%F %T'); log: $LOG"
STARTED_WORK=1
sound_start

# Pull and build first: until both succeed, nothing that is running is touched.
if [ "$DO_PULL" -eq 1 ]; then
  run_step "pull sources" step_pull || exit 1
fi
OLD_IMAGES=$(pinshuo_image_ids)
run_step "build container images" step_images || exit 1

run_step "install command line (pinshuo)" step_cli || true
run_step "restart containers" step_containers || true
if commercial_script; then
  run_step "recreate commercial backends (sogou, wetype, baidu, qqpinyin)" step_commercial || true
fi
run_step "install fcitx5 plugins" step_frontend || true
run_step "install UI helper (pinshuo-ui)" step_helper || true
# Only after the containers run on the new images: if the restart failed, the old images may still be needed.
case " ${FAILED[*]} " in
  *" restart containers "*) say "containers did not restart cleanly; replaced images are kept" ;;
  *) run_step "remove replaced images" step_cleanup || true ;;
esac
