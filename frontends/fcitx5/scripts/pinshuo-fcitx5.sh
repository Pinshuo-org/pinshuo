#!/usr/bin/env bash
#
# 本机(KDE Wayland + fcitx5)上稳定地安装和重启拼说 fcitx5 插件。
#
# 用法: frontends/fcitx5/scripts/pinshuo-fcitx5.sh <子命令> [选项]
#
#   install [--force] [--no-restart]
#       在 Fedora 容器里构建三个插件库,备份并替换本机生效的库,检查依赖,最后重启 fcitx5。
#       --force       库没有变化也照样替换
#       --no-restart  只安装,不重启
#   restart
#       稳定地重启 fcitx5:确认 Gateway 在、环境变量在,用 DBus 激活启动,
#       再让 KWin 重新拉起 fcitx5-wayland-launcher,最后检查插件加载。
#   install-ui [--force] [--no-restart]
#       在容器里构建界面辅助进程 pinshuo-ui(Rust + Qt),备份并替换本机生效的二进制,
#       把 PINSHUO_UI_BIN 写进 systemd 用户环境,重启辅助进程并确认套接字由这个二进制持有。
#   restart-ui
#       只重启界面辅助进程(不动 fcitx5)。
#   status
#       只读:显示进程、启动器、环境、已安装的库和二进制、语音键。
#   rollback [备份目录]
#       把库换回上一次 install 前的备份(默认最近一个 bak-YYYYmmdd-HHMMSS),然后重启。
#   rollback-ui [备份文件]
#       把 pinshuo-ui 换回上一次 install-ui 前的备份(默认最近一个 pinshuo-ui.bak-YYYYmmdd-HHMMSS),然后重启辅助进程。
#
# 为什么要有这个脚本(都是实际踩过的):
#   1. 本机生效的是 ~/.local/share/pinshuo/fcitx5/ 里的库(addon 配置里 Library= 是绝对路径),
#      装 RPM 到 /usr/lib64/fcitx5 不会让新代码生效。
#   2. 不能手动 `fcitx5 -d`、`fcitx5 -r`:手动起的进程没有 PINSHUO_GATEWAY_ADDR,拼说插件加载失败,
#      fcitx5 保存时还会把拼说从 ~/.config/fcitx5/profile 里删掉。要让 DBus 激活成 systemd 服务,环境来自 systemd 用户环境。
#   3. 杀掉 fcitx5 会让 fcitx5-wayland-launcher 退出,KWin 不会自己拉起它,Wayland 应用里就打不出字。
#      重新拉起要改 kwinrc 的 InputMethod 并让 KWin 收到配置变更通知(kwriteconfig6 --notify)。
#   4. 界面辅助进程由 fcitx5 按需拉起(`pinshuo-ui --listen $XDG_RUNTIME_DIR/pinshuo-ui.sock`),默认走 PATH,
#      会找到 /usr/bin 里的 RPM 版;套接字被旧进程占着时,装了新二进制也不会生效。
#
# 环境变量(都有默认值):
#   PINSHUO_FCITX5_DIR      本机插件目录,默认 $XDG_DATA_HOME/pinshuo/fcitx5
#   PINSHUO_RUN_DIR         Gateway 套接字目录,默认 $XDG_RUNTIME_DIR/pinshuo
#   PINSHUO_GATEWAY_ADDR    Gateway 地址,默认 unix:$PINSHUO_RUN_DIR/gateway.sock
#   PINSHUO_FCITX5_IMAGE    构建镜像,默认 pinshuo-fcitx5-test
#   PINSHUO_FCITX5_CARGO_VOLUME  cargo 下载缓存的命名卷,默认 pinshuo-fcitx5-cargo(构建 Rust 核心要联网下载 crate,缓存后可离线)
#   PINSHUO_UI_DIR          辅助进程目录,默认 $XDG_DATA_HOME/pinshuo/ui(二进制 pinshuo-ui 放这里)
#   PINSHUO_UI_IMAGE        辅助进程构建镜像,默认 pinshuo-ui-probe
#   PINSHUO_UI_TARGET_VOLUME  cargo 目标目录的命名卷,默认 pinshuo-ui-target-rpm(与 frontends/ui/tests/run-in-container.sh package 共用 release 缓存)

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

