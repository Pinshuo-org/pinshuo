#!/bin/bash
# 在 Debian 13 容器里构建七个 deb(fcitx5、IBus 各三个:common、pinyin、voice,加 pinshuo-ui),检查,并装、卸一遍。
# 宿主只需要 podman;容器要联网(rustup、cargo 依赖)。
#
#   packaging/deb/build-deb.sh [--version X.Y.Z] [--revision N]
#
# 版本默认取自最近的标签 vX.Y.Z,没有标签时是 0.1.0。产物:packaging/dist/deb/*.deb。
# 为什么在 Debian 13 上构建:fcitx5 要 5.1.9 以上(Ubuntu 24.04 只有 5.1.7,编不过),Debian 13 是 5.1.12;
# 它的 glibc(2.41)也决定了 deb 装得上 Debian 13 及以后、Ubuntu 25.04 及以后。
# 这些包和 CMake/CPack 出的 deb(frontends/*/tests/package-deb.sh 检查的那些)是同一套名字,
# 区别是这里走 debian/ 源码包的流程(dpkg-buildpackage),和 PPA 的构建同源。
# 同一个脚本在 CI 里跑(.github/workflows/release.yml)。
set -euo pipefail

root=$(cd "$(dirname "$0")/../.." && pwd)
version=""
revision=1
while [ $# -gt 0 ]; do
    case $1 in
        --version) version=${2:?}; shift 2 ;;
        --revision) revision=${2:?}; shift 2 ;;
        *) echo "usage: $0 [--version X.Y.Z] [--revision N]" >&2; exit 2 ;;
    esac
done
[ -n "$version" ] || version=$(git -C "$root" describe --tags --match 'v[0-9]*' --abbrev=0 2>/dev/null | sed 's/^v//' || true)
version=${version:-0.1.0}

dist=$root/packaging/dist
rm -rf "$dist/deb"
mkdir -p "$dist/deb"
"$root/packaging/make-source.sh" --version "$version" --outdir "$dist" >/dev/null

script=$(mktemp)
trap 'rm -f "$script"' EXIT
cat >"$script" <<'INNER'
set -euo pipefail
apt-get update -qq
apt-get install -y -qq --no-install-recommends build-essential debhelper cmake ninja-build pkg-config \
    libfcitx5core-dev libibus-1.0-dev libglib2.0-dev \
    qt6-base-dev qt6-declarative-dev qt6-declarative-dev-tools qt6-wayland-dev libgl-dev libxkbcommon-dev liblayershellqtinterface-dev libwayland-dev \
    fakeroot ca-certificates curl fcitx5 ibus dbus dbus-daemon >/dev/null
# 稳定版 Rust:发行版自带的太旧(tonic 的依赖要新编译器,glib-rs 要 1.92 以上)。
# 下载偶尔超时:重试几次,失败时留下原因。
for try in 1 2 3 4; do
    curl -fsSL https://sh.rustup.rs | sh -s -- -y --profile minimal --default-toolchain stable >/tmp/rustup.log 2>&1 && break
    tail -5 /tmp/rustup.log; [ "$try" = 4 ] && { echo "FAIL rustup install"; exit 1; }
    sleep 5
done
. /root/.cargo/env
# dpkg-buildpackage 和 debhelper 的子进程不一定带着 HOME:把 rustup 和 cargo 的位置写死。
export RUSTUP_HOME=/root/.rustup CARGO_HOME=/root/.cargo
rustc --version

mkdir /build && cd /build
tar -xzf /dist/pinshuo-$VERSION.tar.gz
cd pinshuo-$VERSION
cp -r /debian debian
# changelog 的第一行换成这次的版本;日期取现在。
sed -i "1s/.*/pinshuo ($VERSION-$REVISION) unstable; urgency=medium/; \$s/^ -- .*/ -- Pinshuo-org <noreply@pinshuo.hagicode.com>  $(date -R)/" debian/changelog
dpkg-buildpackage -b -uc -us >/tmp/build.log 2>&1 || { tail -60 /tmp/build.log; exit 1; }
grep -E "dpkg-shlibdeps|warning" /tmp/build.log | head -10 || true
cd ..
ls -l *.deb
[ "$(ls -1 *.deb | wc -l)" = 7 ] && echo "PASS exactly seven packages" || { echo "FAIL expected seven .deb files"; exit 1; }
cp pinshuo-*.deb /dist/deb/

