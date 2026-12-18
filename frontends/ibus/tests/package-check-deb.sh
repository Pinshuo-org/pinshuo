#!/bin/bash
# Runs in the Debian container: builds the IBus DEBs, checks what each package contains and depends on, installs them as voice only, pinyin only, and both,
# starts a real ibus-daemon, which starts the installed engine process from the installed component files (not the build-directory one), then uninstalls and confirms nothing is left.
# Called by package-deb.sh. Source is at /src (read-only), the cmake build directory is /work/pkg, and cargo output is in $CARGO_TARGET_DIR (cache volume, already built in the previous network step).
# Copied from frontends/common/tests/package-check-deb.sh, keeping only the IBus branch and adapted for pure Rust; it corresponds item by item to the RPM check (tests/package-check.sh).
# No set -e: every check that fails is recorded and the script continues; a summary is printed at the end.
set -uo pipefail

failed=0
check() { # check <0 means pass> <description>
    if [ "$1" -eq 0 ]; then echo "PASS $2"; else echo "FAIL $2"; failed=$((failed + 1)); fi
}
files_of() { # files_of <deb>: files in the package (excluding directories), absolute paths
    dpkg-deb --fsys-tarfile "$1" | tar -t | sed 's#^\./#/#' | grep -v '/$' | sort
}
same_list() { # same_list <deb> <expected file list>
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
        # Capture the output first, then test it: with grep -q in a pipeline, grep exits early, ldd gets SIGPIPE, and under pipefail the result is inverted.
        missing=$(ldd "$f" | grep "not found" || true)
        if [ -n "$missing" ]; then echo "$missing"; bad=1; fi
    done
    return $bad
}

mkdir -p /work
export CARGO_NET_OFFLINE=true
ARCH=$(dpkg --print-architecture)
HARNESS=$CARGO_TARGET_DIR/debug/examples/ibus-harness
[ -x "$HARNESS" ] || { echo "FAIL harness missing: $HARNESS"; exit 1; }

cmake -S /src/frontends/ibus -B /work/pkg -G Ninja -DCMAKE_BUILD_TYPE=Release -DCMAKE_INSTALL_PREFIX=/usr \
    -DPINSHUO_PACKAGE_MAINTAINER="Pinshuo test build <test@invalid>" >/work/cmake.log 2>&1 || { tail -30 /work/cmake.log; echo "FAIL cmake"; exit 1; }
cmake --build /work/pkg --parallel >/work/build.log 2>&1 || { tail -30 /work/build.log; echo "FAIL build"; exit 1; }
(cd /work/pkg && cpack -G DEB >/work/cpack.log 2>&1) || { tail -40 /work/cpack.log; echo "FAIL cpack"; exit 1; }
cd /work/pkg
V=0.1.0-1
P=pinshuo-ibus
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

LIBEXEC=/usr/libexec
COMP=/usr/share/ibus/component
ICON=/usr/share/icons/hicolor/scalable/apps/ibus-pinshuo.svg
same_list "$COMMON" "$LIBEXEC/ibus-engine-pinshuo
$ICON"; check $? "common holds the engine binary and the icon (the core is linked into the engine, no separate library)"
same_list "$PINYIN" "$COMP/pinshuo.xml"; check $? "pinyin holds only its component file"
same_list "$VOICE" "$COMP/pinshuo-voice.xml"; check $? "voice holds only its component file"
field "$COMMON" Depends | grep "libibus" >/dev/null; check $? "common depends on libibus (computed from the ELF by dpkg-shlibdeps)"
! field "$COMMON" Depends | grep -E "libgrpc|libprotobuf|libstdc\+\+|pinshuo-core" >/dev/null; check $? "common depends on no grpc, protobuf, libstdc++ or core library (pure Rust)"

# A missing dependency must be refused: install voice alone without common. dpkg --dry-run does not check dependencies, so use apt simulated install (it resolves dependencies for local packages without changing the system).
apt-get -s install "./$VOICE" >/work/dry.log 2>&1; rc=$?
check $([ $rc -ne 0 ]; echo $?) "voice alone without common is refused (apt cannot satisfy its dependency)"
grep "$P-common" /work/dry.log >/dev/null; check $? "and the refusal names the missing common package"

# In the installed component files, <exec> must point at the installed engine; <icon> is the path of the installed icon file, and the file must exist.
check_exec() { grep "<exec>$LIBEXEC/ibus-engine-pinshuo --engine $2 --ibus</exec>" "$COMP/$1" >/dev/null; }
check_icon() { [ "$(sed -n 's#.*<icon>\(.*\)</icon>.*#\1#p' "$COMP/$1")" = "$ICON" ] && [ -f "$ICON" ]; }
run_scenario() { # run_scenario <scenario> <engine name the daemon should recognize>
    echo "== ibus-harness $1 (daemon and engine from the installed packages)"
    rm -f /work/gw.sock
    timeout 120 dbus-run-session -- bash -c "
        ibus-daemon --replace --panel disable --xim=false >/work/daemon-$1.log 2>&1 &
        for i in \$(seq 1 100); do ibus list-engine 2>/dev/null | grep -q $2 && break; sleep 0.1; done
        $HARNESS $1 /work/gw.sock
    "
}
list_engines() {
    timeout 60 dbus-run-session -- bash -c "
        ibus-daemon --replace --panel disable --xim=false >/dev/null 2>&1 &
        for i in \$(seq 1 100); do ibus list-engine 2>/dev/null | grep -q pinshuo && break; sleep 0.1; done
        ibus list-engine 2>/dev/null | grep pinshuo | awk '{print \$1}' | sort | tr '\n' ' '
    " 2>/dev/null
}
mkdir -p /work/home /work/run
chmod 700 /work/run
dbus-uuidgen --ensure
export HOME=/work/home XDG_CONFIG_HOME=/work/home/.config XDG_RUNTIME_DIR=/work/run
export PINSHUO_GATEWAY_ADDR=unix:/work/gw.sock
unset PINSHUO_VOICE_KEY