# libpinshuo_fcitx5_core.so 是 Rust 核心(决策 0020),两个插件共用;旧的 libpinshuo_core.so(C++ 核心)不再使用,留在目录里无害。
LIBS=(libpinshuo_fcitx5_core.so libpinshuo.so libpinshuo-voice.so)
CARGO_VOLUME=${PINSHUO_FCITX5_CARGO_VOLUME:-pinshuo-fcitx5-cargo}
KEEP_BACKUPS=5

say() { printf '%s\n' "$*"; }
step() { printf '==> %s\n' "$*"; }
warn() { printf '警告: %s\n' "$*" >&2; }
die() { printf '错误: %s\n' "$*" >&2; exit 1; }

need() { command -v "$1" >/dev/null 2>&1 || die "缺少命令 $1"; }

sock_path() { # unix:/path → /path;其他地址类型返回空
    case $GATEWAY_ADDR in unix:*) printf '%s' "${GATEWAY_ADDR#unix:}" ;; esac
}

fcitx5_pid() { pgrep -x fcitx5 | head -1 || true; }

launcher_ok() { # 启动器在运行,且是 kwin_wayland 的子进程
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
    # DBus 激活的 fcitx5 服务环境来自 systemd 用户环境;缺了或不对就补上(下次登录前有效)。
    local cur
    cur=$(systemctl --user show-environment 2>/dev/null | sed -n 's/^PINSHUO_GATEWAY_ADDR=//p')
    if [ "$cur" != "$GATEWAY_ADDR" ]; then
        step "写入 systemd 用户环境 PINSHUO_GATEWAY_ADDR=$GATEWAY_ADDR(原值:${cur:-无})"
        systemctl --user set-environment "PINSHUO_GATEWAY_ADDR=$GATEWAY_ADDR"
    fi
}

stop_fcitx5() {
    local i
    [ -n "$(fcitx5_pid)" ] || return 0
    step "停止 fcitx5"
    fcitx5-remote -e >/dev/null 2>&1 || true
    for i in $(seq 1 20); do
        [ -z "$(fcitx5_pid)" ] && return 0
        sleep 0.5
    done
    warn "fcitx5 没有在 10 秒内退出,强制结束"
    pkill -x fcitx5 || true
    for i in $(seq 1 10); do
        [ -z "$(fcitx5_pid)" ] && return 0
        sleep 0.5
    done
    die "fcitx5 停不下来"
}

start_fcitx5() {
    local i pid
    step "用 DBus 激活启动 fcitx5"
    for i in $(seq 1 20); do
        fcitx5-remote >/dev/null 2>&1 || true # 查询状态会触发 DBus 激活
        pid=$(fcitx5_pid)
        [ -n "$pid" ] && break
        sleep 0.5
    done
    [ -n "${pid:-}" ] || die "fcitx5 没有启动"
    # 环境检查:必须带着 Gateway 地址,否则插件会加载失败。
    if ! tr '\0' '\n' <"/proc/$pid/environ" | grep -qx "PINSHUO_GATEWAY_ADDR=$GATEWAY_ADDR"; then
        die "fcitx5 (pid $pid) 的环境里没有 PINSHUO_GATEWAY_ADDR=$GATEWAY_ADDR。它不是由 systemd 用户环境启动的,请不要手动起 fcitx5"
    fi
}

kwin_notify_signal() { # 兜底:直接发 KDE 的配置变更通知
    python3 -I - <<'PY' 2>/dev/null || true
from gi.repository import Gio, GLib
bus = Gio.bus_get_sync(Gio.BusType.SESSION, None)
v = GLib.Variant('(a{saay})', ({'Wayland': [list(b'InputMethod')]},))
bus.emit_signal(None, '/kwinrc', 'org.kde.kconfig.notify', 'ConfigChanged', v)
bus.flush_sync(None)
PY
}

