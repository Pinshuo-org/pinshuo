#!/bin/bash
# 在容器里运行:构建 IBus 的 RPM,检查每个包装了什么、依赖什么,再按"只装语音""只装拼音""都装"装进系统,
# 起真实的 ibus-daemon,让它按装好的组件文件拉起装好的引擎进程(不是构建目录里的),跑场景,最后卸载并确认什么都没留下。
# 由 run-in-container.sh package 调用。源码在 /src(只读),cmake 的构建目录在 /work/pkg,cargo 的产物在 $CARGO_TARGET_DIR(缓存卷)。
# 容器没有网络:crate 来自 CARGO_HOME 里 engine 模式已下载的缓存(CARGO_NET_OFFLINE=true)。
# 测试包没有签名,所以安装时用 --nosignature;发行的包要签名(见 README 的"发行打包")。
# 不用 set -e:每项检查失败都要记下来、继续往下,最后统一汇总。
set -uo pipefail

failed=0
check() { # check <0 表示通过> <说明>
    if [ "$1" -eq 0 ]; then echo "PASS $2"; else echo "FAIL $2"; failed=$((failed + 1)); fi
}
same_list() { # same_list <包文件> <期望的文件列表>
    local actual expected
    actual=$(rpm -qlp "$1" | sort)
    expected=$(printf '%s\n' "$2" | sort)
    if [ "$actual" = "$expected" ]; then return 0; fi
    echo "--- expected"; echo "$expected"; echo "--- actual"; echo "$actual"
    return 1
}
no_missing_libs() {
    local bad=0 missing
    for f in "$@"; do
        missing=$(ldd "$f" | grep "not found" || true)
        if [ -n "$missing" ]; then echo "$missing"; bad=1; fi
    done
    return $bad
}

mkdir -p /work
export CARGO_NET_OFFLINE=true
# 场景用的 harness(cargo 示例程序)。它不装进包里,只用来当"应用"驱动装好的引擎。
cargo build --locked --example ibus-harness --manifest-path /src/frontends/ibus/Cargo.toml >/work/harness-build.log 2>&1 || { cat /work/harness-build.log; echo "FAIL build harness"; exit 1; }
HARNESS=$CARGO_TARGET_DIR/debug/examples/ibus-harness
cmake -S /src/frontends/ibus -B /work/pkg -G Ninja -DCMAKE_BUILD_TYPE=Release -DCMAKE_INSTALL_PREFIX=/usr >/dev/null || exit 1
cmake --build /work/pkg --parallel >/work/build.log 2>&1 || { tail -30 /work/build.log; echo "FAIL cmake --build (cargo release)"; exit 1; }
(cd /work/pkg && cpack -G RPM >/work/cpack.log 2>&1) || { cat /work/cpack.log; echo "FAIL cpack"; exit 1; }
cd /work/pkg
V=0.1.0-1
COMMON=$(ls pinshuo-ibus-common-$V.*.rpm)
PINYIN=$(ls pinshuo-ibus-pinyin-$V.*.rpm)
VOICE=$(ls pinshuo-ibus-voice-$V.*.rpm)
check $([ "$(ls -1 *.rpm | wc -l)" -eq 3 ]; echo $?) "exactly three packages: common, pinyin, voice"

LIBEXEC=/usr/libexec
COMP=/usr/share/ibus/component
ICON=/usr/share/icons/hicolor/scalable/apps/ibus-pinshuo.svg
same_list "$COMMON" "$LIBEXEC/ibus-engine-pinshuo
$ICON"; check $? "common holds the engine binary and the icon (the core is linked into the engine, no separate library)"
same_list "$PINYIN" "$COMP/pinshuo.xml"; check $? "pinyin holds only its component file"
same_list "$VOICE" "$COMP/pinshuo-voice.xml"; check $? "voice holds only its component file"

for p in "$PINYIN" "$VOICE"; do
    rpm -qp --requires "$p" | grep "^pinshuo-ibus-common = $V$" >/dev/null; check $? "$p requires the same version of common"
done
! rpm -qp --requires "$VOICE" | grep "pinshuo-ibus-pinyin" >/dev/null; check $? "voice does not require pinyin"
! rpm -qp --requires "$PINYIN" | grep "pinshuo-ibus-voice" >/dev/null; check $? "pinyin does not require voice"
rpm -qp --suggests "$VOICE" | grep "^pinshuo-ui$" >/dev/null; check $? "voice suggests the pinshuo-ui helper"
rpm -qp --suggests "$PINYIN" | grep "^pinshuo-ui$" >/dev/null; check $? "pinyin suggests the pinshuo-ui helper (the candidate card)"
rpm -qp --requires "$COMMON" | grep "libibus" >/dev/null; check $? "common requires libibus (computed from the ELF, not hand-written)"
! rpm -qp --requires "$COMMON" | grep -E "libgrpc|libprotobuf|libpinshuo_core|libstdc\+\+" >/dev/null; check $? "common does not require grpc, protobuf, a core library or libstdc++ (pure Rust)"
rpm -i --nosignature --test "$VOICE" 2>/dev/null; rc=$?; check $([ $rc -ne 0 ]; echo $?) "voice alone without common is refused by rpm"

