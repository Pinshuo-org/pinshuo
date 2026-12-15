#!/bin/bash
# 在 build-rpm.sh 起的 Fedora 容器里运行(没有网络):按 spec 构建七个 RPM,检查每个包装了什么、依赖什么,
# 再七个一起装进系统(不带 --nodeps),检查库都能解析、IBus 能认出两个引擎,卸载并确认什么都没留下。
# 挂载:/dist(源码包、vendor 包,产物写到 /dist/rpm)、/spec(packaging/rpm,只读)。环境变量:VERSION、RELEASE。
# 不用 set -e:每项检查失败都要记下来、继续往下,最后统一汇总。
set -uo pipefail

failed=0
t() { # t <说明> <命令...>:命令成功算通过
    local desc=$1
    shift
    if "$@"; then echo "PASS $desc"; else echo "FAIL $desc"; failed=$((failed + 1)); fi
}
not() { ! "$@"; }

mkdir -p /root/rpmbuild/SOURCES /dist/rpm
cp "/dist/pinshuo-$VERSION.tar.gz" "/dist/pinshuo-$VERSION-vendor.tar.xz" /root/rpmbuild/SOURCES/
rpmbuild -ba /spec/pinshuo.spec --define "pkgversion $VERSION" --define "pkgrelease $RELEASE" >/tmp/rpmbuild.log 2>&1 \
    || { tail -80 /tmp/rpmbuild.log; echo "FAIL rpmbuild"; exit 1; }
rm -f /dist/rpm/*.rpm
cp /root/rpmbuild/RPMS/*/*.rpm /root/rpmbuild/SRPMS/*.rpm /dist/rpm/

rpms=$(echo /root/rpmbuild/RPMS/*/)
declare -A rpm_of
pkgs="pinshuo-fcitx5-common pinshuo-fcitx5-pinyin pinshuo-fcitx5-voice pinshuo-ibus-common pinshuo-ibus-pinyin pinshuo-ibus-voice pinshuo-ui"
for p in $pkgs; do
    # 名字后的版本号以数字开头,把 -debuginfo 排除在外。
    matches=("$rpms"/"$p"-[0-9]*.rpm)
    [ "${#matches[@]}" = 1 ] && [ -f "${matches[0]}" ] || { echo "FAIL expected exactly one rpm for $p: ${matches[*]}"; exit 1; }
    rpm_of[$p]=${matches[0]}
done
# 主包 pinshuo 没有文件,不应该生成;七个包之外也不应该有别的二进制包(debuginfo 和 debugsource 不算)。
extra=""
for f in "$rpms"/*.rpm; do
    b=${f##*/}
    case $b in
        *-debuginfo-* | *-debugsource-*) ;;
        pinshuo-fcitx5-common-[0-9]* | pinshuo-fcitx5-pinyin-[0-9]* | pinshuo-fcitx5-voice-[0-9]* | pinshuo-ibus-common-[0-9]* | pinshuo-ibus-pinyin-[0-9]* | pinshuo-ibus-voice-[0-9]* | pinshuo-ui-[0-9]*) ;;
        *) extra="$extra $b" ;;
    esac
done
t "exactly the seven binary packages (extra:$extra)" test -z "$extra"

