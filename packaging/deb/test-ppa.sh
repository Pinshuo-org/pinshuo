#!/bin/bash
# Verify the PPA source package the way Launchpad does: in a clean Ubuntu container, unpack the source package from build-ppa-source.sh, install the build dependencies,
# then build with no network access (CARGO_NET_OFFLINE makes cargo fail on any network use; the dependencies can only come from vendor/ in the source package),
# check the file list and libraries, install the eight packages together, let the real ibus-daemon recognise the two engines, check the programs and user units of pinshuo-services, then remove them. The host only needs podman; installing the build dependencies needs the network.
#
#   packaging/deb/test-ppa.sh [--series resolute] [--dir DIR]
#
# --dir is the output directory of build-ppa-source.sh (default packaging/dist/ppa); it must contain the source package for --series.
# The default container image is ubuntu:26.04 (resolute); for other series, use --image to name the matching image.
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
apt-get install -y -qq --no-install-recommends build-essential dpkg-dev fakeroot ca-certificates dbus dbus-daemon ibus fcitx5 systemd >/dev/null
mkdir /build && cd /build
cp /ppa/*.orig.tar.xz /ppa/*.debian.tar.xz /ppa/*.dsc . 2>/dev/null || true
dpkg-source -x "$(basename "$DSC")" src >/dev/null
cd src
# Build dependencies are installed from the source package's debian/control (including cargo (>= 1.92) and the Qt 6 development packages).
apt-get build-dep -y -qq . >/dev/null
cargo --version
test -d vendor && echo "PASS vendor/ is in the source package"
# No network access from here on: any download by cargo will fail.
export CARGO_NET_OFFLINE=true
dpkg-buildpackage -b -uc -us >/tmp/build.log 2>&1 || { tail -60 /tmp/build.log; echo "FAIL offline build"; exit 1; }
echo "PASS built offline"
cd ..
ls -l *.deb
[ "$(ls -1 *.deb | wc -l)" = 8 ] && echo "PASS exactly eight packages" || { echo "FAIL expected eight .deb files"; exit 1; }
triplet=$(dpkg-architecture -qDEB_HOST_MULTIARCH)
for deb in ./*.deb; do
    dpkg-deb -f "$deb" Package Version Depends
    ! dpkg-deb -f "$deb" Depends | grep -Eiq "grpc|protobuf|absl" || { echo "FAIL $deb unexpected dependency"; exit 1; }
done
# Launchpad rejects files with timestamps earlier than 1984 (1970-01-01 has appeared in real uploads): none may be in the package.
for deb in ./*.deb; do
    old=$(dpkg-deb -c "$deb" | awk "\$4 < \"1990-01-01\"" | head -3)
    [ -z "$old" ] || { echo "FAIL $deb has files with an old time stamp:"; echo "$old"; exit 1; }
done
echo "PASS no file time stamps before 1990"
# Save the list first and then grep: grep -q exiting early would make dpkg-deb report Broken pipe.
has() {  # has <package name> <path>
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
SVC_BINS="pinshuo-gateway pinshuo-backend-wanxiang pinshuo-init pinshuo-healthcheck"
for b in $SVC_BINS; do has pinshuo-services "/usr/libexec/pinshuo/$b"; done
has pinshuo-services "/usr/lib/systemd/user/pinshuo-gateway.service"
has pinshuo-services "/usr/lib/systemd/user/pinshuo-wanxiang.service"
deps=$(dpkg-deb -f "$(ls ./pinshuo-services_*.deb)" Depends)
for d in librime1 librime-plugin-lua librime-plugin-octagram; do
    grep -q "$d" <<<"$deps" && echo "PASS pinshuo-services depends on $d" || { echo "FAIL pinshuo-services lacks $d: $deps"; exit 1; }
done

apt-get install -y -qq ./pinshuo-*.deb >/dev/null
for f in /usr/lib/$triplet/fcitx5/libpinshuo.so /usr/lib/$triplet/fcitx5/libpinshuo-voice.so /usr/libexec/ibus-engine-pinshuo /usr/bin/pinshuo-ui $(printf "/usr/libexec/pinshuo/%s " $SVC_BINS); do
    ! ldd "$f" | grep -q "not found" || { echo "FAIL unresolved library in $f"; ldd "$f"; exit 1; }
done
echo "PASS libraries resolve"
# Without the header the Wanxiang build.rs quietly builds a backend with no engine; the link to librime shows the engine is in.
ldd /usr/libexec/pinshuo/pinshuo-backend-wanxiang | grep -q "librime[.]so" && echo "PASS the Wanxiang backend links librime" || { echo "FAIL the Wanxiang backend does not link librime"; exit 1; }
/usr/libexec/pinshuo/pinshuo-gateway --help >/dev/null && /usr/libexec/pinshuo/pinshuo-backend-wanxiang --help >/dev/null && echo "PASS the services programs run" || { echo "FAIL a services program does not run"; exit 1; }
XDG_RUNTIME_DIR=$(mktemp -d) systemd-analyze --user verify --man=no /usr/lib/systemd/user/pinshuo-gateway.service /usr/lib/systemd/user/pinshuo-wanxiang.service && echo "PASS the user units pass systemd-analyze verify" || { echo "FAIL systemd-analyze verify"; exit 1; }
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
[ -z "$left" ] && [ ! -e /usr/libexec/ibus-engine-pinshuo ] && [ ! -e /usr/bin/pinshuo-ui ] && [ ! -e /usr/libexec/pinshuo ] && [ ! -e /usr/lib/systemd/user/pinshuo-gateway.service ] && echo "PASS removed cleanly"
INNER

podman run --rm --network=host --security-opt label=disable \
    -v "$dir:/ppa:ro" -v "$script:/inner.sh:ro" -e DSC="/ppa/$(basename "$dsc")" -e DEBIAN_FRONTEND=noninteractive \
    "$image" bash /inner.sh
