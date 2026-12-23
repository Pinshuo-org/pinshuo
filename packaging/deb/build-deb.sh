#!/bin/bash
# Build the eight debs in a Debian 13 container (fcitx5 and IBus each have three: common, pinyin, voice; plus pinshuo-ui and pinshuo-services), check them, then install and remove them.
# The host only needs podman; the container needs the network (rustup, cargo dependencies).
#
#   packaging/deb/build-deb.sh [--version X.Y.Z] [--revision N]
#
# The version defaults to the latest tag vX.Y.Z, or 0.1.0 when there is no tag. Output: packaging/dist/deb/*.deb.
# Why build on Debian 13: fcitx5 needs 5.1.9 or newer (Ubuntu 24.04 only has 5.1.7, which does not compile); Debian 13 has 5.1.12;
# its glibc (2.41) also decides that the debs install on Debian 13 and later, and on Ubuntu 25.04 and later.
# These packages use the same names as the CMake/CPack debs (the ones checked by frontends/*/tests/package-deb.sh),
# but here they go through the debian/ source package flow (dpkg-buildpackage), the same as the PPA build.
# The same script runs in CI (.github/workflows/release.yml).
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
    qt6-base-dev qt6-declarative-dev qt6-declarative-dev-tools qt6-wayland-dev libgl-dev libxkbcommon-dev liblayershellqtinterface-dev libwayland-dev librime-dev \
    fakeroot ca-certificates curl fcitx5 ibus dbus dbus-daemon systemd >/dev/null
# Stable Rust: the distribution's own is too old (tonic's dependencies need a newer compiler; glib-rs needs 1.92 or newer).
# Downloads occasionally time out: retry a few times, and leave the reason when it fails.
for try in 1 2 3 4; do
    curl -fsSL https://sh.rustup.rs | sh -s -- -y --profile minimal --default-toolchain stable >/tmp/rustup.log 2>&1 && break
    tail -5 /tmp/rustup.log; [ "$try" = 4 ] && { echo "FAIL rustup install"; exit 1; }
    sleep 5
done
. /root/.cargo/env
# The child processes of dpkg-buildpackage and debhelper do not always carry HOME: the rustup and cargo locations are fixed explicitly.
export RUSTUP_HOME=/root/.rustup CARGO_HOME=/root/.cargo
rustc --version

mkdir /build && cd /build
tar -xzf /dist/pinshuo-$VERSION.tar.gz
cd pinshuo-$VERSION
cp -r /debian debian
# Replace the first line of the changelog with this version; the date is now.
sed -i "1s/.*/pinshuo ($VERSION-$REVISION) unstable; urgency=medium/; \$s/^ -- .*/ -- Pinshuo-org <noreply@pinshuo.hagicode.com>  $(date -R)/" debian/changelog
dpkg-buildpackage -b -uc -us >/tmp/build.log 2>&1 || { tail -60 /tmp/build.log; exit 1; }
grep -E "dpkg-shlibdeps|warning" /tmp/build.log | head -10 || true
cd ..
ls -l *.deb
[ "$(ls -1 *.deb | wc -l)" = 8 ] && echo "PASS exactly eight packages" || { echo "FAIL expected eight .deb files"; exit 1; }
cp pinshuo-*.deb /dist/deb/

triplet=$(dpkg-architecture -qDEB_HOST_MULTIARCH)
V=$VERSION-$REVISION
LIB=/usr/lib/$triplet/fcitx5
FDATA=/usr/share/fcitx5
IBUS_COMP=/usr/share/ibus/component
ICONS=/usr/share/icons/hicolor/scalable/apps

