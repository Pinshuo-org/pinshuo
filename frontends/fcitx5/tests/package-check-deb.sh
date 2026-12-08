#!/bin/bash
# 在 Debian 容器里运行(由 package-deb.sh 调用两次):
#   build   (联网)  cmake 配置 Release、不带测试钩子,cmake --build(cargo 下载 crate 构建 Rust 核心),cpack -G DEB 出三个 DEB。
#   check   (无网络) 检查每个包装了什么、依赖什么,再按"只装语音""只装拼音""都装"装进系统,用装好的文件跑测试程序
#                   (load-harness、pinyin-harness、voice-shell-harness,--installed),最后卸载并确认什么都没留下。
# 源码在 /src(只读),构建在 /work/pkg,crate 缓存在 /cache/cargo。
# 和 RPM 的检查(tests/package-check.sh)逐项对应。测试包没有签名(发行的包要签名)。
# 不用 set -e:每项检查失败都要记下来、继续往下,最后统一汇总。
set -uo pipefail

if [ "${1:-}" = build ]; then
    # 测试钩子关掉:发行的核心库不导出 pinshuo_test_*。测试程序照常构建,用来加载装好的文件。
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
check() { # check <0 表示通过> <说明>
    if [ "$1" -eq 0 ]; then echo "PASS $2"; else echo "FAIL $2"; failed=$((failed + 1)); fi
}
files_of() { # files_of <deb>:包里的文件(不含目录),绝对路径
    dpkg-deb --fsys-tarfile "$1" | tar -t | sed 's#^\./#/#' | grep -v '/$' | sort
}
same_list() { # same_list <deb> <期望的文件列表(换行分隔)>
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

# 缺依赖要被拒绝:单装 voice 而不装 common。dpkg 不查依赖,所以用 apt 的模拟安装(对本地包求解依赖,不改系统)。
apt-get -s install "./$VOICE" >/work/dry.log 2>&1; rc=$?
check $([ $rc -ne 0 ]; echo $?) "voice alone without common is refused (apt cannot satisfy its dependency)"
grep "$P-common" /work/dry.log >/dev/null; check $? "and the refusal names the missing common package"

run_harness() { # run_harness <二进制> <场景>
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

# 构建时没给维护者:cpack 必须失败并说明原因(Maintainer 是必填字段,仓库里不替发行者写)。在同一个构建树里重新配置,不带维护者。
(cd /work/pkg && cmake -DPINSHUO_PACKAGE_MAINTAINER= . >/work/cmake-nomaint.log 2>&1 && rm -f ./*.deb && cpack -G DEB >/work/cpack-nomaint.log 2>&1); rc=$?
nomaint=1; [ $rc -ne 0 ] && grep -qi maintainer /work/cpack-nomaint.log && nomaint=0
check $nomaint "cpack -G DEB without a configured maintainer fails and says why, instead of inventing one"

if [ "$failed" -gt 0 ]; then echo "package: $failed check(s) FAILED" >&2; exit 1; fi
echo "package: all checks passed"