triplet=$(dpkg-architecture -qDEB_HOST_MULTIARCH)
V=$VERSION-$REVISION
LIB=/usr/lib/$triplet/fcitx5
FDATA=/usr/share/fcitx5
IBUS_COMP=/usr/share/ibus/component
ICONS=/usr/share/icons/hicolor/scalable/apps

# 检查一个包:文件清单恰好是期望的(.gz 后缀不计,大文档会被 dh_compress 压缩)、没有 gRPC/protobuf 依赖。
check_deb() {  # <包名> <期望的文件...>
    local pkg=$1; shift
    local deb have want
    deb=$(ls /build/${pkg}_*.deb)
    echo "--- $pkg"; dpkg-deb -f "$deb" Package Version Depends Suggests
    want=$(printf "%s\n" "$@" /usr/share/doc/$pkg/copyright | sort)
    have=$(dpkg-deb -c "$deb" | awk "{print \$6}" | sed "s|^\./|/|; s|[.]gz\$||" | grep -v "/\$" | grep -v "/usr/share/doc/$pkg/changelog" | sort)
    [ "$want" = "$have" ] && echo "PASS $pkg file list" || { echo "FAIL $pkg file list differs"; diff <(echo "$want") <(echo "$have"); exit 1; }
    [ "$(dpkg-deb -f "$deb" Version)" = "$V" ] && echo "PASS $pkg version $V" || { echo "FAIL $pkg version"; exit 1; }
    ! dpkg-deb -f "$deb" Depends | grep -Eiq "grpc|protobuf|absl" || { echo "FAIL $pkg unexpected dependency"; exit 1; }
}
check_deb pinshuo-fcitx5-common $LIB/libpinshuo_fcitx5_core.so $ICONS/pinshuo.svg /usr/share/doc/pinshuo-fcitx5-common/NOTICE
check_deb pinshuo-fcitx5-pinyin $LIB/libpinshuo.so $FDATA/addon/pinshuo.conf $FDATA/inputmethod/pinshuo.conf
check_deb pinshuo-fcitx5-voice $LIB/libpinshuo-voice.so $FDATA/addon/pinshuo-voice.conf
check_deb pinshuo-ibus-common /usr/libexec/ibus-engine-pinshuo $ICONS/ibus-pinshuo.svg /usr/share/doc/pinshuo-ibus-common/NOTICE
check_deb pinshuo-ibus-pinyin $IBUS_COMP/pinshuo.xml
check_deb pinshuo-ibus-voice $IBUS_COMP/pinshuo-voice.xml
check_deb pinshuo-ui /usr/bin/pinshuo-ui $ICONS/pinshuo-ui.svg /usr/share/applications/pinshuo-ui.desktop \
    /usr/share/doc/pinshuo-ui/LICENSE /usr/share/doc/pinshuo-ui/NOTICE /usr/share/doc/pinshuo-ui/THIRD-PARTY-NOTICES.md

for f in fcitx5 ibus; do
    for c in pinyin voice; do
        dpkg-deb -f pinshuo-${f}-${c}_*.deb Depends | grep -q "pinshuo-$f-common (= $V)" && echo "PASS pinshuo-$f-$c depends on the same version of common" \
            || { echo "FAIL pinshuo-$f-$c does not depend on common (= $V)"; exit 1; }
        dpkg-deb -f pinshuo-${f}-${c}_*.deb Suggests | grep -q "^pinshuo-ui$" && echo "PASS pinshuo-$f-$c suggests pinshuo-ui" || { echo "FAIL suggests"; exit 1; }
    done
done
dpkg-deb -f pinshuo-ibus-common_*.deb Depends | grep -Eq "(^|, )ibus(,|$)" && echo "PASS pinshuo-ibus-common depends on ibus"
dpkg-deb -f pinshuo-ui_*.deb Depends | grep -q "layer-shell-qt" && echo "PASS pinshuo-ui depends on layer-shell-qt"

# 缺依赖要被拒绝:单装 voice 而不装 common(apt 的模拟安装,不改系统)。
if apt-get -s install /build/pinshuo-fcitx5-voice_*.deb >/tmp/dry.log 2>&1; then echo "FAIL voice alone was accepted"; exit 1; fi
grep -q pinshuo-fcitx5-common /tmp/dry.log && echo "PASS voice alone without common is refused"

