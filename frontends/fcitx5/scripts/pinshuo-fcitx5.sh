#!/usr/bin/env bash
#
# Installs and restarts the Pinshuo fcitx5 plugins reliably on this machine (KDE Wayland + fcitx5).
#
# Usage: frontends/fcitx5/scripts/pinshuo-fcitx5.sh <subcommand> [options]
#
#   install [--force] [--no-restart]
#       Builds the three plugin libraries in a Fedora container, backs up and replaces the libraries in effect locally, checks dependencies, and finally restarts fcitx5.
#       --force       replace even if the libraries have not changed
#       --no-restart  install only, do not restart
#   restart
#       Restarts fcitx5 reliably: checks that the Gateway is up and the environment variable is set, starts it via DBus activation,
#       then has KWin relaunch fcitx5-wayland-launcher, and finally checks that the plugins load.
#   install-ui [--force] [--no-restart]
#       Builds the UI helper process pinshuo-ui (Rust + Qt) in a container, backs up and replaces the binary in effect locally,
#       writes PINSHUO_UI_BIN into the systemd user environment, restarts the helper process, and confirms the socket is held by this binary.
#   restart-ui
#       Restarts only the UI helper process (fcitx5 is untouched).
#   status
#       Read-only: shows processes, launcher, environment, installed libraries and binaries, and the voice key.
#   rollback [backup dir]
#       Switches the libraries back to the backup from before the last install (default: the latest bak-YYYYmmdd-HHMMSS), then restarts.
#   rollback-ui [backup file]
#       Switches pinshuo-ui back to the backup from before the last install-ui (default: the latest pinshuo-ui.bak-YYYYmmdd-HHMMSS), then restarts the helper process.
#
# Why this script exists (all of these were real pitfalls):
#   1. The libraries in effect locally are in ~/.local/share/pinshuo/fcitx5/ (Library= in the addon configuration is an absolute path),
#      so installing the RPM into /usr/lib64/fcitx5 does not make new code take effect.
#   2. Do not start fcitx5 by hand with `fcitx5 -d` or `fcitx5 -r`: a hand-started process has no PINSHUO_GATEWAY_ADDR, so the Pinshuo plugin fails to load,
#      and fcitx5 also removes Pinshuo from ~/.config/fcitx5/profile when it saves. For DBus activation to run as a systemd service, the environment must come from the systemd user environment.
#   3. Killing fcitx5 makes fcitx5-wayland-launcher exit, and KWin does not relaunch it by itself, so no text can be typed into Wayland applications.
#      Relaunching requires changing InputMethod in kwinrc and having KWin receive the configuration change notification (kwriteconfig6 --notify).
#   4. fcitx5 starts the UI helper process on demand (`pinshuo-ui --listen $XDG_RUNTIME_DIR/pinshuo-ui.sock`); by default it is found via PATH,
#      which finds the RPM version in /usr/bin; while an old process holds the socket, installing a new binary has no effect.
#
# Environment variables (all have defaults):
#   PINSHUO_FCITX5_DIR      local plugin directory, default $XDG_DATA_HOME/pinshuo/fcitx5
#   PINSHUO_RUN_DIR         Gateway socket directory, default $XDG_RUNTIME_DIR/pinshuo
#   PINSHUO_GATEWAY_ADDR    Gateway address, default unix:$PINSHUO_RUN_DIR/gateway.sock
#   PINSHUO_FCITX5_IMAGE    build image, default pinshuo-fcitx5-test
#   PINSHUO_FCITX5_CARGO_VOLUME  named volume for the cargo download cache, default pinshuo-fcitx5-cargo (building the Rust core downloads crates over the network; once cached, it works offline)
#   PINSHUO_UI_DIR          helper process directory, default $XDG_DATA_HOME/pinshuo/ui (the pinshuo-ui binary goes here)
#   PINSHUO_UI_IMAGE        helper process build image, default pinshuo-ui-probe
#   PINSHUO_UI_TARGET_VOLUME  named volume for the cargo target directory, default pinshuo-ui-target-rpm (shares the release cache with frontends/ui/tests/run-in-container.sh package)

set -euo pipefail