wait_launcher() { # wait_launcher <秒>
    local i
    for i in $(seq 1 $(($1 * 2))); do
        launcher_ok && return 0
        sleep 0.5
    done
    return 1
}

ensure_launcher() {
    is_wayland_kde || { say "不是 KDE Wayland 会话,跳过启动器"; return 0; }
    if launcher_ok; then say "fcitx5-wayland-launcher 在运行"; return 0; fi
    step "fcitx5-wayland-launcher 没有运行,让 KWin 重新拉起"
    kwriteconfig6 --notify --file kwinrc --group Wayland --key InputMethod ""
    sleep 1
    kwriteconfig6 --notify --file kwinrc --group Wayland --key InputMethod "$LAUNCHER_DESKTOP"
    if wait_launcher 6; then return 0; fi
    warn "kwriteconfig6 --notify 没有拉起启动器,改发配置变更信号"
    kwriteconfig6 --file kwinrc --group Wayland --key InputMethod ""
    kwin_notify_signal
    sleep 1
    kwriteconfig6 --file kwinrc --group Wayland --key InputMethod "$LAUNCHER_DESKTOP"
    kwin_notify_signal
    wait_launcher 8 || die "KWin 没有拉起 fcitx5-wayland-launcher。请注销再登录一次;在那之前 Wayland 应用里打不出字"
}

journal_of() { journalctl --user "_PID=$1" --no-pager 2>/dev/null || true; }

verify_plugins() {
    local pid=$1 i log
    step "检查插件加载"
    for i in $(seq 1 20); do
        log=$(journal_of "$pid")
        grep -q 'pinshuo-voice: loaded' <<<"$log" && break
        sleep 0.5
    done
    grep -q 'pinshuo-voice: loaded' <<<"$log" || die "语音插件没有加载。看日志:journalctl --user _PID=$pid"
    grep -o 'voiceKey=[A-Za-z_0-9]*' <<<"$log" | tail -1 | sed 's/^/语音键: /'
    if grep -q 'pinshuo: loaded' <<<"$log"; then
        grep -o 'gateway capabilities .*' <<<"$log" | tail -1 | sed 's/^/Gateway: /' || true
    else
        warn "拼音插件没有加载"
    fi
}

check_profile() {
    # fcitx5 在拼说加载失败时会把它从 profile 里删掉:启动后少了就还原。
    [ -f "$STATE_DIR/profile.bak" ] || return 0
    if grep -q '^Name=pinshuo$' "$STATE_DIR/profile.bak" && ! grep -q '^Name=pinshuo$' "$PROFILE" 2>/dev/null; then
        warn "profile 里的拼说条目丢了,还原备份"
        cp -p "$STATE_DIR/profile.bak" "$PROFILE"
        fcitx5-remote -r >/dev/null 2>&1 || true
    fi
}

cmd_restart() {
    need fcitx5; need fcitx5-remote; need systemctl; need journalctl
    local s
    s=$(sock_path)
    if [ -n "$s" ] && [ ! -S "$s" ]; then
        die "Gateway 套接字不存在:$s。先 bash deploy/pinshuo.sh up(只验证连接可加 --gateway-only)"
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
    say "完成。fcitx5 pid $pid"
}

# ---------------------------------------------------------------- install

sha_of() { [ -f "$1" ] && sha256sum "$1" | cut -d' ' -f1 || printf 'none'; }