# 只装语音:只有语音的文件在系统里。
apt-get install -y -qq /build/pinshuo-fcitx5-common_*.deb /build/pinshuo-fcitx5-voice_*.deb >/dev/null
[ -e $LIB/libpinshuo-voice.so ] && [ ! -e $LIB/libpinshuo.so ] && echo "PASS voice only"
apt-get install -y -qq /build/pinshuo-fcitx5-pinyin_*.deb >/dev/null
apt-get remove -y -qq pinshuo-fcitx5-pinyin pinshuo-fcitx5-voice pinshuo-fcitx5-common >/dev/null
! ls $LIB/libpinshuo* >/dev/null 2>&1 && echo "PASS fcitx5 packages removed cleanly"

# 七个包一起装(同时装不能冲突;pinshuo.svg 只有 fcitx5 的 common 拥有)。
apt-get install -y -qq /build/pinshuo-*.deb >/dev/null
core=$LIB/libpinshuo_fcitx5_core.so
nm -D --defined-only $core | grep -q " pinshuo_core_acquire\$" && echo "PASS core exports the C ABI"
! nm -D --defined-only $core | grep -q " pinshuo_test_" && echo "PASS no test hooks shipped"
eng=/usr/libexec/ibus-engine-pinshuo
for f in $LIB/libpinshuo.so $LIB/libpinshuo-voice.so $core $eng /usr/bin/pinshuo-ui; do
    ! ldd "$f" | grep -q "not found" || { echo "FAIL unresolved library in $f"; ldd "$f"; exit 1; }
done
echo "PASS libraries resolve"
! nm -D --defined-only $eng | grep -q "pinshuo_test_" && echo "PASS engine has no test hooks"
grep -q "<exec>$eng --engine pinshuo --ibus</exec>" $IBUS_COMP/pinshuo.xml && echo "PASS component exec path"
icon=$(sed -n 's#.*<icon>\(.*\)</icon>.*#\1#p' $IBUS_COMP/pinshuo.xml)
[ -f "$icon" ] && echo "PASS component icon exists: $icon" || { echo "FAIL component icon '$icon' missing"; exit 1; }

# 真实的 ibus-daemon 按装好的组件文件认出两个引擎。
export HOME=/root XDG_RUNTIME_DIR=/run/user-test
mkdir -p $XDG_RUNTIME_DIR && chmod 700 $XDG_RUNTIME_DIR
dbus-uuidgen --ensure
engines=$(timeout 60 dbus-run-session -- bash -c '
    ibus-daemon --replace --panel disable --xim=false >/tmp/ibus-daemon.log 2>&1 &
    for i in $(seq 1 100); do ibus list-engine 2>/dev/null | grep -q pinshuo-voice && break; sleep 0.1; done
    ibus list-engine 2>/dev/null | grep pinshuo | awk "{print \$1}" | sort | tr "\n" " "
' || true)
[ "$engines" = "pinshuo pinshuo-voice " ] && echo "PASS ibus-daemon lists both engines" || { echo "FAIL ibus engines: '$engines'"; cat /tmp/ibus-daemon.log; exit 1; }

# 界面辅助进程能起来(没有显示器:用 offscreen 平台只打印版本);这一项没有在真实桌面上验证过,失败只警告。
QT_QPA_PLATFORM=offscreen timeout 20 pinshuo-ui --version && echo "PASS pinshuo-ui --version" || echo "WARN pinshuo-ui --version failed (not fatal)"

apt-get remove -y -qq 'pinshuo-*' >/dev/null
left=$(dpkg -l 'pinshuo-*' 2>/dev/null | grep "^ii" || true)
[ -z "$left" ] && [ ! -e $eng ] && [ ! -e /usr/bin/pinshuo-ui ] && ! ls $LIB/libpinshuo* >/dev/null 2>&1 && echo "PASS removed cleanly"
INNER

podman run --rm --network=host --security-opt label=disable \
    -v "$dist:/dist" -v "$root/packaging/deb/debian:/debian:ro" -v "$script:/inner.sh:ro" \
    -e VERSION="$version" -e REVISION="$revision" -e DEBIAN_FRONTEND=noninteractive \
    docker.io/library/debian:trixie bash /inner.sh
ls -l "$dist/deb"