SCRIPT_DIR=$(cd -- "$(dirname -- "${BASH_SOURCE[0]}")" && pwd)
FRONTEND=$(cd -- "$SCRIPT_DIR/.." && pwd)
ROOT=$(cd -- "$FRONTEND/../.." && pwd)

DATA_HOME=${XDG_DATA_HOME:-$HOME/.local/share}
CONFIG_HOME=${XDG_CONFIG_HOME:-$HOME/.config}
STATE_HOME=${XDG_STATE_HOME:-$HOME/.local/state}
RUNTIME_DIR=${XDG_RUNTIME_DIR:-/run/user/$(id -u)}

LOCAL_DIR=${PINSHUO_FCITX5_DIR:-$DATA_HOME/pinshuo/fcitx5}
RUN_DIR=${PINSHUO_RUN_DIR:-$RUNTIME_DIR/pinshuo}
GATEWAY_ADDR=${PINSHUO_GATEWAY_ADDR:-unix:$RUN_DIR/gateway.sock}
IMAGE=${PINSHUO_FCITX5_IMAGE:-pinshuo-fcitx5-test}
ADDON_DIR=$DATA_HOME/fcitx5/addon
IM_DIR=$DATA_HOME/fcitx5/inputmethod
PROFILE=$CONFIG_HOME/fcitx5/profile
STATE_DIR=$STATE_HOME/pinshuo
LAUNCHER_DESKTOP=/usr/share/applications/fcitx5-wayland-launcher.desktop

UI_DIR=${PINSHUO_UI_DIR:-$DATA_HOME/pinshuo/ui}
UI_BIN=$UI_DIR/pinshuo-ui
UI_SOCK=$RUNTIME_DIR/pinshuo-ui.sock
UI_IMAGE=${PINSHUO_UI_IMAGE:-pinshuo-ui-probe}
UI_TARGET_VOLUME=${PINSHUO_UI_TARGET_VOLUME:-pinshuo-ui-target-rpm}
UI_KEEP_BACKUPS=3

# libpinshuo_fcitx5_core.so is the Rust core (decision 0020), shared by both plugins; the old libpinshuo_core.so (the C++ core) is no longer used, and leaving it in the directory is harmless.
LIBS=(libpinshuo_fcitx5_core.so libpinshuo.so libpinshuo-voice.so)
CARGO_VOLUME=${PINSHUO_FCITX5_CARGO_VOLUME:-pinshuo-fcitx5-cargo}
KEEP_BACKUPS=5

say() { printf '%s\n' "$*"; }
step() { printf '==> %s\n' "$*"; }
warn() { printf 'warning: %s\n' "$*" >&2; }
die() { printf 'error: %s\n' "$*" >&2; exit 1; }

need() { command -v "$1" >/dev/null 2>&1 || die "missing command $1"; }

sock_path() { # unix:/path → /path; other address types return empty
    case $GATEWAY_ADDR in unix:*) printf '%s' "${GATEWAY_ADDR#unix:}" ;; esac
}

fcitx5_pid() { pgrep -x fcitx5 | head -1 || true; }

launcher_ok() { # launcher is running and is a child of kwin_wayland
    local pid ppid
    for pid in $(pgrep -f '^/usr/libexec/fcitx5-wayland-launcher' || true); do
        ppid=$(ps -o ppid= -p "$pid" 2>/dev/null | tr -d ' ')
        [ -n "$ppid" ] && [ "$(ps -o comm= -p "$ppid" 2>/dev/null)" = kwin_wayland ] && return 0
    done
    return 1
}

is_wayland_kde() {
    [ "${XDG_SESSION_TYPE:-}" = wayland ] && pgrep -x kwin_wayland >/dev/null 2>&1 && [ -f "$LAUNCHER_DESKTOP" ]
}

# ---------------------------------------------------------------- restart

ensure_systemd_env() {
    # The environment of the DBus-activated fcitx5 service comes from the systemd user environment; if it is missing or wrong, fill it in (effective before the next login).
    local cur
    cur=$(systemctl --user show-environment 2>/dev/null | sed -n 's/^PINSHUO_GATEWAY_ADDR=//p')
    if [ "$cur" != "$GATEWAY_ADDR" ]; then
        step "write PINSHUO_GATEWAY_ADDR=$GATEWAY_ADDR into the systemd user environment (previous value: ${cur:-none})"
        systemctl --user set-environment "PINSHUO_GATEWAY_ADDR=$GATEWAY_ADDR"
    fi
}

