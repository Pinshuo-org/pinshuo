#!/bin/bash
# 在 Arch Linux 容器里构建 PKGBUILD 并装、卸一遍。宿主只需要 podman。
#
#   packaging/arch/test-in-container.sh [release|git|ibus|ibus-git|ui|ui-git]
#
# release:用本地生成的源码包代替 GitHub 的标签压缩包(标签还没有时也能试);版本取 PKGBUILD 里的 pkgver。
# git:     用工作区当前内容建一个临时 git 仓库(提交一次),代替远端克隆,试 PKGBUILD-git 的 pkgver() 和构建。
# ibus、ibus-git:同上,对 IBus 前端的 PKGBUILD-ibus、PKGBUILD-ibus-git(另外检查图标没有和 fcitx5 包撞路径)。
# ui、ui-git:   同上,对界面辅助进程的 PKGBUILD-ui、PKGBUILD-ui-git(要 Qt 6,下载和构建都比较久)。
# 构建时联网(prepare 里 cargo fetch)。release 模式要用 packaging/make-source.sh 生成源码包。
set -euo pipefail
mode=${1:-release}
case $mode in
release|git) frontend=fcitx5 ;;
ibus|ibus-git) frontend=ibus ;;
ui|ui-git) frontend=ui ;;
*) echo "usage: $0 [release|git|ibus|ibus-git|ui|ui-git]" >&2; exit 2 ;;
esac
root=$(cd "$(dirname "$0")/../.." && pwd)
work=$(mktemp -d)
# 容器里的 builder 用户在宿主上是子 uid,普通 rm 删不掉:用 podman unshare 清理;清理失败不影响退出码。
trap 'podman unshare rm -rf "$work" 2>/dev/null || rm -rf "$work" 2>/dev/null || true' EXIT

# PKGBUILD 文件名:release 用 PKGBUILD、PKGBUILD-ibus、PKGBUILD-ui;git 加 -git 后缀。
case $frontend in fcitx5) suffix="" ;; *) suffix="-$frontend" ;; esac
case $mode in
release|ibus|ui)
    pkgbuild=PKGBUILD$suffix
    pkg=pinshuo-$frontend
    ver=$(sed -n 's/^pkgver=//p' "$root/packaging/arch/$pkgbuild")
    "$root/packaging/make-source.sh" --version "$ver" --outdir "$work/out" >/dev/null
    mkdir "$work/build"
    cp "$work/out/pinshuo-$ver.tar.gz" "$work/build/$pkg-$ver.tar.gz"
    # 只把 source 换成本地文件;其余原样。
    # shellcheck disable=SC2016
    sed -E 's|^source=.*|source=("$pkgname-$pkgver.tar.gz")|' "$root/packaging/arch/$pkgbuild" >"$work/build/PKGBUILD"
    ;;
*)
    pkgbuild=PKGBUILD$suffix-git
    [ "$frontend" = fcitx5 ] && pkgbuild=PKGBUILD-git
    pkg=pinshuo-$frontend-git
    mkdir "$work/build"
    git clone -q --no-hardlinks "$root" "$work/build/origin-repo" 2>/dev/null
    # 把工作区(含没提交的改动)盖到临时克隆上再提交一次,保证试的是当前内容。
    (cd "$root" && git ls-files -z --cached --others --exclude-standard | while IFS= read -r -d '' f; do [ -e "$f" ] && printf '%s\0' "$f"; done | tar --null -T - -cf -) | tar -xf - -C "$work/build/origin-repo"
    (cd "$work/build/origin-repo" && git add -A && git -c user.name=t -c user.email=t@t commit -q -m snapshot --allow-empty)
    sed -E 's|^source=.*|source=("pinshuo::git+file:///build/origin-repo")|' "$root/packaging/arch/$pkgbuild" >"$work/build/PKGBUILD"
    ;;
esac