# Check one package: the file list is exactly the expected one (the .gz suffix does not count, since dh_compress compresses large documents), and there is no gRPC/protobuf dependency.
check_deb() {  # <package name> <expected files...>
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
SVC=/usr/libexec/pinshuo
UNITS=/usr/lib/systemd/user
check_deb pinshuo-services $SVC/pinshuo-gateway $SVC/pinshuo-backend-wanxiang $SVC/pinshuo-init $SVC/pinshuo-healthcheck \
    $UNITS/pinshuo-gateway.service $UNITS/pinshuo-wanxiang.service
svc_deps=$(dpkg-deb -f pinshuo-services_*.deb Depends)
for d in librime1 librime-plugin-lua librime-plugin-octagram; do
    echo "$svc_deps" | grep -q "$d" && echo "PASS pinshuo-services depends on $d" || { echo "FAIL pinshuo-services does not depend on $d: $svc_deps"; exit 1; }
done
! echo "$svc_deps" | grep -Eq "pinshuo-|qt6|libqt|fcitx5|ibus" && echo "PASS pinshuo-services depends on no frontend, Qt or input method framework" || { echo "FAIL pinshuo-services dependency: $svc_deps"; exit 1; }
# The user units must not be enabled for everyone at install time (debian/rules turns dh_installsystemduser off).
! dpkg-deb --ctrl-tarfile pinshuo-services_*.deb | tar -xO 2>/dev/null | grep -q "deb-systemd-helper" && echo "PASS pinshuo-services enables nothing at install time" || { echo "FAIL pinshuo-services maintainer scripts touch systemd"; exit 1; }

for f in fcitx5 ibus; do
    for c in pinyin voice; do
        dpkg-deb -f pinshuo-${f}-${c}_*.deb Depends | grep -q "pinshuo-$f-common (= $V)" && echo "PASS pinshuo-$f-$c depends on the same version of common" \
            || { echo "FAIL pinshuo-$f-$c does not depend on common (= $V)"; exit 1; }
        dpkg-deb -f pinshuo-${f}-${c}_*.deb Suggests | grep -q "^pinshuo-ui$" && echo "PASS pinshuo-$f-$c suggests pinshuo-ui" || { echo "FAIL suggests"; exit 1; }
    done
done
dpkg-deb -f pinshuo-ibus-common_*.deb Depends | grep -Eq "(^|, )ibus(,|$)" && echo "PASS pinshuo-ibus-common depends on ibus"
dpkg-deb -f pinshuo-ui_*.deb Depends | grep -q "layer-shell-qt" && echo "PASS pinshuo-ui depends on layer-shell-qt"

# A missing dependency must be rejected: install voice alone without common (apt's simulated install, does not change the system).
if apt-get -s install /build/pinshuo-fcitx5-voice_*.deb >/tmp/dry.log 2>&1; then echo "FAIL voice alone was accepted"; exit 1; fi
grep -q pinshuo-fcitx5-common /tmp/dry.log && echo "PASS voice alone without common is refused"

# Voice only: only the voice files are on the system.
apt-get install -y -qq /build/pinshuo-fcitx5-common_*.deb /build/pinshuo-fcitx5-voice_*.deb >/dev/null
[ -e $LIB/libpinshuo-voice.so ] && [ ! -e $LIB/libpinshuo.so ] && echo "PASS voice only"
apt-get install -y -qq /build/pinshuo-fcitx5-pinyin_*.deb >/dev/null
apt-get remove -y -qq pinshuo-fcitx5-pinyin pinshuo-fcitx5-voice pinshuo-fcitx5-common >/dev/null
! ls $LIB/libpinshuo* >/dev/null 2>&1 && echo "PASS fcitx5 packages removed cleanly"

# All eight packages installed together (they must not conflict; pinshuo.svg is owned only by fcitx5's common).
apt-get install -y -qq /build/pinshuo-*.deb >/dev/null
core=$LIB/libpinshuo_fcitx5_core.so
nm -D --defined-only $core | grep -q " pinshuo_core_acquire\$" && echo "PASS core exports the C ABI"
! nm -D --defined-only $core | grep -q " pinshuo_test_" && echo "PASS no test hooks shipped"
eng=/usr/libexec/ibus-engine-pinshuo
for f in $LIB/libpinshuo.so $LIB/libpinshuo-voice.so $core $eng /usr/bin/pinshuo-ui $SVC/pinshuo-gateway $SVC/pinshuo-backend-wanxiang $SVC/pinshuo-init $SVC/pinshuo-healthcheck; do
    ! ldd "$f" | grep -q "not found" || { echo "FAIL unresolved library in $f"; ldd "$f"; exit 1; }
done
echo "PASS libraries resolve"
! nm -D --defined-only $eng | grep -q "pinshuo_test_" && echo "PASS engine has no test hooks"
grep -q "<exec>$eng --engine pinshuo --ibus</exec>" $IBUS_COMP/pinshuo.xml && echo "PASS component exec path"
icon=$(sed -n 's#.*<icon>\(.*\)</icon>.*#\1#p' $IBUS_COMP/pinshuo.xml)
[ -f "$icon" ] && echo "PASS component icon exists: $icon" || { echo "FAIL component icon '$icon' missing"; exit 1; }
# pinshuo-services: the backend was built with librime (build.rs quietly drops the engine without the header), the programs run, and the units are valid.
ldd $SVC/pinshuo-backend-wanxiang | grep -q "librime.so" && echo "PASS the Wanxiang backend links librime" || { echo "FAIL the Wanxiang backend does not link librime"; exit 1; }
for b in pinshuo-gateway pinshuo-backend-wanxiang; do
    $SVC/$b --help >/dev/null && echo "PASS $b --help runs" || { echo "FAIL $b --help"; exit 1; }
done
$SVC/pinshuo-init -- /usr/bin/true && ! $SVC/pinshuo-init -- /usr/bin/false && echo "PASS pinshuo-init passes on the exit code" || { echo "FAIL pinshuo-init"; exit 1; }
# The user manager that verify sets up needs a runtime directory; the container has none yet at this point.
XDG_RUNTIME_DIR=$(mktemp -d) systemd-analyze --user verify --man=no $UNITS/pinshuo-gateway.service $UNITS/pinshuo-wanxiang.service && echo "PASS the user units pass systemd-analyze verify" || { echo "FAIL systemd-analyze verify"; exit 1; }

# The real ibus-daemon recognises the two engines from the installed component files.
export HOME=/root XDG_RUNTIME_DIR=/run/user-test
mkdir -p $XDG_RUNTIME_DIR && chmod 700 $XDG_RUNTIME_DIR
dbus-uuidgen --ensure
engines=$(timeout 60 dbus-run-session -- bash -c '
    ibus-daemon --replace --panel disable --xim=false >/tmp/ibus-daemon.log 2>&1 &
    for i in $(seq 1 100); do ibus list-engine 2>/dev/null | grep -q pinshuo-voice && break; sleep 0.1; done
    ibus list-engine 2>/dev/null | grep pinshuo | awk "{print \$1}" | sort | tr "\n" " "
' || true)
[ "$engines" = "pinshuo pinshuo-voice " ] && echo "PASS ibus-daemon lists both engines" || { echo "FAIL ibus engines: '$engines'"; cat /tmp/ibus-daemon.log; exit 1; }

# The UI helper process starts (no display: the offscreen platform only prints the version); this item has not been verified on a real desktop, so failure only warns.
QT_QPA_PLATFORM=offscreen timeout 20 pinshuo-ui --version && echo "PASS pinshuo-ui --version" || echo "WARN pinshuo-ui --version failed (not fatal)"

apt-get remove -y -qq 'pinshuo-*' >/dev/null
left=$(dpkg -l 'pinshuo-*' 2>/dev/null | grep "^ii" || true)
[ -z "$left" ] && [ ! -e $eng ] && [ ! -e /usr/bin/pinshuo-ui ] && [ ! -e $SVC ] && ! ls $LIB/libpinshuo* $UNITS/pinshuo-* >/dev/null 2>&1 && echo "PASS removed cleanly"
INNER

podman run --rm --network=host --security-opt label=disable \
    -v "$dist:/dist" -v "$root/packaging/deb/debian:/debian:ro" -v "$script:/inner.sh:ro" \
    -e VERSION="$version" -e REVISION="$revision" -e DEBIAN_FRONTEND=noninteractive \
    docker.io/library/debian:trixie bash /inner.sh
ls -l "$dist/deb"