stop_fcitx5() {
    local i
    [ -n "$(fcitx5_pid)" ] || return 0
    step "stop fcitx5"
    fcitx5-remote -e >/dev/null 2>&1 || true
    for i in $(seq 1 20); do
        [ -z "$(fcitx5_pid)" ] && return 0
        sleep 0.5
    done
    warn "fcitx5 did not exit within 10 seconds, forcing it to stop"
    pkill -x fcitx5 || true
    for i in $(seq 1 10); do
        [ -z "$(fcitx5_pid)" ] && return 0
        sleep 0.5
    done
    die "fcitx5 would not stop"
}

start_fcitx5() {
    local i pid
    step "start fcitx5 via DBus activation"
    for i in $(seq 1 20); do
        fcitx5-remote >/dev/null 2>&1 || true # querying the status triggers DBus activation
        pid=$(fcitx5_pid)
        [ -n "$pid" ] && break
        sleep 0.5
    done
    [ -n "${pid:-}" ] || die "fcitx5 did not start"
    # Environment check: it must carry the Gateway address, otherwise the plugin fails to load.
    if ! tr '\0' '\n' <"/proc/$pid/environ" | grep -qx "PINSHUO_GATEWAY_ADDR=$GATEWAY_ADDR"; then
        die "fcitx5 (pid $pid) has no PINSHUO_GATEWAY_ADDR=$GATEWAY_ADDR in its environment. It was not started from the systemd user environment; do not start fcitx5 by hand"
    fi
}

kwin_notify_signal() { # fallback: send KDE's configuration change notification directly
    python3 -I - <<'PY' 2>/dev/null || true
from gi.repository import Gio, GLib
bus = Gio.bus_get_sync(Gio.BusType.SESSION, None)
v = GLib.Variant('(a{saay})', ({'Wayland': [list(b'InputMethod')]},))
bus.emit_signal(None, '/kwinrc', 'org.kde.kconfig.notify', 'ConfigChanged', v)
bus.flush_sync(None)
PY
}

wait_launcher() { # wait_launcher <seconds>
    local i
    for i in $(seq 1 $(($1 * 2))); do
        launcher_ok && return 0
        sleep 0.5
    done
    return 1
}

ensure_launcher() {
    is_wayland_kde || { say "not a KDE Wayland session, skipping the launcher"; return 0; }
    if launcher_ok; then say "fcitx5-wayland-launcher is running"; return 0; fi
    step "fcitx5-wayland-launcher is not running; asking KWin to relaunch it"
    kwriteconfig6 --notify --file kwinrc --group Wayland --key InputMethod ""
    sleep 1
    kwriteconfig6 --notify --file kwinrc --group Wayland --key InputMethod "$LAUNCHER_DESKTOP"
    if wait_launcher 6; then return 0; fi
    warn "kwriteconfig6 --notify did not relaunch the launcher; sending the configuration change signal instead"
    kwriteconfig6 --file kwinrc --group Wayland --key InputMethod ""
    kwin_notify_signal
    sleep 1
    kwriteconfig6 --file kwinrc --group Wayland --key InputMethod "$LAUNCHER_DESKTOP"
    kwin_notify_signal
    wait_launcher 8 || die "KWin did not relaunch fcitx5-wayland-launcher. Log out and back in; until then no text can be typed into Wayland applications"
}

journal_of() { journalctl --user "_PID=$1" --no-pager 2>/dev/null || true; }

verify_plugins() {
    local pid=$1 i log
    step "check plugin loading"
    for i in $(seq 1 20); do
        log=$(journal_of "$pid")
        grep -q 'pinshuo-voice: loaded' <<<"$log" && break
        sleep 0.5
    done
    grep -q 'pinshuo-voice: loaded' <<<"$log" || die "the voice plugin did not load. Check the log: journalctl --user _PID=$pid"
    grep -o 'voiceKey=[A-Za-z_0-9]*' <<<"$log" | tail -1 | sed 's/^/voice key: /'
    if grep -q 'pinshuo: loaded' <<<"$log"; then
        grep -o 'gateway capabilities .*' <<<"$log" | tail -1 | sed 's/^/Gateway: /' || true
    else
        warn "the pinyin plugin did not load"
    fi
}