# 装好的组件文件里的 <exec> 必须指向装好的引擎。
check_exec() {
    grep "<exec>$LIBEXEC/ibus-engine-pinshuo --engine $2 --ibus</exec>" "$COMP/$1" >/dev/null
}
# <icon> 要写成装好的图标文件的路径,而且那个文件真的在。
check_icon() {
    [ "$(sed -n 's#.*<icon>\(.*\)</icon>.*#\1#p' "$COMP/$1")" = "$ICON" ] && [ -f "$ICON" ]
}

# 用装好的文件跑一个场景:起 ibus-daemon,它读 /usr/share/ibus/component 里的组件,按 <exec> 拉起 /usr/libexec 里的引擎。
run_scenario() { # run_scenario <场景> <守护进程要认出的引擎名>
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
rpm -i --nosignature "$COMMON" "$VOICE"
[ -f $COMP/pinshuo-voice.xml ] && [ ! -e $COMP/pinshuo.xml ]; check $? "only the voice component is on the system"
check_exec pinshuo-voice.xml pinshuo-voice; check $? "the installed voice component points at the installed engine"
check_icon pinshuo-voice.xml; check $? "the installed voice component names an icon file that exists"
no_missing_libs $LIBEXEC/ibus-engine-pinshuo; check $? "the installed engine resolves all its libraries"
! ldd $LIBEXEC/ibus-engine-pinshuo | grep -E "libgrpc|libprotobuf|libstdc\+\+|pinshuo_core" >/dev/null; check $? "the installed engine links no C++ runtime, grpc or core library"
[ "$(list_engines)" = "pinshuo-voice " ]; check $? "ibus lists only the voice engine"
run_scenario voice-hold-release pinshuo-voice; check $? "the installed voice engine dictates and commits (voice-hold-release)"
run_scenario voice-ui-panel pinshuo-voice; check $? "the installed voice engine uses the helper's panel (voice-ui-panel)"
rpm -V pinshuo-ibus-common pinshuo-ibus-voice; check $? "rpm -V: installed files match the packages"

echo "=== add pinyin"
rpm -i --nosignature "$PINYIN"
check_exec pinshuo.xml pinshuo; check $? "the installed pinyin component points at the installed engine"
check_icon pinshuo.xml; check $? "the installed pinyin component names an icon file that exists"
[ "$(list_engines)" = "pinshuo pinshuo-voice " ]; check $? "ibus lists both engines"
run_scenario pinyin-compose pinshuo; check $? "the installed pinyin engine composes (pinyin-compose)"
run_scenario shared-session pinshuo; check $? "voice and pinyin share one session in the installed engine (shared-session)"

echo "=== remove"
rpm -e pinshuo-ibus-common 2>/dev/null; rc=$?; check $([ $rc -ne 0 ]; echo $?) "common cannot be removed while pinyin or voice needs it"
rpm -e pinshuo-ibus-pinyin
[ ! -e $COMP/pinshuo.xml ] && [ -e $COMP/pinshuo-voice.xml ] && [ -e $LIBEXEC/ibus-engine-pinshuo ]; check $? "removing pinyin leaves voice and the engine in place"
[ "$(list_engines)" = "pinshuo-voice " ]; check $? "ibus lists only the voice engine again"
run_scenario voice-hold-release pinshuo-voice; check $? "voice still works after pinyin is removed"
rpm -e pinshuo-ibus-voice pinshuo-ibus-common
[ -z "$(rpm -qa 'pinshuo*')" ] && ! ls $LIBEXEC/ibus-engine-pinshuo $COMP/pinshuo* 2>/dev/null; check $? "nothing of pinshuo is left on the system"

echo "=== install pinyin only (common + pinyin)"
rpm -i --nosignature "$COMMON" "$PINYIN"
[ "$(list_engines)" = "pinshuo " ]; check $? "ibus lists only the pinyin engine"
run_scenario pinyin-compose pinshuo; check $? "pinyin alone: the installed engine composes"
rpm -e pinshuo-ibus-pinyin pinshuo-ibus-common

if [ "$failed" -gt 0 ]; then echo "package: $failed check(s) FAILED" >&2; exit 1; fi
echo "package: all checks passed"