build_libs() { # build_libs <输出目录>:容器里构建,DESTDIR 安装到 <输出目录>/stage
    local out=$1
    need podman
    step "构建镜像 $IMAGE(有缓存时很快)"
    timeout 900 podman build -q -t "$IMAGE" -f "$FRONTEND/Containerfile" "$FRONTEND" </dev/null >/dev/null
    step "在容器里构建插件(Release)"
    timeout 1800 podman run --rm --security-opt label=disable \
        -v "$ROOT:/src:ro" -v "$out:/out" -v "$CARGO_VOLUME:/cargo" -e CARGO_HOME=/cargo -w /src "$IMAGE" bash -c '
set -euo pipefail
cmake -S /src/frontends/fcitx5 -B /work/pkg -G Ninja -DCMAKE_BUILD_TYPE=Release -DCMAKE_INSTALL_PREFIX=/usr -DPINSHUO_BUILD_TESTS=OFF >/dev/null
cmake --build /work/pkg --parallel >/dev/null
DESTDIR=/out/stage cmake --install /work/pkg >/dev/null
' </dev/null
    local l
    for l in "${LIBS[@]}"; do
        [ -f "$out/stage/usr/lib64/fcitx5/$l" ] || die "构建结果里没有 $l"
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

libs_resolve() { # 依赖都能解析返回 0;缺的库放进 MISSING 数组
    MISSING=()
    local l line
    for l in "${LIBS[@]}"; do
        while IFS= read -r line; do
            MISSING+=("$(awk '{print $1}' <<<"$line")")
        done < <(ldd "$LOCAL_DIR/$l" 2>/dev/null | grep 'not found' || true)
    done
    [ ${#MISSING[@]} -eq 0 ]
}

fix_missing_libs() { # 缺的库从系统里补(Rust 核心不再依赖 gRPC、protobuf;这一步现在通常什么也不做)
    local m
    libs_resolve && return 0
    for m in $(printf '%s\n' "${MISSING[@]}" | sort -u); do
        if [ -f "/usr/lib64/$m" ]; then
            step "补库 $m(来自 /usr/lib64)"
            cp -L "/usr/lib64/$m" "$LOCAL_DIR/$m.new" && chmod 755 "$LOCAL_DIR/$m.new" && mv -f "$LOCAL_DIR/$m.new" "$LOCAL_DIR/$m"
        fi
    done
    libs_resolve
}

write_confs() { # 本机 addon 配置:不存在,或 Library= 不指向本机目录时才写
    local stage=$1 name src dst want
    mkdir -p "$ADDON_DIR" "$IM_DIR"
    for name in pinshuo pinshuo-voice; do
        src=$stage/usr/share/fcitx5/addon/$name.conf
        dst=$ADDON_DIR/$name.conf
        [ -f "$src" ] || continue
        want=$LOCAL_DIR/lib$name
        if ! grep -qx "Library=$want" "$dst" 2>/dev/null; then
            step "写入 $dst(Library=$want)"
            [ -f "$dst" ] && cp -p "$dst" "$dst.bak"
            sed "s#^Library=.*#Library=$want#" "$src" >"$dst"
        fi
    done
    src=$stage/usr/share/fcitx5/inputmethod/pinshuo.conf
    if [ -f "$src" ] && [ ! -f "$IM_DIR/pinshuo.conf" ]; then
        step "写入 $IM_DIR/pinshuo.conf"
        cp "$src" "$IM_DIR/pinshuo.conf"
    fi
}

restore_from() { # restore_from <备份目录>
    local l
    for l in "${LIBS[@]}"; do
        [ -f "$1/$l" ] || die "备份里没有 $l:$1"
        cp -p "$1/$l" "$LOCAL_DIR/$l.new" && mv -f "$LOCAL_DIR/$l.new" "$LOCAL_DIR/$l"
    done
}

cmd_install() {
    local force=0 restart=1 arg
    for arg in "$@"; do
        case $arg in
        --force) force=1 ;;
        --no-restart) restart=0 ;;
        *) die "未知选项 $arg" ;;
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
        say "本机的库已经是最新(用 --force 可强制替换)"
        write_confs "$stage"
        [ $restart -eq 1 ] && { say "没有变化,不重启。需要重启请运行 restart"; }
        return 0
    fi
    local bak
    bak=$LOCAL_DIR/bak-$(date +%Y%m%d-%H%M%S)
    step "备份当前的库到 $bak"
    mkdir -p "$bak"
    for l in "${LIBS[@]}"; do [ -f "$LOCAL_DIR/$l" ] && cp -p "$LOCAL_DIR/$l" "$bak/$l"; done
    step "替换库(先写 .new 再改名,不会破坏运行中的进程)"
    for l in "${LIBS[@]}"; do
        cp "$stage/usr/lib64/fcitx5/$l" "$LOCAL_DIR/$l.new"
        chmod 755 "$LOCAL_DIR/$l.new"
        mv -f "$LOCAL_DIR/$l.new" "$LOCAL_DIR/$l"
    done
    if ! fix_missing_libs; then
        warn "依赖库缺失:$(printf '%s ' "${MISSING[@]}"),回滚"
        restore_from "$bak"
        die "安装失败,已回滚。上面列出了缺的库(Rust 核心已把 gRPC 静态链进去,通常只会缺 libstdc++、libfcitx5 这类系统库)"
    fi
    write_confs "$stage"
    prune_backups
    say "库已替换。备份:$bak"
    if [ $restart -eq 1 ]; then
        cmd_restart
    else
        say "没有重启。运行 restart 让新库生效"
    fi
}