check_profile() {
    # fcitx5 removes Pinshuo from profile when its load fails: if it is missing after startup, restore it.
    [ -f "$STATE_DIR/profile.bak" ] || return 0
    if grep -q '^Name=pinshuo$' "$STATE_DIR/profile.bak" && ! grep -q '^Name=pinshuo$' "$PROFILE" 2>/dev/null; then
        warn "the Pinshuo entry in profile is gone; restoring the backup"
        cp -p "$STATE_DIR/profile.bak" "$PROFILE"
        fcitx5-remote -r >/dev/null 2>&1 || true
    fi
}

cmd_restart() {
    need fcitx5; need fcitx5-remote; need systemctl; need journalctl
    local s
    s=$(sock_path)
    if [ -n "$s" ] && [ ! -S "$s" ]; then
        die "Gateway socket does not exist: $s. Run bash deploy/pinshuo.sh up first (to only verify the connection, add --gateway-only)"
    fi
    ensure_systemd_env
    ensure_ui_env
    mkdir -p "$STATE_DIR"
    [ -f "$PROFILE" ] && cp -p "$PROFILE" "$STATE_DIR/profile.bak"
    stop_fcitx5
    start_fcitx5
    ensure_launcher
    local pid
    pid=$(fcitx5_pid)
    verify_plugins "$pid"
    check_profile
    say "done. fcitx5 pid $pid"
}

# ---------------------------------------------------------------- install

sha_of() { [ -f "$1" ] && sha256sum "$1" | cut -d' ' -f1 || printf 'none'; }

build_libs() { # build_libs <output dir>: builds in a container, DESTDIR-installs into <output dir>/stage
    local out=$1
    need podman
    step "build image $IMAGE (fast when cached)"
    timeout 900 podman build -q -t "$IMAGE" -f "$FRONTEND/Containerfile" "$FRONTEND" </dev/null >/dev/null
    step "build the plugins in the container (Release)"
    timeout 1800 podman run --rm --security-opt label=disable \
        -v "$ROOT:/src:ro" -v "$out:/out" -v "$CARGO_VOLUME:/cargo" -e CARGO_HOME=/cargo -w /src "$IMAGE" bash -c '
set -euo pipefail
cmake -S /src/frontends/fcitx5 -B /work/pkg -G Ninja -DCMAKE_BUILD_TYPE=Release -DCMAKE_INSTALL_PREFIX=/usr -DPINSHUO_BUILD_TESTS=OFF >/dev/null
cmake --build /work/pkg --parallel >/dev/null
DESTDIR=/out/stage cmake --install /work/pkg >/dev/null
' </dev/null
    local l
    for l in "${LIBS[@]}"; do
        [ -f "$out/stage/usr/lib64/fcitx5/$l" ] || die "build output has no $l"
    done
}

latest_backup() { ls -d "$LOCAL_DIR"/bak-2* 2>/dev/null | sort | tail -1 || true; }

prune_backups() {
    local old
    # shellcheck disable=SC2012
    for old in $(ls -d "$LOCAL_DIR"/bak-2* 2>/dev/null | sort | head -n -"$KEEP_BACKUPS"); do
        rm -rf "$old"
    done
}