echo "=== install common + voice only"
dpkg -i "$COMMON" "$VOICE" >/work/install.log 2>&1; check $? "dpkg installs common + voice"
[ -f $COMP/pinshuo-voice.xml ] && [ ! -e $COMP/pinshuo.xml ]; check $? "only the voice component is on the system"
check_exec pinshuo-voice.xml pinshuo-voice; check $? "the installed voice component points at the installed engine"
check_icon pinshuo-voice.xml; check $? "the installed voice component names an icon file that exists"
no_missing_libs $LIBEXEC/ibus-engine-pinshuo; check $? "the installed engine resolves all its libraries"
! ldd $LIBEXEC/ibus-engine-pinshuo | grep -E "libgrpc|libprotobuf|libstdc\+\+|pinshuo_core" >/dev/null; check $? "the installed engine links no C++ runtime, grpc or core library"
[ "$(list_engines)" = "pinshuo-voice " ]; check $? "ibus lists only the voice engine"
run_scenario voice-hold-release pinshuo-voice; check $? "the installed voice engine dictates and commits (voice-hold-release)"
run_scenario voice-ui-panel pinshuo-voice; check $? "the installed voice engine uses the helper's panel (voice-ui-panel)"
dpkg --verify "$P-common" "$P-voice"; check $? "dpkg --verify: installed files match the packages"

echo "=== add pinyin"
dpkg -i "$PINYIN" >/work/install.log 2>&1; check $? "dpkg installs pinyin"
check_exec pinshuo.xml pinshuo; check $? "the installed pinyin component points at the installed engine"
check_icon pinshuo.xml; check $? "the installed pinyin component names an icon file that exists"
[ "$(list_engines)" = "pinshuo pinshuo-voice " ]; check $? "ibus lists both engines"
run_scenario pinyin-compose pinshuo; check $? "the installed pinyin engine composes (pinyin-compose)"
run_scenario shared-session pinshuo; check $? "voice and pinyin share one session in the installed engine (shared-session)"

echo "=== remove"
dpkg -r "$P-common" >/work/remove.log 2>&1; rc=$?; check $([ $rc -ne 0 ]; echo $?) "common cannot be removed while pinyin or voice needs it"
dpkg -r "$P-pinyin" >/dev/null 2>&1; check $? "pinyin is removed"
[ ! -e $COMP/pinshuo.xml ] && [ -e $COMP/pinshuo-voice.xml ] && [ -e $LIBEXEC/ibus-engine-pinshuo ]; check $? "removing pinyin leaves voice and the engine in place"
[ "$(list_engines)" = "pinshuo-voice " ]; check $? "ibus lists only the voice engine again"
run_scenario voice-hold-release pinshuo-voice; check $? "voice still works after pinyin is removed"
dpkg -r "$P-voice" "$P-common" >/dev/null 2>&1; check $? "voice and common are removed"
left=$(dpkg -l 'pinshuo*' 2>/dev/null | grep '^ii' || true)
[ -z "$left" ] && ! ls $LIBEXEC/ibus-engine-pinshuo $COMP/pinshuo* 2>/dev/null; check $? "nothing of pinshuo is left on the system"

echo "=== install pinyin only (common + pinyin)"
dpkg -i "$COMMON" "$PINYIN" >/work/install.log 2>&1; check $? "dpkg installs common + pinyin"
[ "$(list_engines)" = "pinshuo " ]; check $? "ibus lists only the pinyin engine"
run_scenario pinyin-compose pinshuo; check $? "pinyin alone: the installed engine composes"
dpkg -r "$P-pinyin" "$P-common" >/dev/null 2>&1

# Built without a maintainer: cpack must fail (Maintainer is a required field; the repo does not fill it in for the distributor).
cmake -S /src/frontends/ibus -B /work/pkg-nomaint -G Ninja -DCMAKE_BUILD_TYPE=Release -DCMAKE_INSTALL_PREFIX=/usr >/dev/null 2>&1 \
    && cmake --build /work/pkg-nomaint --parallel >/dev/null 2>&1
(cd /work/pkg-nomaint && cpack -G DEB >/work/cpack-nomaint.log 2>&1); rc=$?
check $([ $rc -ne 0 ]; echo $?) "cpack -G DEB without a configured maintainer fails instead of inventing one"

if [ "$failed" -gt 0 ]; then echo "package: $failed check(s) FAILED" >&2; exit 1; fi
echo "package: all checks passed"
