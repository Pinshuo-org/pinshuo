#!/bin/bash
# 生成上传 Launchpad PPA 用的 Debian 源码包(每个 Ubuntu 系列一个),不签名。宿主只需要 podman;容器要联网(cargo vendor)。
#
#   packaging/deb/build-ppa-source.sh --version X.Y.Z --series "resolute ..." [--revision N] [--orig FILE]
#                                     [--changed-by "名字 <邮箱>"] [--outdir DIR]
#
#   --series      目标 Ubuntu 系列的代号,空格分隔,每个系列出一份源码包,版本号是 X.Y.Z-1~<系列>N。
#   --revision    N,同一个系列同一个版本要重传时加一(Launchpad 不收同名同版本的第二次上传),默认 1。
#   --orig FILE   用已有的 pinshuo_X.Y.Z.orig.tar.xz,不重新生成。
#                 同一个上游版本的 orig 必须逐字节相同,否则 Launchpad 拒收;重传(--revision 2)或补一个系列时一定要传。
#   --changed-by  changelog 末行的维护者,默认和 debian/control 里的 Maintainer 一致。
#   --outdir DIR  默认 packaging/dist/ppa。
#
# 产物(都在 DIR 里):pinshuo_X.Y.Z.orig.tar.xz(源码加 vendor/),以及每个系列的
#   pinshuo_X.Y.Z-1~<系列>N.dsc、.debian.tar.xz、_source.changes、_source.buildinfo。
# 签名和上传用发布工具的 upload-ppa(release.yml 的 ppa 任务);在本机验证用 packaging/deb/test-ppa.sh。
#
# 为什么和 build-deb.sh 分开:Launchpad 的构建没有网络,也不能用 rustup,所以依赖要放进源码包(vendor/),
# Rust 只能用 Ubuntu 自己的 cargo。依赖里最高的 rust-version 是 1.92(glib),所以 Build-Depends 加 cargo (>= 1.92):
# Ubuntu 26.04(resolute)的 cargo 是 1.93;更早的系列(24.04、25.04、25.10)没有这么新的 cargo,不要选。
# debian/ 取自 packaging/deb/debian,只在生成的副本里改 Build-Depends 和 changelog,不改仓库里的文件
# (build-deb.sh 在 Debian 13 上用 rustup 的 cargo,不能依赖 cargo 这个包)。
set -euo pipefail

root=$(cd "$(dirname "$0")/../.." && pwd)
version=""; series=""; revision=1; orig=""; outdir=$root/packaging/dist/ppa; changed_by=""
while [ $# -gt 0 ]; do
    case $1 in
        --version) version=${2:?}; shift 2 ;;
        --series) series=${2:?}; shift 2 ;;
        --revision) revision=${2:?}; shift 2 ;;
        --orig) orig=${2:?}; shift 2 ;;
        --changed-by) changed_by=${2:?}; shift 2 ;;
        --outdir) outdir=${2:?}; shift 2 ;;
        *) sed -n 2,5p "$0" >&2; exit 2 ;;
    esac
done
[[ "$version" =~ ^[0-9]+\.[0-9]+\.[0-9]+$ ]] || { echo "error: --version must be X.Y.Z, got '$version'" >&2; exit 2; }
[ -n "$series" ] || { echo "error: --series is required, e.g. --series resolute" >&2; exit 2; }
series_re='^[a-z][a-z0-9 ]*$'
[[ "$series" =~ $series_re ]] || { echo "error: bad --series '$series'" >&2; exit 2; }
[[ "$revision" =~ ^[0-9]+$ ]] || { echo "error: --revision must be a number" >&2; exit 2; }

mkdir -p "$outdir"
outdir=$(cd "$outdir" && pwd)
orig_name=pinshuo_$version.orig.tar.xz
if [ -n "$orig" ]; then
    [ -f "$orig" ] || { echo "error: $orig not found" >&2; exit 2; }
    [ "$(basename "$orig")" = "$orig_name" ] || { echo "error: --orig must be named $orig_name" >&2; exit 2; }
    orig=$(cd "$(dirname "$orig")" && pwd)/$orig_name
    [ "$orig" = "$outdir/$orig_name" ] || cp "$orig" "$outdir/$orig_name"