libs_resolve() { # returns 0 if all dependencies resolve; missing libraries go into the MISSING array
    MISSING=()
    local l line
    for l in "${LIBS[@]}"; do
        while IFS= read -r line; do
            MISSING+=("$(awk '{print $1}' <<<"$line")")
        done < <(ldd "$LOCAL_DIR/$l" 2>/dev/null | grep 'not found' || true)
    done
    [ ${#MISSING[@]} -eq 0 ]
}

fix_missing_libs() { # fills in missing libraries from the system (the Rust core no longer depends on gRPC or protobuf; this step usually does nothing now)
    local m
    libs_resolve && return 0
    for m in $(printf '%s\n' "${MISSING[@]}" | sort -u); do
        if [ -f "/usr/lib64/$m" ]; then
            step "fill in library $m (from /usr/lib64)"
            cp -L "/usr/lib64/$m" "$LOCAL_DIR/$m.new" && chmod 755 "$LOCAL_DIR/$m.new" && mv -f "$LOCAL_DIR/$m.new" "$LOCAL_DIR/$m"
        fi
    done
    libs_resolve
}

write_confs() { # local addon configuration: written only if missing, or if Library= does not point at the local directory
    local stage=$1 name src dst want
    mkdir -p "$ADDON_DIR" "$IM_DIR"
    for name in pinshuo pinshuo-voice; do
        src=$stage/usr/share/fcitx5/addon/$name.conf
        dst=$ADDON_DIR/$name.conf
        [ -f "$src" ] || continue
        want=$LOCAL_DIR/lib$name
        if ! grep -qx "Library=$want" "$dst" 2>/dev/null; then
            step "write $dst (Library=$want)"
            [ -f "$dst" ] && cp -p "$dst" "$dst.bak"
            sed "s#^Library=.*#Library=$want#" "$src" >"$dst"
        fi
    done
    src=$stage/usr/share/fcitx5/inputmethod/pinshuo.conf
    if [ -f "$src" ] && [ ! -f "$IM_DIR/pinshuo.conf" ]; then
        step "write $IM_DIR/pinshuo.conf"
        cp "$src" "$IM_DIR/pinshuo.conf"
    fi
}

restore_from() { # restore_from <backup dir>
    local l
    for l in "${LIBS[@]}"; do
        [ -f "$1/$l" ] || die "backup has no $l: $1"
        cp -p "$1/$l" "$LOCAL_DIR/$l.new" && mv -f "$LOCAL_DIR/$l.new" "$LOCAL_DIR/$l"
    done
}

cmd_install() {
    local force=0 restart=1 arg
    for arg in "$@"; do
        case $arg in
        --force) force=1 ;;
        --no-restart) restart=0 ;;
        *) die "unknown option $arg" ;;
        esac
    done
    [ -d "$LOCAL_DIR" ] || mkdir -p "$LOCAL_DIR"
    local work
    work=$(mktemp -d "${TMPDIR:-/tmp}/pinshuo-fcitx5.XXXXXX")
    # shellcheck disable=SC2064
    trap "rm -rf '$work'" EXIT
    build_libs "$work"
    local stage=$work/stage l changed=0
    for l in "${LIBS[@]}"; do
        [ "$(sha_of "$stage/usr/lib64/fcitx5/$l")" = "$(sha_of "$LOCAL_DIR/$l")" ] || changed=1
    done
    if [ $changed -eq 0 ] && [ $force -eq 0 ]; then
        say "the local libraries are already up to date (use --force to replace them anyway)"
        write_confs "$stage"
        [ $restart -eq 1 ] && { say "no changes, not restarting. To restart, run restart"; }
        return 0
    fi
    local bak
    bak=$LOCAL_DIR/bak-$(date +%Y%m%d-%H%M%S)
    step "back up the current libraries to $bak"
    mkdir -p "$bak"
    for l in "${LIBS[@]}"; do [ -f "$LOCAL_DIR/$l" ] && cp -p "$LOCAL_DIR/$l" "$bak/$l"; done
    step "replace the libraries (write .new, then rename, so running processes are not disturbed)"
    for l in "${LIBS[@]}"; do
        cp "$stage/usr/lib64/fcitx5/$l" "$LOCAL_DIR/$l.new"
        chmod 755 "$LOCAL_DIR/$l.new"
        mv -f "$LOCAL_DIR/$l.new" "$LOCAL_DIR/$l"
    done
    if ! fix_missing_libs; then
        warn "missing dependency libraries: $(printf '%s ' "${MISSING[@]}"), rolling back"
        restore_from "$bak"
        die "install failed, rolled back. The missing libraries are listed above (the Rust core links gRPC statically, so usually only system libraries such as libstdc++ and libfcitx5 are missing)"
    fi
    write_confs "$stage"
    prune_backups
    say "libraries replaced. Backup: $bak"
    if [ $restart -eq 1 ]; then
        cmd_restart
    else
        say "not restarted. Run restart to make the new libraries take effect"
    fi
}

