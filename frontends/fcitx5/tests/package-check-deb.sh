#!/bin/bash
# Runs in a Debian container (package-deb.sh calls it twice):
#   build   (network)  cmake configure Release without test hooks, cmake --build (cargo downloads crates to build the Rust core), cpack -G DEB produces three DEBs.
#   check   (no network) checks what each package contains and depends on, installs the packages into the system as "voice only", "pinyin only" and "both",
#                   runs the test programs against the installed files (load-harness, pinyin-harness, voice-shell-harness, --installed), and finally uninstalls and confirms nothing is left.
# Source is at /src (read-only), the build is at /work/pkg, and the crate cache is at /cache/cargo.
# Matches the RPM checks (tests/package-check.sh) item by item. Test packages are unsigned (released packages must be signed).
# Does not use set -e: each failing check is recorded and execution continues, with a summary at the end.
set -uo pipefail

if [ "${1:-}" = build ]; then
    # Test hooks off: the released core library does not export pinshuo_test_*. The test programs are still built, to load the installed files.
    cmake -S /src/frontends/fcitx5 -B /work/pkg -G Ninja -DCMAKE_BUILD_TYPE=Release -DCMAKE_INSTALL_PREFIX=/usr \
        -DPINSHUO_BUILD_TESTS=ON -DPINSHUO_TEST_HOOKS=OFF \
        -DPINSHUO_PACKAGE_MAINTAINER="Pinshuo test build <test@invalid>" >/work/cmake.log 2>&1 || { tail -30 /work/cmake.log; echo "FAIL cmake"; exit 1; }
    cmake --build /work/pkg --parallel >/work/build.log 2>&1 || { tail -40 /work/build.log; echo "FAIL build"; exit 1; }
    (cd /work/pkg && rm -f ./*.deb && cpack -G DEB >/work/cpack.log 2>&1) || { tail -40 /work/cpack.log; echo "FAIL cpack"; exit 1; }
    echo "package: built"
    dpkg-deb -f /work/pkg/pinshuo-fcitx5-common_0.1.0-1_$(dpkg --print-architecture).deb Depends | sed "s/^/  common depends: /"
    exit 0
fi
[ "${1:-}" = check ] || { echo "usage: package-check-deb.sh build|check" >&2; exit 2; }

failed=0
check() { # check <0 means pass> <description>
    if [ "$1" -eq 0 ]; then echo "PASS $2"; else echo "FAIL $2"; failed=$((failed + 1)); fi
}
files_of() { # files_of <deb>: files in the package (not directories), absolute paths
    dpkg-deb --fsys-tarfile "$1" | tar -t | sed 's#^\./#/#' | grep -v '/$' | sort
}
same_list() { # same_list <deb> <expected file list (newline-separated)>
    local actual expected
    actual=$(files_of "$1")
    expected=$(printf '%s\n' "$2" | sort)
    if [ "$actual" = "$expected" ]; then return 0; fi
    echo "--- expected"; echo "$expected"; echo "--- actual"; echo "$actual"
    return 1
}
field() { dpkg-deb -f "$1" "$2"; } # field <deb> <field>
no_missing_libs() {
    local bad=0 missing
    for f in "$@"; do
        # Capture the output first, then test it: with grep -q in a pipe, an early exit makes ldd get SIGPIPE, and under pipefail the test result would be inverted.
        missing=$(ldd "$f" | grep "not found" || true)
        if [ -n "$missing" ]; then echo "$missing"; bad=1; fi
    done
    return $bad
}

cd /work/pkg || { echo "FAIL no build tree at /work/pkg (run the build step first)"; exit 1; }
ARCH=$(dpkg --print-architecture)
MA=$(dpkg-architecture -qDEB_HOST_MULTIARCH)
V=0.1.0-1
P=pinshuo-fcitx5
COMMON=$(ls $P-common_${V}_$ARCH.deb)
PINYIN=$(ls $P-pinyin_${V}_$ARCH.deb)
VOICE=$(ls $P-voice_${V}_$ARCH.deb)
check $([ "$(ls -1 *.deb | wc -l)" -eq 3 ]; echo $?) "exactly three packages: common, pinyin, voice"

for p in "$PINYIN" "$VOICE"; do
    field "$p" Depends | grep "$P-common (= $V)" >/dev/null; check $? "$p depends on the same version of common"
done
! field "$VOICE" Depends | grep "$P-pinyin" >/dev/null; check $? "voice does not depend on pinyin"
! field "$PINYIN" Depends | grep "$P-voice" >/dev/null; check $? "pinyin does not depend on voice"
field "$VOICE" Suggests | grep "^pinshuo-ui$" >/dev/null; check $? "voice suggests the pinshuo-ui helper"
field "$PINYIN" Suggests | grep "^pinshuo-ui$" >/dev/null; check $? "pinyin suggests the pinshuo-ui helper (the candidate card)"
field "$COMMON" Maintainer | grep "test@invalid" >/dev/null; check $? "the maintainer comes from the build, not from the repository"
! field "$COMMON" Depends | grep -E "libgrpc|libprotobuf|libabsl" >/dev/null; check $? "common depends on no gRPC, protobuf or abseil (they live statically inside the Rust core)"
! field "$PINYIN" Depends | grep -E "libgrpc|libprotobuf|libabsl" >/dev/null; check $? "pinyin depends on no gRPC, protobuf or abseil"
! field "$VOICE" Depends | grep -E "libgrpc|libprotobuf|libabsl" >/dev/null; check $? "voice depends on no gRPC, protobuf or abseil"
! field "$COMMON" Depends | grep -E "libstdc\+\+" >/dev/null; check $? "the core (Rust) needs no libstdc++; only the C++ shell libraries do"
! field "$COMMON" Depends | grep -E "fcitx5" >/dev/null; check $? "the core requires nothing of fcitx5 (it only speaks the C ABI)"
field "$PINYIN" Depends | grep -i "libfcitx5" >/dev/null; check $? "pinyin depends on the fcitx5 libraries (computed from the ELF by dpkg-shlibdeps)"
! nm -D --defined-only /work/pkg/cargo/release/libpinshuo_fcitx5_core.so | grep -E " pinshuo_test_" >/dev/null; check $? "the shipped core exports no pinshuo_test_* hook"
nm -D --defined-only /work/pkg/cargo/release/libpinshuo_fcitx5_core.so | grep -E " pinshuo_core_acquire$" >/dev/null; check $? "the shipped core exports the C ABI (pinshuo_core_acquire)"
readelf -d /work/pkg/cargo/release/libpinshuo_fcitx5_core.so | grep -E "SONAME.*libpinshuo_fcitx5_core.so" >/dev/null; check $? "the core's soname is libpinshuo_fcitx5_core.so"
readelf -d /work/pkg/cargo/release/libpinshuo_fcitx5_core.so | grep -E "FLAGS.*NODELETE" >/dev/null; check $? "the core is linked -z nodelete (it is never unloaded under a running tokio runtime)"

LIB=/usr/lib/$MA/fcitx5
DATA=/usr/share/fcitx5
ICON=/usr/share/icons/hicolor/scalable/apps/pinshuo.svg
same_list "$COMMON" "$LIB/libpinshuo_fcitx5_core.so
$ICON"; check $? "common holds the core library and the icon the input method names"
same_list "$PINYIN" "$LIB/libpinshuo.so
$DATA/addon/pinshuo.conf
$DATA/inputmethod/pinshuo.conf"; check $? "pinyin holds the pinyin addon and its two conf files, nothing of voice"
same_list "$VOICE" "$LIB/libpinshuo-voice.so
$DATA/addon/pinshuo-voice.conf"; check $? "voice holds the voice addon and its conf file, nothing of pinyin"

# Missing dependencies must be rejected: voice installed without common. dpkg does not check dependencies, so use apt's simulated install (it resolves dependencies for local packages without changing the system).
apt-get -s install "./$VOICE" >/work/dry.log 2>&1; rc=$?
check $([ $rc -ne 0 ]; echo $?) "voice alone without common is refused (apt cannot satisfy its dependency)"
grep "$P-common" /work/dry.log >/dev/null; check $? "and the refusal names the missing common package"

run_harness() { # run_harness <binary> <scenario>
    echo "== $1 $2 (against the installed files)"
    timeout 120 "/work/pkg/$1" "$2" /work/pkg --installed
}

echo "=== install common + voice only"
dpkg -i "$COMMON" "$VOICE" >/work/install.log 2>&1; check $? "dpkg installs common + voice"
[ -f $LIB/libpinshuo-voice.so ] && [ ! -e $LIB/libpinshuo.so ] && [ ! -e $DATA/inputmethod/pinshuo.conf ]; check $? "only the voice side is on the system"
no_missing_libs $LIB/libpinshuo-voice.so $LIB/libpinshuo_fcitx5_core.so; check $? "installed voice addon and core resolve all their libraries"
ldd $LIB/libpinshuo-voice.so | grep "libpinshuo_fcitx5_core.so => $LIB/libpinshuo_fcitx5_core.so" >/dev/null; check $? "the voice addon finds the installed core next to it"
run_harness load-harness voice-only; check $? "voice-only: the installed voice addon loads with no pinyin addon present"
dpkg --verify "$P-common" "$P-voice"; check $? "dpkg --verify: installed files match the packages"

echo "=== add pinyin"
dpkg -i "$PINYIN" >/work/install.log 2>&1; check $? "dpkg installs pinyin"
no_missing_libs $LIB/libpinshuo.so; check $? "installed pinyin addon resolves all its libraries"
run_harness pinyin-harness composing; check $? "the installed pinyin addon composes"
run_harness load-harness unix; check $? "with both installed, both addons load and share one core"

echo "=== remove"
dpkg -r "$P-common" >/work/remove.log 2>&1; rc=$?; check $([ $rc -ne 0 ]; echo $?) "common cannot be removed while pinyin or voice needs it"
dpkg -r "$P-pinyin" >/dev/null 2>&1; check $? "pinyin is removed"
[ ! -e $LIB/libpinshuo.so ] && [ -e $LIB/libpinshuo-voice.so ] && [ -e $LIB/libpinshuo_fcitx5_core.so ]; check $? "removing pinyin leaves voice and the core in place"
run_harness load-harness voice-only; check $? "voice still loads after pinyin is removed"
dpkg -r "$P-voice" "$P-common" >/dev/null 2>&1; check $? "voice and common are removed"
left=$(dpkg -l "$P-*" 2>/dev/null | grep '^ii' || true)
[ -z "$left" ] && ! ls $LIB/libpinshuo* $DATA/addon/pinshuo* $DATA/inputmethod/pinshuo* $ICON 2>/dev/null; check $? "nothing of pinshuo is left on the system"

echo "=== install pinyin only (common + pinyin)"
dpkg -i "$COMMON" "$PINYIN" >/work/install.log 2>&1; check $? "dpkg installs common + pinyin"
[ -e $LIB/libpinshuo.so ] && [ ! -e $LIB/libpinshuo-voice.so ] && [ ! -e $DATA/addon/pinshuo-voice.conf ]; check $? "only the pinyin side is on the system"
run_harness load-harness pinyin-only; check $? "pinyin alone: the installed addon loads"
run_harness pinyin-harness composing; check $? "pinyin alone: the installed addon composes"
dpkg -r "$P-pinyin" "$P-common" >/dev/null 2>&1; check $? "pinyin and common are removed"
left=$(dpkg -l "$P-*" 2>/dev/null | grep '^ii' || true)
[ -z "$left" ] && ! ls $LIB/libpinshuo* $DATA/addon/pinshuo* $DATA/inputmethod/pinshuo* $ICON 2>/dev/null; check $? "nothing of pinshuo is left after the pinyin-only round"

# Built without a maintainer: cpack must fail and explain why (Maintainer is a required field; the repository does not fill it in for the publisher). Reconfigure in the same build tree, without a maintainer.
(cd /work/pkg && cmake -DPINSHUO_PACKAGE_MAINTAINER= . >/work/cmake-nomaint.log 2>&1 && rm -f ./*.deb && cpack -G DEB >/work/cpack-nomaint.log 2>&1); rc=$?
nomaint=1; [ $rc -ne 0 ] && grep -qi maintainer /work/cpack-nomaint.log && nomaint=0
check $nomaint "cpack -G DEB without a configured maintainer fails and says why, instead of inventing one"

if [ "$failed" -gt 0 ]; then echo "package: $failed check(s) FAILED" >&2; exit 1; fi
echo "package: all checks passed"
