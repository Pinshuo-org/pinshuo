#!/bin/bash
# Runs inside the Fedora container started by build-rpm.sh (no network access): builds the eight RPMs from the spec, checks what each package contains and what it depends on,
# then installs all eight together (without --nodeps), checks that the libraries all resolve and that IBus recognises the two engines, then removes them and confirms nothing is left behind.
# Mounts: /dist (the source package and vendor package; output goes to /dist/rpm), /spec (packaging/rpm, read-only). Environment variables: VERSION, RELEASE.
# No set -e: each check's failure is recorded and the script continues, with a summary at the end.
set -uo pipefail

failed=0
t() { # t <description> <command...>: passes if the command succeeds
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
pkgs="pinshuo-fcitx5-common pinshuo-fcitx5-pinyin pinshuo-fcitx5-voice pinshuo-ibus-common pinshuo-ibus-pinyin pinshuo-ibus-voice pinshuo-ui pinshuo-services"
for p in $pkgs; do
    # A version number after the name starts with a digit, which excludes -debuginfo.
    matches=("$rpms"/"$p"-[0-9]*.rpm)
    [ "${#matches[@]}" = 1 ] && [ -f "${matches[0]}" ] || { echo "FAIL expected exactly one rpm for $p: ${matches[*]}"; exit 1; }
    rpm_of[$p]=${matches[0]}
done
# The main package pinshuo has no files and should not be generated; there should be no other binary packages beyond the eight (debuginfo and debugsource do not count).
extra=""
for f in "$rpms"/*.rpm; do
    b=${f##*/}
    case $b in
        *-debuginfo-* | *-debugsource-*) ;;
        pinshuo-fcitx5-common-[0-9]* | pinshuo-fcitx5-pinyin-[0-9]* | pinshuo-fcitx5-voice-[0-9]* | pinshuo-ibus-common-[0-9]* | pinshuo-ibus-pinyin-[0-9]* | pinshuo-ibus-voice-[0-9]* | pinshuo-ui-[0-9]* | pinshuo-services-[0-9]*) ;;
        *) extra="$extra $b" ;;
    esac
done
t "exactly the eight binary packages (extra:$extra)" test -z "$extra"