# ---------------------------------------------------------------- UI helper process (pinshuo-ui)

ensure_ui_env() {
    # When fcitx5 starts the helper process on demand it reads PINSHUO_UI_BIN (default pinshuo-ui; via PATH this finds the RPM version in /usr/bin).
    # Written into the systemd user environment, so the next DBus-activated start of fcitx5 uses this local binary.
    [ -x "$UI_BIN" ] || return 0
    local cur
    cur=$(systemctl --user show-environment 2>/dev/null | sed -n 's/^PINSHUO_UI_BIN=//p')
    if [ "$cur" != "$UI_BIN" ]; then
        step "write PINSHUO_UI_BIN=$UI_BIN into the systemd user environment (previous value: ${cur:-none})"
        systemctl --user set-environment "PINSHUO_UI_BIN=$UI_BIN"
    fi
}

ui_pids() { pgrep -f -- "pinshuo-ui --listen $UI_SOCK" || true; }

ui_exe_sha() { sha256sum "/proc/$1/exe" 2>/dev/null | cut -d' ' -f1; }

stop_ui() {
    local pid i
    [ -n "$(ui_pids)" ] || return 0
    step "stop the UI helper process"
    for pid in $(ui_pids); do kill "$pid" 2>/dev/null || true; done
    for i in $(seq 1 20); do
        [ -z "$(ui_pids)" ] && return 0
        sleep 0.5
    done
    warn "the helper process did not exit within 10 seconds; forcing it to stop"
    for pid in $(ui_pids); do kill -9 "$pid" 2>/dev/null || true; done
    sleep 1
}