# Fedora 自动加的 build-id 链接和各包独有的目录不算多余。
files_match() { # files_match <包名> <期望的文件...>
    local pkg=$1 want have
    shift
    want=$(printf '%s\n' "$@" "/usr/share/licenses/$pkg/LICENSE" "/usr/share/licenses/$pkg/NOTICE" | sort)
    have=$(rpm -qlp "${rpm_of[$pkg]}" | grep -vE "^/usr/lib/\.build-id|^/usr/share/licenses/$pkg\$" | sort)
    [ "$want" = "$have" ] && return 0
    echo "--- expected"; echo "$want"; echo "--- actual"; echo "$have"
    return 1
}
LIB=/usr/lib64/fcitx5
DATA=/usr/share/fcitx5
ICON=/usr/share/icons/hicolor/scalable/apps/pinshuo.svg
IBUS_ICON=/usr/share/icons/hicolor/scalable/apps/ibus-pinshuo.svg
COMP=/usr/share/ibus/component
t "pinshuo-fcitx5-common file list" files_match pinshuo-fcitx5-common "$LIB/libpinshuo_fcitx5_core.so" "$ICON"
t "pinshuo-fcitx5-pinyin file list" files_match pinshuo-fcitx5-pinyin "$LIB/libpinshuo.so" "$DATA/addon/pinshuo.conf" "$DATA/inputmethod/pinshuo.conf"
t "pinshuo-fcitx5-voice file list" files_match pinshuo-fcitx5-voice "$LIB/libpinshuo-voice.so" "$DATA/addon/pinshuo-voice.conf"
t "pinshuo-ibus-common file list" files_match pinshuo-ibus-common /usr/libexec/ibus-engine-pinshuo "$IBUS_ICON"
t "pinshuo-ibus-pinyin file list" files_match pinshuo-ibus-pinyin "$COMP/pinshuo.xml"
t "pinshuo-ibus-voice file list" files_match pinshuo-ibus-voice "$COMP/pinshuo-voice.xml"
t "pinshuo-ui file list" files_match pinshuo-ui /usr/bin/pinshuo-ui /usr/share/applications/pinshuo-ui.desktop \
    /usr/share/icons/hicolor/scalable/apps/pinshuo-ui.svg /usr/share/doc/pinshuo-ui /usr/share/doc/pinshuo-ui/THIRD-PARTY-NOTICES.md

# ---- 依赖 ----
requires() { rpm -qp --requires "${rpm_of[$1]}"; }
suggests() { rpm -qp --suggests "${rpm_of[$1]}"; }
for fw in fcitx5 ibus; do
    for c in pinyin voice; do
        p=pinshuo-$fw-$c
        t "$p requires the same version of common" grep -qE "^pinshuo-$fw-common = $VERSION-$RELEASE" <(requires "$p")
        t "$p suggests pinshuo-ui" grep -q '^pinshuo-ui$' <(suggests "$p")
        t "$p does not require its sibling" not grep -qE "^pinshuo-$fw-(pinyin|voice)" <(requires "$p")
    done
done
t "pinshuo-fcitx5-pinyin requires fcitx5" grep -q '^fcitx5' <(requires pinshuo-fcitx5-pinyin)
t "pinshuo-ibus-pinyin requires ibus" grep -q '^ibus' <(requires pinshuo-ibus-pinyin)
t "pinshuo-ibus-common requires libibus (computed from the ELF)" grep -q 'libibus' <(requires pinshuo-ibus-common)
for p in pinshuo-fcitx5-common pinshuo-fcitx5-pinyin pinshuo-fcitx5-voice pinshuo-ibus-common; do
    t "$p has no gRPC/protobuf/abseil runtime dependency" not grep -Eiq 'grpc|protobuf|absl' <(requires "$p")
done
t "the fcitx5 core requires nothing of fcitx5 (C ABI only)" not grep -q fcitx5 <(requires pinshuo-fcitx5-common)
for lib in libQt6Core libQt6Qml qt6-qtwayland layer-shell-qt; do
    t "pinshuo-ui requires $lib" grep -q "$lib" <(requires pinshuo-ui)
done
t "fcitx5 voice alone without common is refused by rpm" not rpm -i --nosignature --test "${rpm_of[pinshuo-fcitx5-voice]}"
t "ibus voice alone without common is refused by rpm" not rpm -i --nosignature --test "${rpm_of[pinshuo-ibus-voice]}"