podman run --rm --network=host --security-opt label=disable -v "$work/build:/build" -e PKG="$pkg" -e FRONTEND="$frontend" docker.io/library/archlinux:latest bash -euc '
    # 镜像慢时下载会超时:关掉超时并重试几次。
    pkgs="base-devel fcitx5 ibus cargo cmake ninja pkgconf git namcap dbus"
    if [ "$FRONTEND" = ui ]; then pkgs="$pkgs qt6-base qt6-declarative qt6-shadertools qt6-wayland layer-shell-qt wayland libxkbcommon libglvnd"; fi
    ok=0
    for try in 1 2 3; do
        if pacman -Syu --noconfirm --needed --disable-download-timeout $pkgs >/tmp/pacman.log 2>&1; then ok=1; break; fi
        tail -5 /tmp/pacman.log
    done
    [ "$ok" = 1 ] || { echo "FAIL pacman install"; exit 1; }
    useradd -m builder
    chown -R builder /build
    # 临时 git 仓库的所有者检查
    git config --system --add safe.directory "*"
    cd /build
    su builder -c "git config --global --add safe.directory \"*\"; makepkg -f --noconfirm --nocheck" >/tmp/makepkg.log 2>&1 || { tail -60 /tmp/makepkg.log; exit 1; }
    pkgfile=$(ls /build/$PKG-*.pkg.tar.zst | grep -v -- "-debug-")
    echo "built: $pkgfile"
    pacman -Qip "$pkgfile" | grep -E "^(Name|Version|Depends On|Optional Deps|Provides|Conflicts With)"
    echo "--- files"; pacman -Qlp "$pkgfile"
    echo "--- namcap"; namcap "$pkgfile" || true
    pacman -U --noconfirm "$pkgfile" >/dev/null
    case "$FRONTEND" in
    fcitx5)
        core=/usr/lib/fcitx5/libpinshuo_fcitx5_core.so
        [ -f /usr/lib/fcitx5/libpinshuo.so ] && [ -f /usr/lib/fcitx5/libpinshuo-voice.so ] && [ -f $core ] \
            && [ -f /usr/share/fcitx5/addon/pinshuo.conf ] && [ -f /usr/share/fcitx5/addon/pinshuo-voice.conf ] \
            && [ -f /usr/share/fcitx5/inputmethod/pinshuo.conf ] && [ -f /usr/share/icons/hicolor/scalable/apps/pinshuo.svg ] && echo "PASS files installed"
        ! ldd /usr/lib/fcitx5/libpinshuo.so /usr/lib/fcitx5/libpinshuo-voice.so $core | grep -q "not found" && echo "PASS libraries resolve"
        ! nm -D --defined-only $core | grep -q " pinshuo_test_" && echo "PASS no test hooks shipped"
        nm -D --defined-only $core | grep -q " pinshuo_core_acquire" && echo "PASS core exports pinshuo_core_acquire"
        pacman -R --noconfirm "$PKG" >/dev/null
        [ ! -e /usr/lib/fcitx5/libpinshuo.so ] && [ ! -e $core ] && echo "PASS removed cleanly"
        ;;
    ibus)
        eng=/usr/lib/ibus-pinshuo/ibus-engine-pinshuo
        [ -x $eng ] && [ -f /usr/share/ibus/component/pinshuo.xml ] && [ -f /usr/share/ibus/component/pinshuo-voice.xml ] \
            && [ -f /usr/share/icons/hicolor/scalable/apps/ibus-pinshuo.svg ] && echo "PASS files installed"
        [ ! -e /usr/share/icons/hicolor/scalable/apps/pinshuo.svg ] && echo "PASS icon does not collide with the fcitx5 package"
        grep -q "<exec>$eng --engine pinshuo --ibus</exec>" /usr/share/ibus/component/pinshuo.xml \
            && grep -q "<exec>$eng --engine pinshuo-voice --ibus</exec>" /usr/share/ibus/component/pinshuo-voice.xml && echo "PASS component exec paths"
        grep -q "/apps/ibus-pinshuo.svg</icon>" /usr/share/ibus/component/pinshuo.xml && echo "PASS component icon path"
        ! ldd $eng | grep -q "not found" && echo "PASS engine libraries resolve"
        ! nm -D --defined-only $eng | grep -q "pinshuo_test_" && echo "PASS engine has no test hooks"
        pacman -R --noconfirm "$PKG" >/dev/null
        [ ! -e $eng ] && [ ! -e /usr/share/ibus/component/pinshuo.xml ] && echo "PASS removed cleanly"
        ;;
    ui)
        [ -x /usr/bin/pinshuo-ui ] && [ -f /usr/share/applications/pinshuo-ui.desktop ] && [ -f /usr/share/icons/hicolor/scalable/apps/pinshuo-ui.svg ] && echo "PASS files installed"
        ! ldd /usr/bin/pinshuo-ui | grep -q "not found" && echo "PASS libraries resolve"
        /usr/bin/pinshuo-ui --version | grep -q "^pinshuo-ui [0-9]" && echo "PASS --version"
        pacman -R --noconfirm "$PKG" >/dev/null
        [ ! -e /usr/bin/pinshuo-ui ] && echo "PASS removed cleanly"
        ;;
    esac
'