start_ui() {
    # Same way fcitx5 starts it: detached from this process, inheriting Wayland and other variables from the systemd user environment.
    [ -x "$UI_BIN" ] || die "no $UI_BIN. Run install-ui first"
    local env_args=() v
    for v in WAYLAND_DISPLAY QT_WAYLAND_RECONNECT XDG_SESSION_TYPE; do
        env_args+=("$v=$(systemctl --user show-environment 2>/dev/null | sed -n "s/^$v=//p")")
    done
    # shellcheck disable=SC2046
    env "${env_args[@]}" setsid -f "$UI_BIN" --listen "$UI_SOCK" >/dev/null 2>&1 </dev/null
}

# Restarts and confirms the socket is held by this local binary: fcitx5's reconnect logic may start an RPM version from PATH first.
cmd_restart_ui() {
    [ -x "$UI_BIN" ] || die "no $UI_BIN. Run install-ui first"
    ensure_ui_env
    local want attempt i pid ok
    want=$(sha256sum "$UI_BIN" | cut -d' ' -f1)
    for attempt in 1 2 3; do
        stop_ui
        step "start $UI_BIN (attempt $attempt)"
        start_ui
        for i in $(seq 1 20); do
            [ -S "$UI_SOCK" ] && [ -n "$(ui_pids)" ] && break
            sleep 0.5
        done
        sleep 1 # give fcitx5's reconnect logic a chance to start another one
        ok=1
        for pid in $(ui_pids); do
            [ "$(ui_exe_sha "$pid")" = "$want" ] || ok=0
        done
        if [ "$ok" -eq 1 ] && [ -n "$(ui_pids)" ] && [ "$(ui_pids | wc -l)" -eq 1 ]; then
            say "UI helper process running: pid $(ui_pids), binary ${want:0:12}"
            return 0
        fi
        warn "socket is not held by $UI_BIN (or more than one was started); retrying"
    done
    die "UI helper process restart failed. See pgrep -af 'pinshuo-ui --listen'"
}

build_ui() { # build_ui <output dir>: builds in a container, DESTDIR-installs into <output dir>/stage
    local out=$1 ui=$FRONTEND/../ui
    need podman
    ui=$(cd -- "$ui" && pwd)
    # cxx-qt-build writes .qmlls.ini into the source directory, so Cargo.lock is mounted separately as writable: create empty files on the host first (they are all either gitignored or tracked).
    touch "$ui/Cargo.lock" "$ui/.qmlls.ini"
    step "build image $UI_IMAGE (fast when cached)"
    timeout 1800 podman build -q -t "$UI_IMAGE" -f "$ui/Containerfile" "$ui" </dev/null >/dev/null
    step "build pinshuo-ui in the container (Release; the first run downloads crates and compiles, which can take more than ten minutes)"
    timeout 2400 podman run --rm --security-opt label=disable \
        -v "$ROOT:/src:ro" -v "$ui/Cargo.lock:/src/frontends/ui/Cargo.lock" -v "$out:/out" \
        -v "$UI_TARGET_VOLUME:/work/target" -v pinshuo-ui-cargo:/work/cargo \
        -e CARGO_HOME=/work/cargo -w /src/frontends/ui "$UI_IMAGE" bash -c '
set -euo pipefail
cmake -S /src/frontends/ui -B /work/pkg -G Ninja -DCMAKE_BUILD_TYPE=Release -DCMAKE_INSTALL_PREFIX=/usr \
    -DPINSHUO_CARGO_TARGET_DIR=/work/target >/work/cmake.log 2>&1 || { tail -30 /work/cmake.log; exit 1; }
cmake --build /work/pkg >/work/build.log 2>&1 || { grep -Ev "Wsfinae-incomplete|^warning: pinshuo-ui@" /work/build.log | tail -40; exit 1; }
DESTDIR=/out/stage cmake --install /work/pkg >/dev/null
' </dev/null
    [ -f "$out/stage/usr/bin/pinshuo-ui" ] || die "build output has no pinshuo-ui"
}

latest_ui_backup() { ls "$UI_DIR"/pinshuo-ui.bak-2* 2>/dev/null | sort | tail -1 || true; }

prune_ui_backups() {
    local old
    # shellcheck disable=SC2012
    for old in $(ls "$UI_DIR"/pinshuo-ui.bak-2* 2>/dev/null | sort | head -n -"$UI_KEEP_BACKUPS"); do
        rm -f "$old"
    done
}

install_ui_binary() { # install_ui_binary <source file>: writes .new then renames, so running processes are not affected
    cp "$1" "$UI_BIN.new"
    chmod 755 "$UI_BIN.new"
    mv -f "$UI_BIN.new" "$UI_BIN"
}

cmd_install_ui() {
    local force=0 restart=1 arg
    for arg in "$@"; do
        case $arg in
        --force) force=1 ;;
        --no-restart) restart=0 ;;
        *) die "unknown option $arg" ;;
        esac
    done
    mkdir -p "$UI_DIR"
    local work
    work=$(mktemp -d "${TMPDIR:-/tmp}/pinshuo-ui.XXXXXX")
    # shellcheck disable=SC2064
    trap "rm -rf '$work'" EXIT
    build_ui "$work"
    local new=$work/stage/usr/bin/pinshuo-ui
    if [ "$(sha_of "$new")" = "$(sha_of "$UI_BIN")" ] && [ $force -eq 0 ]; then
        say "the local pinshuo-ui is already up to date (use --force to replace it anyway)"
        ensure_ui_env
        # The binary is current, but the process may still be old (for example, the last run did not restart): restart if they do not match.
        local pid stale=0
        for pid in $(ui_pids); do [ "$(ui_exe_sha "$pid")" = "$(sha_of "$UI_BIN")" ] || stale=1; done
        if [ -z "$(ui_pids)" ] || [ $stale -eq 1 ]; then
            if [ $restart -eq 1 ]; then cmd_restart_ui; else say "the running helper process is not this binary; run restart-ui"; fi
        fi
        return 0
    fi
    local bak=""
    if [ -f "$UI_BIN" ]; then
        bak=$UI_BIN.bak-$(date +%Y%m%d-%H%M%S)
        step "back up the current binary to $bak"
        cp -p "$UI_BIN" "$bak"
    fi
    step "replace $UI_BIN"
    install_ui_binary "$new"
    # Dependency check: Qt and other libraries must resolve.
    if ldd "$UI_BIN" 2>/dev/null | grep -q 'not found'; then
        warn "missing dependency libraries: $(ldd "$UI_BIN" | grep 'not found' | awk '{print $1}' | tr '\n' ' ')"
        [ -n "$bak" ] && install_ui_binary "$bak"
        die "install failed, rolled back. Install missing libraries with dnf (see the pinshuo-ui RPM dependencies: rpm -qpR)"
    fi
    prune_ui_backups
    ensure_ui_env
    say "binary replaced. Backup: ${bak:-none (first install)}"
    if [ $restart -eq 1 ]; then
        cmd_restart_ui
    else
        say "not restarted. Run restart-ui to make the new binary take effect"
    fi
}