# ---------------------------------------------------------------- 界面辅助进程(pinshuo-ui)

ensure_ui_env() {
    # fcitx5 按需拉起辅助进程时读 PINSHUO_UI_BIN(默认 pinshuo-ui,走 PATH 会找到 /usr/bin 的 RPM 版)。
    # 写进 systemd 用户环境,fcitx5 下次由 DBus 激活启动时就用本机这个二进制。
    [ -x "$UI_BIN" ] || return 0
    local cur
    cur=$(systemctl --user show-environment 2>/dev/null | sed -n 's/^PINSHUO_UI_BIN=//p')
    if [ "$cur" != "$UI_BIN" ]; then
        step "写入 systemd 用户环境 PINSHUO_UI_BIN=$UI_BIN(原值:${cur:-无})"
        systemctl --user set-environment "PINSHUO_UI_BIN=$UI_BIN"
    fi
}

ui_pids() { pgrep -f -- "pinshuo-ui --listen $UI_SOCK" || true; }

ui_exe_sha() { sha256sum "/proc/$1/exe" 2>/dev/null | cut -d' ' -f1; }

stop_ui() {
    local pid i
    [ -n "$(ui_pids)" ] || return 0
    step "停止界面辅助进程"
    for pid in $(ui_pids); do kill "$pid" 2>/dev/null || true; done
    for i in $(seq 1 20); do
        [ -z "$(ui_pids)" ] && return 0
        sleep 0.5
    done
    warn "辅助进程没有在 10 秒内退出,强制结束"
    for pid in $(ui_pids); do kill -9 "$pid" 2>/dev/null || true; done
    sleep 1
}

