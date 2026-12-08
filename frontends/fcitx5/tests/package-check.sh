#!/bin/bash
# 在容器里运行:构建 RPM,检查每个包装了什么、依赖什么,再按"只装语音""只装拼音""两个都装"装进系统,
# 用测试程序加载装好的文件(而不是构建目录里的),最后卸载并确认什么都没留下。
# 测试包没有签名,所以安装时用 --nosignature;发行的包要签名(见 README 的"发行打包")。
# 由 run-in-container.sh package 调用。源码在 /src(只读),构建在 /work/pkg。
# 不用 set -e:每项检查失败都要记下来、继续往下,最后统一汇总。
set -uo pipefail

failed=0
check() { # check <条件为真时 0> <说明>
    if [ "$1" -eq 0 ]; then echo "PASS $2"; else echo "FAIL $2"; failed=$((failed + 1)); fi
}
same_list() { # same_list <包文件> <期望的文件列表(换行分隔)>
    local actual expected
    actual=$(rpm -qlp "$1" | sort)
    expected=$(printf '%s\n' "$2" | sort)
    if [ "$actual" = "$expected" ]; then return 0; fi
    echo "--- expected"; echo "$expected"; echo "--- actual"; echo "$actual"
    return 1
}

cmake -S /src/frontends/fcitx5 -B /work/pkg -G Ninja -DCMAKE_BUILD_TYPE=Release -DCMAKE_INSTALL_PREFIX=/usr >/dev/null || exit 1
cmake --build /work/pkg --parallel >/dev/null || exit 1
(cd /work/pkg && cpack -G RPM >/work/cpack.log 2>&1) || { cat /work/cpack.log; echo "FAIL cpack"; exit 1; }
cd /work/pkg
V=0.1.0-1
COMMON=$(ls pinshuo-fcitx5-common-$V.*.rpm)
PINYIN=$(ls pinshuo-fcitx5-pinyin-$V.*.rpm)
VOICE=$(ls pinshuo-fcitx5-voice-$V.*.rpm)
check $([ "$(ls -1 *.rpm | wc -l)" -eq 3 ]; echo $?) "exactly three packages: common, pinyin, voice"

LIB=/usr/lib64/fcitx5
DATA=/usr/share/fcitx5
ICON=/usr/share/icons/hicolor/scalable/apps/pinshuo.svg
same_list "$COMMON" "$LIB/libpinshuo_core.so
$ICON"; check $? "common holds the core library and the icon the input method names"
same_list "$PINYIN" "$LIB/libpinshuo.so
$DATA/addon/pinshuo.conf
$DATA/inputmethod/pinshuo.conf"; check $? "pinyin holds the pinyin addon and its two conf files, nothing of voice"
same_list "$VOICE" "$LIB/libpinshuo-voice.so
$DATA/addon/pinshuo-voice.conf"; check $? "voice holds the voice addon and its conf file, nothing of pinyin"

for p in "$PINYIN" "$VOICE"; do
    rpm -qp --requires "$p" | grep "^pinshuo-fcitx5-common = $V$" >/dev/null; check $? "$p requires the same version of common"
done
! rpm -qp --requires "$VOICE" | grep "pinshuo-fcitx5-pinyin" >/dev/null; check $? "voice does not require pinyin"
! rpm -qp --requires "$PINYIN" | grep "pinshuo-fcitx5-voice" >/dev/null; check $? "pinyin does not require voice"
rpm -qp --suggests "$VOICE" | grep "^pinshuo-ui$" >/dev/null; check $? "voice suggests the pinshuo-ui helper"
rpm -qp --suggests "$PINYIN" | grep "^pinshuo-ui$" >/dev/null; check $? "pinyin suggests the pinshuo-ui helper (the candidate card)"
rpm -qp --requires "$COMMON" | grep "libgrpc++" >/dev/null; check $? "common requires gRPC (computed from the ELF, not hand-written)"

# 装好的文件能用:rpm 自己检查依赖(没有 --nodeps),所以单装 voice 而不装 common 要被拒。
rpm -i --nosignature --test "$VOICE" 2>/dev/null; rc=$?; check $([ $rc -ne 0 ]; echo $?) "voice alone without common is refused by rpm"

run_harness() { # run_harness <二进制> <场景>
    echo "== $1 $2 (against the installed files)"
    timeout 120 "/work/pkg/$1" "$2" /work/pkg/install
}
no_missing_libs() {
    local bad=0
    for f in "$@"; do
        # 先取输出再判断:管道里 grep -q 提前退出会让 ldd 收到 SIGPIPE,pipefail 下判断就反了。
        missing=$(ldd "$f" | grep "not found" || true)
        if [ -n "$missing" ]; then echo "$missing"; bad=1; fi
    done
    return $bad
}

echo "=== install common + voice only"
rpm -i --nosignature "$COMMON" "$VOICE"
[ -f $LIB/libpinshuo-voice.so ] && [ ! -e $LIB/libpinshuo.so ] && [ ! -e $DATA/inputmethod/pinshuo.conf ]; check $? "only the voice side is on the system"
no_missing_libs $LIB/libpinshuo-voice.so $LIB/libpinshuo_core.so; check $? "installed voice addon and core resolve all their libraries"
ldd $LIB/libpinshuo-voice.so | grep "libpinshuo_core.so => $LIB/libpinshuo_core.so" >/dev/null; check $? "the voice addon finds the installed core next to it"
run_harness voice-harness voice-only; check $? "voice-only: the installed voice addon loads and dictates with no pinyin addon present"
rpm -V pinshuo-fcitx5-common pinshuo-fcitx5-voice; check $? "rpm -V: installed files match the packages"

echo "=== add pinyin"
rpm -i --nosignature "$PINYIN"
no_missing_libs $LIB/libpinshuo.so; check $? "installed pinyin addon resolves all its libraries"
run_harness pinyin-harness composing; check $? "the installed pinyin addon composes"
run_harness voice-harness hold-release; check $? "with both installed, voice still works"

echo "=== remove"
rpm -e pinshuo-fcitx5-common 2>/dev/null; rc=$?; check $([ $rc -ne 0 ]; echo $?) "common cannot be removed while pinyin or voice needs it"
rpm -e pinshuo-fcitx5-pinyin
[ ! -e $LIB/libpinshuo.so ] && [ -e $LIB/libpinshuo-voice.so ] && [ -e $LIB/libpinshuo_core.so ]; check $? "removing pinyin leaves voice and the core working"
run_harness voice-harness voice-only; check $? "voice still works after pinyin is removed"
rpm -e pinshuo-fcitx5-voice pinshuo-fcitx5-common
[ -z "$(rpm -qa 'pinshuo*')" ] && ! ls $LIB/libpinshuo* $DATA/addon/pinshuo* $DATA/inputmethod/pinshuo* 2>/dev/null; check $? "nothing of pinshuo is left on the system"

echo "=== install pinyin only (common + pinyin)"
rpm -i --nosignature "$COMMON" "$PINYIN"
[ -e $LIB/libpinshuo.so ] && [ ! -e $LIB/libpinshuo-voice.so ] && [ ! -e $DATA/addon/pinshuo-voice.conf ]; check $? "only the pinyin side is on the system"
run_harness pinyin-harness composing; check $? "pinyin alone: the installed addon composes"
rpm -e pinshuo-fcitx5-pinyin pinshuo-fcitx5-common

if [ "$failed" -gt 0 ]; then echo "package: $failed check(s) FAILED" >&2; exit 1; fi
echo "package: all checks passed"