fi
rm -f "$outdir"/pinshuo_"$version"-*

# 容器用 Ubuntu 26.04:新到能用 cargo 1.93 做 cargo vendor,也能照 Launchpad 的样子解包。
podman run --rm --network=host --security-opt label=disable \
    -v "$root:/src:ro" -v "$outdir:/out" \
    -e VERSION="$version" -e SERIES="$series" -e REVISION="$revision" -e HAVE_ORIG="${orig:+1}" -e CHANGED_BY="$changed_by" -e DEBIAN_FRONTEND=noninteractive \
    docker.io/library/ubuntu:26.04 bash -euc '
        apt-get update -qq
        apt-get install -y -qq --no-install-recommends ca-certificates git cargo rustc dpkg-dev debhelper cmake ninja-build xz-utils >/dev/null
        # 源码目录是只读挂载,所有者和容器里的用户不同:只对这个进程放行 git 的 safe.directory 检查。
        export GIT_CONFIG_COUNT=1 GIT_CONFIG_KEY_0=safe.directory GIT_CONFIG_VALUE_0=/src
        work=$(mktemp -d)
        name=pinshuo-$VERSION

        if [ -z "$HAVE_ORIG" ]; then
            # 源码(git 跟踪的文件)加 cargo vendor 的结果,一起做成 orig;排序、时间戳为 0,同样的输入得到同样的 tar。
            /src/packaging/make-source.sh --version "$VERSION" --outdir "$work/mk" >/dev/null
            tar -xzf "$work/mk/$name.tar.gz" -C "$work"
            tar -xJf "$work/mk/$name-vendor.tar.xz" -C "$work/$name"
            tar -C "$work" --owner=0 --group=0 --numeric-owner --sort=name --mtime=@0 -cf - "$name" | xz -9e -T1 >"/out/pinshuo_$VERSION.orig.tar.xz"
            rm -rf "$work/$name" "$work/mk"
        fi
        ls -l "/out/pinshuo_$VERSION.orig.tar.xz"

        maint=${CHANGED_BY:-$(sed -n "s/^Maintainer: //p" /src/packaging/deb/debian/control)}
        for s in $SERIES; do
            ver=$VERSION-1~$s$REVISION
            rm -rf "$work/$name"
            tar -xJf "/out/pinshuo_$VERSION.orig.tar.xz" -C "$work"
            # dpkg-source 在源码目录的上一级找 orig。
            cp "/out/pinshuo_$VERSION.orig.tar.xz" "$work/"
            cp -r /src/packaging/deb/debian "$work/$name/debian"
            cd "$work/$name"
            # Launchpad 的构建要用 Ubuntu 的 cargo:只在这份副本里加进 Build-Depends。
            sed -i "s/^Build-Depends: /Build-Depends: cargo (>= 1.92),\n               /" debian/control
            grep -q "cargo (>= 1.92)" debian/control
            # changelog 只留这一次上传的一条;目标系列写在发行版一栏。
            {
                echo "pinshuo ($ver) $s; urgency=medium"
                echo
                echo "  * Pinshuo $VERSION, built for Ubuntu $s from the upstream release."
                echo "  * The source package carries the cargo dependencies (vendor/) because the"
                echo "    build has no network access."
                echo
                echo " -- $maint  $(date -R -u)"
            } >debian/changelog
            # -d:不检查构建依赖(这里只做源码包);-sa:一定带上 orig;-us -uc:不签名,由 upload-ppa 签。
            dpkg-buildpackage -S -d -sa -us -uc >"$work/build-$s.log" 2>&1 || { tail -40 "$work/build-$s.log"; exit 1; }
            cd "$work"
            cp pinshuo_"$ver".dsc pinshuo_"$ver".debian.tar.xz pinshuo_"$ver"_source.changes pinshuo_"$ver"_source.buildinfo /out/
            echo "built source package for $s: pinshuo_$ver"
        done
    '
ls -l "$outdir"
