#!/bin/bash
# 在 Debian 容器里运行:构建一个前端的 DEB,检查每个包装了什么、依赖什么,再按"只装语音""只装拼音""两个都装"装进系统,
# 用装好的文件跑场景(而不是构建目录里的),最后卸载并确认什么都没留下。
# 由 package-deb.sh 调用。源码在 /src(只读),构建在 /work/pkg。
# fcitx5 和 IBus 共用这一份脚本;和 RPM 的检查(frontends/<前端>/tests/package-check.sh)逐项对应。
# 不用 set -e:每项检查失败都要记下来、继续往下,最后统一汇总。
set -uo pipefail

FRONTEND=${1:?usage: package-check-deb.sh <fcitx5|ibus>}
failed=0
check() { # check <0 表示通过> <说明>
    if [ "$1" -eq 0 ]; then echo "PASS $2"; else echo "FAIL $2"; failed=$((failed + 1)); fi
}
files_of() { # files_of <deb>:包里的文件(不含目录),绝对路径
    dpkg-deb --fsys-tarfile "$1" | tar -t | sed 's#^\./#/#' | grep -v '/$' | sort
}
same_list() { # same_list <deb> <期望的文件列表>
    local actual expected
    actual=$(files_of "$1")
    expected=$(printf '%s\n' "$2" | sort)
    if [ "$actual" = "$expected" ]; then return 0; fi
    echo "--- expected"; echo "$expected"; echo "--- actual"; echo "$actual"
    return 1
}
field() { dpkg-deb -f "$1" "$2"; } # field <deb> <字段>
no_missing_libs() {
    local bad=0 missing
    for f in "$@"; do
        # 先取输出再判断:管道里 grep -q 提前退出会让 ldd 收到 SIGPIPE,pipefail 下判断就反了。
        missing=$(ldd "$f" | grep "not found" || true)
        if [ -n "$missing" ]; then echo "$missing"; bad=1; fi
    done
    return $bad
}

mkdir -p /work
MA=$(dpkg-architecture -qDEB_HOST_MULTIARCH)
ARCH=$(dpkg --print-architecture)
LIBDIR=/usr/lib/$MA

cmake -S "/src/frontends/$FRONTEND" -B /work/pkg -G Ninja -DCMAKE_BUILD_TYPE=Release -DCMAKE_INSTALL_PREFIX=/usr \
    -DPINSHUO_PACKAGE_MAINTAINER="Pinshuo test build <test@invalid>" >/work/cmake.log 2>&1 || { tail -30 /work/cmake.log; echo "FAIL cmake"; exit 1; }
cmake --build /work/pkg --parallel >/work/build.log 2>&1 || { tail -30 /work/build.log; echo "FAIL build"; exit 1; }
(cd /work/pkg && cpack -G DEB >/work/cpack.log 2>&1) || { tail -40 /work/cpack.log; echo "FAIL cpack"; exit 1; }
cd /work/pkg
V=0.1.0-1
P=pinshuo-$FRONTEND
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

if [ "$FRONTEND" = fcitx5 ]; then
    LIB=$LIBDIR/fcitx5
    DATA=/usr/share/fcitx5
    ICON=/usr/share/icons/hicolor/scalable/apps/pinshuo.svg
    same_list "$COMMON" "$LIB/libpinshuo_core.so
$ICON"; check $? "common holds the core library and the icon"
    same_list "$PINYIN" "$LIB/libpinshuo.so
$DATA/addon/pinshuo.conf
$DATA/inputmethod/pinshuo.conf"; check $? "pinyin holds the pinyin addon and its two conf files, nothing of voice"
    same_list "$VOICE" "$LIB/libpinshuo-voice.so
$DATA/addon/pinshuo-voice.conf"; check $? "voice holds the voice addon and its conf file, nothing of pinyin"
    field "$COMMON" Depends | grep "libgrpc++" >/dev/null; check $? "common depends on gRPC (computed from the ELF by dpkg-shlibdeps)"
    field "$COMMON" Depends | grep "libprotobuf" >/dev/null; check $? "common depends on protobuf (computed)"
    field "$PINYIN" Depends | grep -i "libfcitx5" >/dev/null; check $? "pinyin depends on the fcitx5 libraries (computed)"
else
    LIBEXEC=/usr/libexec
    CORE=$LIBDIR/pinshuo
    COMP=/usr/share/ibus/component
    ICON=/usr/share/icons/hicolor/scalable/apps/pinshuo.svg
    same_list "$COMMON" "$LIBEXEC/ibus-engine-pinshuo