# The build-id links that Fedora adds automatically, and the directories unique to each package, are not extra.
files_match() { # files_match <package name> <expected files...>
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
SVC=/usr/libexec/pinshuo
SVC_BINS="$SVC/pinshuo-gateway $SVC/pinshuo-backend-wanxiang $SVC/pinshuo-init $SVC/pinshuo-healthcheck"
UNITS=/usr/lib/systemd/user
# shellcheck disable=SC2086 # $SVC_BINS is deliberately split into several arguments
t "pinshuo-services file list" files_match pinshuo-services $SVC $SVC_BINS "$UNITS/pinshuo-gateway.service" "$UNITS/pinshuo-wanxiang.service"

# ---- Dependencies ----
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
for lib in 'librime.so' '^librime-lua' '^librime-octagram'; do
    t "pinshuo-services requires $lib" grep -q "$lib" <(requires pinshuo-services)
done
t "pinshuo-services depends on no frontend, Qt or input method framework" not grep -Eq 'pinshuo-|Qt6|fcitx5|ibus' <(requires pinshuo-services)
t "fcitx5 voice alone without common is refused by rpm" not rpm -i --nosignature --test "${rpm_of[pinshuo-fcitx5-voice]}"
t "ibus voice alone without common is refused by rpm" not rpm -i --nosignature --test "${rpm_of[pinshuo-ibus-voice]}"

# ---- Install all eight together (without --nodeps): they must not conflict; the common package of each frontend carries an identical copy of the icon ----
echo "=== install all eight"
files=()
for p in $pkgs; do files+=("${rpm_of[$p]}"); done
t "all eight packages install together" rpm -i --nosignature "${files[@]}"
# shellcheck disable=SC2086 # $pkgs is deliberately split into several arguments
t "rpm -V is clean" test -z "$(rpm -V $pkgs)"
unresolved() { # print the libraries and programs that cannot resolve their dependencies once installed; print nothing if there are none
    local f
    for f in $LIB/libpinshuo.so $LIB/libpinshuo-voice.so $LIB/libpinshuo_fcitx5_core.so /usr/libexec/ibus-engine-pinshuo /usr/bin/pinshuo-ui $SVC_BINS; do
        ldd "$f" | grep 'not found' | sed "s|^|$f: |" || true
    done
}
t "installed libraries and programs resolve all their libraries" test -z "$(unresolved | tee /dev/stderr)"
t "the pinyin addon finds the installed core next to it" bash -c "ldd $LIB/libpinshuo.so | grep -q 'libpinshuo_fcitx5_core.so => $LIB/libpinshuo_fcitx5_core.so'"
t "the voice addon finds the installed core next to it" bash -c "ldd $LIB/libpinshuo-voice.so | grep -q 'libpinshuo_fcitx5_core.so => $LIB/libpinshuo_fcitx5_core.so'"
t "no test hooks shipped in the core" not bash -c "nm -D --defined-only $LIB/libpinshuo_fcitx5_core.so | grep -q ' pinshuo_test_'"
t "the core exports the C ABI (pinshuo_core_acquire)" bash -c "nm -D --defined-only $LIB/libpinshuo_fcitx5_core.so | grep -q ' pinshuo_core_acquire\$'"
t "the IBus engine links no C++ runtime, gRPC or protobuf" not bash -c "ldd /usr/libexec/ibus-engine-pinshuo | grep -Eq 'libgrpc|libprotobuf|libstdc\\+\\+'"
# The <exec> in the component file points at the installed engine, and <icon> is the installed icon.
t "the pinyin component points at the installed engine" grep -q "<exec>/usr/libexec/ibus-engine-pinshuo --engine pinshuo --ibus</exec>" $COMP/pinshuo.xml
t "the voice component points at the installed engine" grep -q "<exec>/usr/libexec/ibus-engine-pinshuo --engine pinshuo-voice --ibus</exec>" $COMP/pinshuo-voice.xml
t "the pinyin component names an icon file that exists" bash -c "[ \"\$(sed -n 's#.*<icon>\\(.*\\)</icon>.*#\\1#p' $COMP/pinshuo.xml)\" = '$IBUS_ICON' ] && [ -f '$IBUS_ICON' ]"
# --version prints the Cargo version compiled into the binary (the placeholder 0.1.0), not the package version: releases do not change Cargo.toml for the version number. It only checks that the binary runs and the format is right.
t "pinshuo-ui --version runs and prints a version" bash -c "QT_QPA_PLATFORM=offscreen /usr/bin/pinshuo-ui --version | grep -Eq '^pinshuo-ui [0-9]+[.][0-9]+[.][0-9]+'"
# pinshuo-services: the backend was built with librime (build.rs quietly drops the engine without the header), the programs run, and the units are valid.
t "the Wanxiang backend links librime" bash -c "ldd $SVC/pinshuo-backend-wanxiang | grep -q 'librime.so'"
t "the Gateway links nothing beyond the C runtime" test -z "$(ldd $SVC/pinshuo-gateway | grep -vE 'linux-vdso|ld-linux|libc\.so|libm\.so|libgcc_s|libpthread|libdl|librt' | tee /dev/stderr)"
for b in pinshuo-gateway pinshuo-backend-wanxiang; do
    t "$b --help runs" bash -c "$SVC/$b --help >/dev/null"
done
t "pinshuo-init supervises a command and passes on its exit code" bash -c "$SVC/pinshuo-init -- /usr/bin/true && ! $SVC/pinshuo-init -- /usr/bin/false"
# The user manager that verify sets up needs a runtime directory; the container has none.
t "the user units pass systemd-analyze verify" env XDG_RUNTIME_DIR="$(mktemp -d)" systemd-analyze --user verify --man=no "$UNITS/pinshuo-gateway.service" "$UNITS/pinshuo-wanxiang.service"
t "the units point at the installed programs" bash -c "grep -q '^ExecStart=$SVC/pinshuo-gateway ' $UNITS/pinshuo-gateway.service && grep -q '^ExecStart=$SVC/pinshuo-init --control auto -- $SVC/pinshuo-backend-wanxiang ' $UNITS/pinshuo-wanxiang.service"

# The real ibus-daemon recognises the two engines from the installed component files.
list_engines() {
    # shellcheck disable=SC2016 # the variables inside the quotes are expanded by the bash inside
    timeout 60 dbus-run-session -- bash -c '
        ibus-daemon --replace --panel disable --xim=false >/dev/null 2>&1 &
        for i in $(seq 1 100); do ibus list-engine 2>/dev/null | grep -q pinshuo && break; sleep 0.1; done
        ibus list-engine 2>/dev/null | grep pinshuo | awk "{print \$1}" | sort | tr "\n" " "' 2>/dev/null
}
engines=$(list_engines)
t "ibus lists both engines from the installed component files ('$engines')" test "$engines" = "pinshuo pinshuo-voice "

# ---- Uninstall ----
echo "=== remove"
t "fcitx5 common cannot be removed while pinyin or voice needs it" not rpm -e pinshuo-fcitx5-common
t "the IBus packages remove" rpm -e pinshuo-ibus-pinyin pinshuo-ibus-voice pinshuo-ibus-common
t "removing the IBus packages leaves fcitx5 and the shared icon in place" bash -c "[ ! -e /usr/libexec/ibus-engine-pinshuo ] && [ -e $LIB/libpinshuo.so ] && [ -e $ICON ] && [ ! -e $IBUS_ICON ]"
t "the rest removes" rpm -e pinshuo-fcitx5-pinyin pinshuo-fcitx5-voice pinshuo-fcitx5-common pinshuo-ui pinshuo-services
t "nothing of pinshuo is left on the system" bash -c "[ -z \"\$(rpm -qa 'pinshuo*')\" ] && ! ls $LIB/libpinshuo* $DATA/addon/pinshuo* $DATA/inputmethod/pinshuo* $COMP/pinshuo* /usr/bin/pinshuo-ui $ICON $IBUS_ICON $SVC $UNITS/pinshuo-* 2>/dev/null"

if [ "$failed" -gt 0 ]; then echo "rpm: $failed check(s) FAILED" >&2; exit 1; fi
echo "rpm: all checks passed"