# ---- 七个一起装(不带 --nodeps):同时装不能冲突;两个前端的 common 各带一份内容相同的图标 ----
echo "=== install all seven"
files=()
for p in $pkgs; do files+=("${rpm_of[$p]}"); done
t "all seven packages install together" rpm -i --nosignature "${files[@]}"
# shellcheck disable=SC2086 # $pkgs 故意拆成多个参数
t "rpm -V is clean" test -z "$(rpm -V $pkgs)"
unresolved() { # 打印装好的库和程序里找不到的依赖,没有就什么也不打印
    local f
    for f in $LIB/libpinshuo.so $LIB/libpinshuo-voice.so $LIB/libpinshuo_fcitx5_core.so /usr/libexec/ibus-engine-pinshuo /usr/bin/pinshuo-ui; do
        ldd "$f" | grep 'not found' | sed "s|^|$f: |" || true
    done
}
t "installed libraries and programs resolve all their libraries" test -z "$(unresolved | tee /dev/stderr)"
t "the pinyin addon finds the installed core next to it" bash -c "ldd $LIB/libpinshuo.so | grep -q 'libpinshuo_fcitx5_core.so => $LIB/libpinshuo_fcitx5_core.so'"
t "the voice addon finds the installed core next to it" bash -c "ldd $LIB/libpinshuo-voice.so | grep -q 'libpinshuo_fcitx5_core.so => $LIB/libpinshuo_fcitx5_core.so'"
t "no test hooks shipped in the core" not bash -c "nm -D --defined-only $LIB/libpinshuo_fcitx5_core.so | grep -q ' pinshuo_test_'"
t "the core exports the C ABI (pinshuo_core_acquire)" bash -c "nm -D --defined-only $LIB/libpinshuo_fcitx5_core.so | grep -q ' pinshuo_core_acquire\$'"
t "the IBus engine links no C++ runtime, gRPC or protobuf" not bash -c "ldd /usr/libexec/ibus-engine-pinshuo | grep -Eq 'libgrpc|libprotobuf|libstdc\\+\\+'"
# 组件文件里的 <exec> 指向装好的引擎,<icon> 是装好的图标。
t "the pinyin component points at the installed engine" grep -q "<exec>/usr/libexec/ibus-engine-pinshuo --engine pinshuo --ibus</exec>" $COMP/pinshuo.xml
t "the voice component points at the installed engine" grep -q "<exec>/usr/libexec/ibus-engine-pinshuo --engine pinshuo-voice --ibus</exec>" $COMP/pinshuo-voice.xml
t "the pinyin component names an icon file that exists" bash -c "[ \"\$(sed -n 's#.*<icon>\\(.*\\)</icon>.*#\\1#p' $COMP/pinshuo.xml)\" = '$IBUS_ICON' ] && [ -f '$IBUS_ICON' ]"
# --version 打印编进二进制的 Cargo 版本(占位的 0.1.0),不是包版本:发布不为版本号去改 Cargo.toml。只检查能运行、格式对。
t "pinshuo-ui --version runs and prints a version" bash -c "QT_QPA_PLATFORM=offscreen /usr/bin/pinshuo-ui --version | grep -Eq '^pinshuo-ui [0-9]+[.][0-9]+[.][0-9]+'"

# 真的 ibus-daemon 按装好的组件文件认出两个引擎。
list_engines() {
    # shellcheck disable=SC2016 # 引号里的变量是给里面的 bash 展开的
    timeout 60 dbus-run-session -- bash -c '
        ibus-daemon --replace --panel disable --xim=false >/dev/null 2>&1 &
        for i in $(seq 1 100); do ibus list-engine 2>/dev/null | grep -q pinshuo && break; sleep 0.1; done
        ibus list-engine 2>/dev/null | grep pinshuo | awk "{print \$1}" | sort | tr "\n" " "' 2>/dev/null
}
engines=$(list_engines)
t "ibus lists both engines from the installed component files ('$engines')" test "$engines" = "pinshuo pinshuo-voice "

# ---- 卸载 ----
echo "=== remove"
t "fcitx5 common cannot be removed while pinyin or voice needs it" not rpm -e pinshuo-fcitx5-common
t "the IBus packages remove" rpm -e pinshuo-ibus-pinyin pinshuo-ibus-voice pinshuo-ibus-common
t "removing the IBus packages leaves fcitx5 and the shared icon in place" bash -c "[ ! -e /usr/libexec/ibus-engine-pinshuo ] && [ -e $LIB/libpinshuo.so ] && [ -e $ICON ] && [ ! -e $IBUS_ICON ]"
t "the rest removes" rpm -e pinshuo-fcitx5-pinyin pinshuo-fcitx5-voice pinshuo-fcitx5-common pinshuo-ui
t "nothing of pinshuo is left on the system" bash -c "[ -z \"\$(rpm -qa 'pinshuo*')\" ] && ! ls $LIB/libpinshuo* $DATA/addon/pinshuo* $DATA/inputmethod/pinshuo* $COMP/pinshuo* /usr/bin/pinshuo-ui $ICON $IBUS_ICON 2>/dev/null"

if [ "$failed" -gt 0 ]; then echo "rpm: $failed check(s) FAILED" >&2; exit 1; fi
echo "rpm: all checks passed"