start_ui() {
    # 与 fcitx5 自己拉起的方式一致:脱离本进程,继承 systemd 用户环境里的 Wayland 等变量。
    [ -x "$UI_BIN" ] || die "没有 $UI_BIN。先运行 install-ui"
    local env_args=() v
    for v in WAYLAND_DISPLAY QT_WAYLAND_RECONNECT XDG_SESSION_TYPE; do
        env_args+=("$v=$(systemctl --user show-environment 2>/dev/null | sed -n "s/^$v=//p")")
    done
    # shellcheck disable=SC2046
    env "${env_args[@]}" setsid -f "$UI_BIN" --listen "$UI_SOCK" >/dev/null 2>&1 </dev/null
}

# 重启并确认套接字由本机这个二进制持有:fcitx5 的重连逻辑可能抢先用 PATH 里的 RPM 版拉起一个。
cmd_restart_ui() {
    [ -x "$UI_BIN" ] || die "没有 $UI_BIN。先运行 install-ui"
    ensure_ui_env
    local want attempt i pid ok
    want=$(sha256sum "$UI_BIN" | cut -d' ' -f1)
    for attempt in 1 2 3; do
        stop_ui
        step "启动 $UI_BIN(第 $attempt 次)"
        start_ui
        for i in $(seq 1 20); do
            [ -S "$UI_SOCK" ] && [ -n "$(ui_pids)" ] && break
            sleep 0.5
        done
        sleep 1 # 给 fcitx5 的重连逻辑一个机会,看它会不会再拉起一个
        ok=1
        for pid in $(ui_pids); do
            [ "$(ui_exe_sha "$pid")" = "$want" ] || ok=0
        done
        if [ "$ok" -eq 1 ] && [ -n "$(ui_pids)" ] && [ "$(ui_pids | wc -l)" -eq 1 ]; then
            say "界面辅助进程在运行:pid $(ui_pids),二进制 ${want:0:12}"
            return 0
        fi
        warn "套接字不是由 $UI_BIN 持有(或起了多个),重试"
    done
    die "界面辅助进程重启失败。看 pgrep -af 'pinshuo-ui --listen'"
}

build_ui() { # build_ui <输出目录>:容器里构建,DESTDIR 安装到 <输出目录>/stage
    local out=$1 ui=$FRONTEND/../ui
    need podman
    ui=$(cd -- "$ui" && pwd)
    # cxx-qt-build 会往源码目录写 .qmlls.ini,Cargo.lock 要以可写方式单独挂载:宿主上先建空文件(都已被 .gitignore 忽略或已跟踪)。
    touch "$ui/Cargo.lock" "$ui/.qmlls.ini"
    step "构建镜像 $UI_IMAGE(有缓存时很快)"
    timeout 1800 podman build -q -t "$UI_IMAGE" -f "$ui/Containerfile" "$ui" </dev/null >/dev/null
    step "在容器里构建 pinshuo-ui(Release;首次要下载 crates 并编译,可能要十几分钟)"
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
    [ -f "$out/stage/usr/bin/pinshuo-ui" ] || die "构建结果里没有 pinshuo-ui"
}

latest_ui_backup() { ls "$UI_DIR"/pinshuo-ui.bak-2* 2>/dev/null | sort | tail -1 || true; }

prune_ui_backups() {
    local old
    # shellcheck disable=SC2012
    for old in $(ls "$UI_DIR"/pinshuo-ui.bak-2* 2>/dev/null | sort | head -n -"$UI_KEEP_BACKUPS"); do
        rm -f "$old"
    done
}

install_ui_binary() { # install_ui_binary <源文件>:先写 .new 再改名,运行中的进程不受影响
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
        *) die "未知选项 $arg" ;;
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
        say "本机的 pinshuo-ui 已经是最新(用 --force 可强制替换)"
        ensure_ui_env
        # 二进制是最新的,但进程可能还是旧的(例如上次没重启):对不上就重启。
        local pid stale=0
        for pid in $(ui_pids); do [ "$(ui_exe_sha "$pid")" = "$(sha_of "$UI_BIN")" ] || stale=1; done
        if [ -z "$(ui_pids)" ] || [ $stale -eq 1 ]; then
            if [ $restart -eq 1 ]; then cmd_restart_ui; else say "正在运行的辅助进程不是这个二进制,运行 restart-ui"; fi
        fi
        return 0
    fi
    local bak=""
    if [ -f "$UI_BIN" ]; then
        bak=$UI_BIN.bak-$(date +%Y%m%d-%H%M%S)
        step "备份当前的二进制到 $bak"
        cp -p "$UI_BIN" "$bak"
    fi
    step "替换 $UI_BIN"
    install_ui_binary "$new"
    # 依赖检查:Qt 等库要能解析。
    if ldd "$UI_BIN" 2>/dev/null | grep -q 'not found'; then
        warn "依赖库缺失:$(ldd "$UI_BIN" | grep 'not found' | awk '{print $1}' | tr '\n' ' ')"
        [ -n "$bak" ] && install_ui_binary "$bak"
        die "安装失败,已回滚。缺的库要用 dnf 装(参考 pinshuo-ui 的 RPM 依赖:rpm -qpR)"
    fi
    prune_ui_backups
    ensure_ui_env
    say "二进制已替换。备份:${bak:-无(第一次安装)}"
    if [ $restart -eq 1 ]; then
        cmd_restart_ui
    else
        say "没有重启。运行 restart-ui 让新二进制生效"
    fi
}