cmd_rollback_ui() {
    local bak=${1:-$(latest_ui_backup)}
    [ -n "$bak" ] && [ -f "$bak" ] || die "no usable backup"
    step "restore from $bak"
    install_ui_binary "$bak"
    cmd_restart_ui
}

# ---------------------------------------------------------------- status / rollback

cmd_status() {
    local pid l
    pid=$(fcitx5_pid)
    say "local plugin directory: $LOCAL_DIR"
    for l in "${LIBS[@]}"; do
        printf '  %-22s %s\n' "$l" "$(sha_of "$LOCAL_DIR/$l" | cut -c1-12)"
    done
    say "Gateway address: $GATEWAY_ADDR"
    s=$(sock_path)
    [ -n "$s" ] && { [ -S "$s" ] && say "Gateway socket: present" || say "Gateway socket: missing"; }
    say "systemd user environment: $(systemctl --user show-environment 2>/dev/null | sed -n 's/^PINSHUO_GATEWAY_ADDR=//p' | grep . || echo none)"
    if [ -n "$pid" ]; then
        say "fcitx5: pid $pid"
        tr '\0' '\n' <"/proc/$pid/environ" | grep -q '^PINSHUO_GATEWAY_ADDR=' && say "  environment has PINSHUO_GATEWAY_ADDR" || say "  environment has no PINSHUO_GATEWAY_ADDR (started by hand?)"
        grep -o "$LOCAL_DIR/libpinshuo[a-z_-]*\.so" "/proc/$pid/maps" 2>/dev/null | sort -u | sed 's/^/  loaded: /'
        journal_of "$pid" | grep -o 'voiceKey=[A-Za-z_0-9]*' | tail -1 | sed 's/^/  voice key: /' || true
    else
        say "fcitx5: not running"
    fi
    if is_wayland_kde; then
        launcher_ok && say "fcitx5-wayland-launcher: running" || say "fcitx5-wayland-launcher: not running (no text can be typed into Wayland applications)"
    fi
    say "backups: $(ls -d "$LOCAL_DIR"/bak-* 2>/dev/null | wc -l), latest automatic backup: $(latest_backup)"
    say "UI helper process: $UI_BIN $(sha_of "$UI_BIN" | cut -c1-12)"
    say "  systemd user environment PINSHUO_UI_BIN: $(systemctl --user show-environment 2>/dev/null | sed -n 's/^PINSHUO_UI_BIN=//p' | grep . || echo none)"
    local up
    for up in $(ui_pids); do
        printf '  running: pid %s binary %s %s\n' "$up" "$(ui_exe_sha "$up" | cut -c1-12)" \
            "$([ "$(ui_exe_sha "$up")" = "$(sha_of "$UI_BIN")" ] && echo '(this local binary)' || echo '(NOT this local binary!)')"
    done
    [ -n "$(ui_pids)" ] || say "  not running (fcitx5 starts it on demand)"
    say "  latest automatic backup: $(latest_ui_backup || true)"
}

cmd_rollback() {
    local bak=${1:-$(latest_backup)}
    [ -n "$bak" ] && [ -d "$bak" ] || die "no usable backup"
    step "restore from $bak"
    restore_from "$bak"
    cmd_restart
}

case ${1:-} in
install) shift; cmd_install "$@" ;;
restart) cmd_restart ;;
status) cmd_status ;;
rollback) shift; cmd_rollback "$@" ;;
install-ui) shift; cmd_install_ui "$@" ;;
restart-ui) cmd_restart_ui ;;
rollback-ui) shift; cmd_rollback_ui "$@" ;;
-h | --help | help | '') sed -n '2,/^set -euo/p' "$0" | sed '$d' | sed 's/^# \{0,1\}//' ;;
*) echo "unknown subcommand $1 (see --help)" >&2; exit 2 ;;
esac
