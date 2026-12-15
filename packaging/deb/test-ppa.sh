#!/bin/bash
# 照 Launchpad 的样子验证 PPA 源码包:在干净的 Ubuntu 容器里解开 build-ppa-source.sh 生成的源码包,装构建依赖,
# 然后在"没有网络"的条件下构建(CARGO_NET_OFFLINE 让 cargo 一碰网络就失败;依赖只能来自源码包里的 vendor/),
# 检查文件清单和库,七个包一起装、让真实的 ibus-daemon 认出两个引擎、再卸。宿主只需要 podman;装构建依赖那一步要联网。
#
#   packaging/deb/test-ppa.sh [--series resolute] [--dir DIR]
#
# --dir 是 build-ppa-source.sh 的输出目录(默认 packaging/dist/ppa),里面要有 --series 对应的源码包。
# 默认的容器镜像是 ubuntu:26.04(resolute);别的系列要用 --image 指定对应的镜像。
set -euo pipefail

root=$(cd "$(dirname "$0")/../.." && pwd)
series=resolute; dir=$root/packaging/dist/ppa; image=docker.io/library/ubuntu:26.04
while [ $# -gt 0 ]; do
    case $1 in
        --series) series=${2:?}; shift 2 ;;
        --dir) dir=${2:?}; shift 2 ;;
        --image) image=${2:?}; shift 2 ;;
        *) sed -n 2,9p "$0" >&2; exit 2 ;;
    esac
done
dir=$(cd "$dir" && pwd)
shopt -s nullglob
dscs=("$dir"/pinshuo_*-1~"$series"*.dsc)
dsc=${dscs[${#dscs[@]}-1]:-}
[ -n "$dsc" ] || { echo "error: no source package for '$series' in $dir (run build-ppa-source.sh first)" >&2; exit 2; }
echo "testing $(basename "$dsc") in $image"

script=$(mktemp)
trap 'rm -f "$script"' EXIT
cat >"$script" <<'INNER'
set -euo pipefail
apt-get update -qq
apt-get install -y -qq --no-install-recommends build-essential dpkg-dev fakeroot ca-certificates dbus dbus-daemon ibus fcitx5 >/dev/null
mkdir /build && cd /build
cp /ppa/*.orig.tar.xz /ppa/*.debian.tar.xz /ppa/*.dsc . 2>/dev/null || true
dpkg-source -x "$(basename "$DSC")" src >/dev/null
cd src
# 构建依赖照源码包的 debian/control 装(含 cargo (>= 1.92) 和 Qt 6 的开发包)。
apt-get build-dep -y -qq . >/dev/null
cargo --version
test -d vendor && echo "PASS vendor/ is in the source package"
# 从这里起不再联网:cargo 要下载任何东西都会失败。
export CARGO_NET_OFFLINE=true
dpkg-buildpackage -b -uc -us >/tmp/build.log 2>&1 || { tail -60 /tmp/build.log; echo "FAIL offline build"; exit 1; }
echo "PASS built offline"
cd ..
ls -l *.deb
[ "$(ls -1 *.deb | wc -l)" = 7 ] && echo "PASS exactly seven packages" || { echo "FAIL expected seven .deb files"; exit 1; }
triplet=$(dpkg-architecture -qDEB_HOST_MULTIARCH)
for deb in ./*.deb; do
    dpkg-deb -f "$deb" Package Version Depends
    ! dpkg-deb -f "$deb" Depends | grep -Eiq "grpc|protobuf|absl" || { echo "FAIL $deb unexpected dependency"; exit 1; }
done
# Launchpad 拒收时间戳早于 1984 年的文件(真实上传里出现过 1970-01-01):包里不能有。
for deb in ./*.deb; do
    old=$(dpkg-deb -c "$deb" | awk "\$4 < \"1990-01-01\"" | head -3)
    [ -z "$old" ] || { echo "FAIL $deb has files with an old time stamp:"; echo "$old"; exit 1; }
done
echo "PASS no file time stamps before 1990"
# 先存下清单再 grep:grep -q 提前退出会让 dpkg-deb 报 Broken pipe。
has() {  # has <包名> <路径>
    local list
    list=$(dpkg-deb -c "$(ls ./$1_*.deb)")
    grep -q "$2" <<<"$list" && echo "PASS $1 has $2" || { echo "FAIL $1 lacks $2"; exit 1; }
}
has pinshuo-fcitx5-common "/usr/lib/$triplet/fcitx5/libpinshuo_fcitx5_core.so"
has pinshuo-fcitx5-pinyin "/usr/lib/$triplet/fcitx5/libpinshuo.so"
has pinshuo-fcitx5-voice "/usr/lib/$triplet/fcitx5/libpinshuo-voice.so"
has pinshuo-ibus-common "/usr/libexec/ibus-engine-pinshuo"
has pinshuo-ibus-pinyin "/usr/share/ibus/component/pinshuo.xml"
has pinshuo-ibus-voice "/usr/share/ibus/component/pinshuo-voice.xml"
has pinshuo-ui "/usr/bin/pinshuo-ui"

apt-get install -y -qq ./pinshuo-*.deb >/dev/null
for f in /usr/lib/$triplet/fcitx5/libpinshuo.so /usr/lib/$triplet/fcitx5/libpinshuo-voice.so /usr/libexec/ibus-engine-pinshuo /usr/bin/pinshuo-ui; do
    ! ldd "$f" | grep -q "not found" || { echo "FAIL unresolved library in $f"; ldd "$f"; exit 1; }
done
echo "PASS libraries resolve"
export HOME=/root XDG_RUNTIME_DIR=/run/user-test
mkdir -p $XDG_RUNTIME_DIR && chmod 700 $XDG_RUNTIME_DIR
dbus-uuidgen --ensure
engines=$(timeout 60 dbus-run-session -- bash -c '
    ibus-daemon --replace --panel disable --xim=false >/tmp/ibus-daemon.log 2>&1 &
    for i in $(seq 1 100); do ibus list-engine 2>/dev/null | grep -q pinshuo-voice && break; sleep 0.1; done
    ibus list-engine 2>/dev/null | grep pinshuo | awk "{print \$1}" | sort | tr "\n" " "
' || true)
[ "$engines" = "pinshuo pinshuo-voice " ] && echo "PASS ibus-daemon lists both engines" || { echo "FAIL ibus engines: '$engines'"; cat /tmp/ibus-daemon.log; exit 1; }
apt-get remove -y -qq 'pinshuo-*' >/dev/null
left=$(dpkg -l 'pinshuo-*' 2>/dev/null | grep "^ii" || true)
[ -z "$left" ] && [ ! -e /usr/libexec/ibus-engine-pinshuo ] && [ ! -e /usr/bin/pinshuo-ui ] && echo "PASS removed cleanly"
INNER

podman run --rm --network=host --security-opt label=disable \
    -v "$dir:/ppa:ro" -v "$script:/inner.sh:ro" -e DSC="/ppa/$(basename "$dsc")" -e DEBIAN_FRONTEND=noninteractive \
    "$image" bash /inner.sh