cmd_rollback_ui() {
    local bak=${1:-$(latest_ui_backup)}
    [ -n "$bak" ] && [ -f "$bak" ] || die "没有可用的备份"
    step "从 $bak 还原"
    install_ui_binary "$bak"
    cmd_restart_ui
}

# ---------------------------------------------------------------- status / rollback

cmd_status() {
    local pid l
    pid=$(fcitx5_pid)
    say "本机插件目录: $LOCAL_DIR"
    for l in "${LIBS[@]}"; do
        printf '  %-22s %s\n' "$l" "$(sha_of "$LOCAL_DIR/$l" | cut -c1-12)"
    done
    say "Gateway 地址: $GATEWAY_ADDR"
    s=$(sock_path)
    [ -n "$s" ] && { [ -S "$s" ] && say "Gateway 套接字: 存在" || say "Gateway 套接字: 不存在"; }
    say "systemd 用户环境: $(systemctl --user show-environment 2>/dev/null | sed -n 's/^PINSHUO_GATEWAY_ADDR=//p' | grep . || echo 没有 PINSHUO_GATEWAY_ADDR)"
    if [ -n "$pid" ]; then
        say "fcitx5: pid $pid"
        tr '\0' '\n' <"/proc/$pid/environ" | grep -q '^PINSHUO_GATEWAY_ADDR=' && say "  环境里有 PINSHUO_GATEWAY_ADDR" || say "  环境里没有 PINSHUO_GATEWAY_ADDR(手动起的?)"
        grep -o "$LOCAL_DIR/libpinshuo[a-z_-]*\.so" "/proc/$pid/maps" 2>/dev/null | sort -u | sed 's/^/  加载: /'
        journal_of "$pid" | grep -o 'voiceKey=[A-Za-z_0-9]*' | tail -1 | sed 's/^/  语音键: /' || true
    else
        say "fcitx5: 没有运行"
    fi
    if is_wayland_kde; then
        launcher_ok && say "fcitx5-wayland-launcher: 在运行" || say "fcitx5-wayland-launcher: 没有运行(Wayland 应用里打不出字)"
    fi
    say "备份: $(ls -d "$LOCAL_DIR"/bak-* 2>/dev/null | wc -l) 个,最近的自动备份 $(latest_backup)"
    say "界面辅助进程: $UI_BIN $(sha_of "$UI_BIN" | cut -c1-12)"
    say "  systemd 用户环境 PINSHUO_UI_BIN: $(systemctl --user show-environment 2>/dev/null | sed -n 's/^PINSHUO_UI_BIN=//p' | grep . || echo 没有)"
    local up
    for up in $(ui_pids); do
        printf '  运行中: pid %s 二进制 %s %s\n' "$up" "$(ui_exe_sha "$up" | cut -c1-12)" \
            "$([ "$(ui_exe_sha "$up")" = "$(sha_of "$UI_BIN")" ] && echo '(是本机这个)' || echo '(不是本机这个!)')"
    done
    [ -n "$(ui_pids)" ] || say "  没有运行(fcitx5 按需拉起)"
    say "  最近的自动备份: $(latest_ui_backup || true)"
}

cmd_rollback() {
    local bak=${1:-$(latest_backup)}
    [ -n "$bak" ] && [ -d "$bak" ] || die "没有可用的备份"
    step "从 $bak 还原"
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
*) echo "未知子命令 $1(见 --help)" >&2; exit 2 ;;
esac