$CORE/libpinshuo_core.so
$ICON"; check $? "common holds the engine binary, the core library and the icon"
    same_list "$PINYIN" "$COMP/pinshuo.xml"; check $? "pinyin holds only its component file"
    same_list "$VOICE" "$COMP/pinshuo-voice.xml"; check $? "voice holds only its component file"
    field "$COMMON" Depends | grep "libibus" >/dev/null; check $? "common depends on libibus (computed from the ELF by dpkg-shlibdeps)"
    field "$COMMON" Depends | grep "libgrpc++" >/dev/null; check $? "common depends on gRPC (computed)"
fi

# 缺依赖要被拒绝:单装 voice 而不装 common。dpkg --dry-run 不查依赖,所以用 apt 的模拟安装(对本地包求解依赖,不改系统)。
apt-get -s install "./$VOICE" >/work/dry.log 2>&1; rc=$?
check $([ $rc -ne 0 ]; echo $?) "voice alone without common is refused (apt cannot satisfy its dependency)"
grep "$P-common" /work/dry.log >/dev/null; check $? "and the refusal names the missing common package"

if [ "$FRONTEND" = ibus ]; then
    # 装好的组件文件里的 <exec> 必须指向装好的引擎。
    check_exec() { grep "<exec>$LIBEXEC/ibus-engine-pinshuo --engine $2 --ibus</exec>" "$COMP/$1" >/dev/null; }
    run_scenario() { # run_scenario <场景> <守护进程要认出的引擎名>
        echo "== ibus-harness $1 (daemon and engine from the installed packages)"
        rm -f /work/gw.sock
        timeout 120 dbus-run-session -- bash -c "
            ibus-daemon --replace --panel disable --xim=false >/work/daemon-$1.log 2>&1 &
            for i in \$(seq 1 100); do ibus list-engine 2>/dev/null | grep -q $2 && break; sleep 0.1; done
            /work/pkg/ibus-harness $1 /work/gw.sock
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
else
    run_harness() { # run_harness <二进制> <场景>
        echo "== $1 $2 (against the installed files)"
        timeout 120 "/work/pkg/$1" "$2" /work/pkg/install
    }
fi

echo "=== install common + voice only"
dpkg -i "$COMMON" "$VOICE" >/work/install.log 2>&1; check $? "dpkg installs common + voice"
if [ "$FRONTEND" = fcitx5 ]; then
    [ -f $LIB/libpinshuo-voice.so ] && [ ! -e $LIB/libpinshuo.so ] && [ ! -e $DATA/inputmethod/pinshuo.conf ]; check $? "only the voice side is on the system"
    no_missing_libs $LIB/libpinshuo-voice.so $LIB/libpinshuo_core.so; check $? "installed voice addon and core resolve all their libraries"
    ldd $LIB/libpinshuo-voice.so | grep "libpinshuo_core.so => $LIB/libpinshuo_core.so" >/dev/null; check $? "the voice addon finds the installed core next to it"
    run_harness voice-harness voice-only; check $? "voice-only: the installed voice addon loads and dictates with no pinyin addon present"
else
    [ -f $COMP/pinshuo-voice.xml ] && [ ! -e $COMP/pinshuo.xml ]; check $? "only the voice component is on the system"
    check_exec pinshuo-voice.xml pinshuo-voice; check $? "the installed voice component points at the installed engine"
    no_missing_libs $LIBEXEC/ibus-engine-pinshuo $CORE/libpinshuo_core.so; check $? "installed engine and core resolve all their libraries"
    ldd $LIBEXEC/ibus-engine-pinshuo | grep "libpinshuo_core.so => $LIBEXEC/../lib/$MA/pinshuo/libpinshuo_core.so" >/dev/null; check $? "the engine finds the installed core"
    [ "$(list_engines)" = "pinshuo-voice " ]; check $? "ibus lists only the voice engine"
    run_scenario voice-hold-release pinshuo-voice; check $? "the installed voice engine dictates and commits (voice-hold-release)"
    run_scenario voice-ui-panel pinshuo-voice; check $? "the installed voice engine uses the helper's panel (voice-ui-panel)"
fi
dpkg --verify "$P-common" "$P-voice"; check $? "dpkg --verify: installed files match the packages"

echo "=== add pinyin"
dpkg -i "$PINYIN" >/work/install.log 2>&1; check $? "dpkg installs pinyin"
if [ "$FRONTEND" = fcitx5 ]; then
    no_missing_libs $LIB/libpinshuo.so; check $? "installed pinyin addon resolves all its libraries"
    run_harness pinyin-harness composing; check $? "the installed pinyin addon composes"
    run_harness voice-harness hold-release; check $? "with both installed, voice still works"
else
    check_exec pinshuo.xml pinshuo; check $? "the installed pinyin component points at the installed engine"
    [ "$(list_engines)" = "pinshuo pinshuo-voice " ]; check $? "ibus lists both engines"
    run_scenario pinyin-compose pinshuo; check $? "the installed pinyin engine composes (pinyin-compose)"
    run_scenario shared-session pinshuo; check $? "voice and pinyin share one session in the installed engine (shared-session)"
fi

echo "=== remove"
dpkg -r "$P-common" >/work/remove.log 2>&1; rc=$?; check $([ $rc -ne 0 ]; echo $?) "common cannot be removed while pinyin or voice needs it"
dpkg -r "$P-pinyin" >/dev/null 2>&1; check $? "pinyin is removed"
if [ "$FRONTEND" = fcitx5 ]; then
    [ ! -e $LIB/libpinshuo.so ] && [ -e $LIB/libpinshuo-voice.so ] && [ -e $LIB/libpinshuo_core.so ]; check $? "removing pinyin leaves voice and the core working"
    run_harness voice-harness voice-only; check $? "voice still works after pinyin is removed"
else
    [ ! -e $COMP/pinshuo.xml ] && [ -e $COMP/pinshuo-voice.xml ] && [ -e $LIBEXEC/ibus-engine-pinshuo ]; check $? "removing pinyin leaves voice and the engine in place"
    [ "$(list_engines)" = "pinshuo-voice " ]; check $? "ibus lists only the voice engine again"
    run_scenario voice-hold-release pinshuo-voice; check $? "voice still works after pinyin is removed"
fi
dpkg -r "$P-voice" "$P-common" >/dev/null 2>&1; check $? "voice and common are removed"
left=$(dpkg -l 'pinshuo*' 2>/dev/null | grep '^ii' || true)
if [ "$FRONTEND" = fcitx5 ]; then
    [ -z "$left" ] && ! ls $LIB/libpinshuo* $DATA/addon/pinshuo* $DATA/inputmethod/pinshuo* 2>/dev/null; check $? "nothing of pinshuo is left on the system"
else
    [ -z "$left" ] && ! ls $LIBEXEC/ibus-engine-pinshuo $CORE $COMP/pinshuo* 2>/dev/null; check $? "nothing of pinshuo is left on the system"
fi

echo "=== install pinyin only (common + pinyin)"
dpkg -i "$COMMON" "$PINYIN" >/work/install.log 2>&1; check $? "dpkg installs common + pinyin"
if [ "$FRONTEND" = fcitx5 ]; then
    [ -e $LIB/libpinshuo.so ] && [ ! -e $LIB/libpinshuo-voice.so ] && [ ! -e $DATA/addon/pinshuo-voice.conf ]; check $? "only the pinyin side is on the system"
    run_harness pinyin-harness composing; check $? "pinyin alone: the installed addon composes"
else
    [ "$(list_engines)" = "pinshuo " ]; check $? "ibus lists only the pinyin engine"
    run_scenario pinyin-compose pinshuo; check $? "pinyin alone: the installed engine composes"
fi
dpkg -r "$P-pinyin" "$P-common" >/dev/null 2>&1

# 构建时没给维护者:cpack 必须失败(Maintainer 是必填字段,仓库里不替发行者写)。
cmake -S "/src/frontends/$FRONTEND" -B /work/pkg-nomaint -G Ninja -DCMAKE_BUILD_TYPE=Release -DCMAKE_INSTALL_PREFIX=/usr -DPINSHUO_BUILD_TESTS=OFF >/dev/null 2>&1 \
    && cmake --build /work/pkg-nomaint --parallel >/dev/null 2>&1
(cd /work/pkg-nomaint && cpack -G DEB >/work/cpack-nomaint.log 2>&1); rc=$?
check $([ $rc -ne 0 ]; echo $?) "cpack -G DEB without a configured maintainer fails instead of inventing one"

if [ "$failed" -gt 0 ]; then echo "package: $failed check(s) FAILED" >&2; exit 1; fi
echo "package: all checks passed"
