#!/bin/bash
# 在构建容器里运行:构建 pinshuo-ui 的发行包(RPM 或 DEB),检查包里装了什么、依赖什么、Qt 链接得对不对,
# 再把它装进这个容器、卸载、确认什么都没留下;最后把包复制到 /out,交给干净容器做安装检查(package-install-check.sh)。
# 由 run-in-container.sh package 和 package-deb 调用。源码在 /src(只读),构建在 /work/pkg,产物目录 /out。
# 不用 set -e:每项检查失败都要记下来、继续往下,最后统一汇总。
set -uo pipefail

KIND=${1:?usage: package-check.sh <rpm|deb>}
failed=0
check() { # check <0 表示通过> <说明>
    if [ "$1" -eq 0 ]; then echo "PASS $2"; else echo "FAIL $2"; failed=$((failed + 1)); fi
}
files_of() { # files_of <包>:包里的文件(不含目录),绝对路径
    case $KIND in
    rpm) rpm -qlp "$1" | sort ;;
    deb) dpkg-deb --fsys-tarfile "$1" | tar -t | sed 's#^\./#/#' | grep -v '/$' | sort ;;
    esac
}

EXTRA=()
[ "$KIND" = deb ] && EXTRA=(-DPINSHUO_PACKAGE_MAINTAINER="Pinshuo test build <test@invalid>")
cmake -S /src/frontends/ui -B /work/pkg -G Ninja -DCMAKE_BUILD_TYPE=Release -DCMAKE_INSTALL_PREFIX=/usr \
    -DPINSHUO_CARGO_TARGET_DIR=/work/target "${EXTRA[@]}" >/work/cmake.log 2>&1 || { tail -30 /work/cmake.log; echo "FAIL cmake"; exit 1; }
cmake --build /work/pkg >/work/build.log 2>&1 || { grep -Ev "Wsfinae-incomplete|^warning: pinshuo-ui@" /work/build.log | tail -40; echo "FAIL build"; exit 1; }
(cd /work/pkg && cpack -G "${KIND^^}" >/work/cpack.log 2>&1) || { tail -40 /work/cpack.log; echo "FAIL cpack"; exit 1; }
cd /work/pkg
PKG=$(ls pinshuo-ui*."$KIND")
check $([ "$(ls -1 pinshuo-ui*."$KIND" | wc -l)" -eq 1 ]; echo $?) "exactly one package: $PKG"

# --- 里面有什么 ---
EXPECTED="/usr/bin/pinshuo-ui
/usr/share/doc/pinshuo-ui/LICENSE
/usr/share/doc/pinshuo-ui/NOTICE
/usr/share/doc/pinshuo-ui/THIRD-PARTY-NOTICES.md
/usr/share/applications/pinshuo-ui.desktop
/usr/share/icons/hicolor/scalable/apps/pinshuo-ui.svg"
# RPM 的清单里还有它拥有的目录(/usr/share/doc/pinshuo-ui):它是这个包独有的,算进期望;DEB 的清单已经去掉了目录。
[ "$KIND" = rpm ] && EXPECTED="$EXPECTED
/usr/share/doc/pinshuo-ui"
actual=$(files_of "$PKG")
if [ "$actual" = "$(printf '%s\n' "$EXPECTED" | sort)" ]; then check 0 "the package holds the executable, the license, the notices, the desktop entry and the icon, nothing else"
else echo "--- expected"; echo "$EXPECTED"; echo "--- actual"; echo "$actual"; check 1 "the package file list"; fi

# --- 依赖 ---
case $KIND in
rpm)
    reqs=$(rpm -qp --requires "$PKG")
    sugg=$(rpm -qp --suggests "$PKG" 2>/dev/null || true)
    ;;
deb)
    reqs=$(dpkg-deb -f "$PKG" Depends | tr ',' '\n' | sed 's/^ *//')
    sugg=$(dpkg-deb -f "$PKG" Suggests 2>/dev/null || true)
    check $(dpkg-deb -f "$PKG" Maintainer | grep -q "test@invalid"; echo $?) "the maintainer comes from the build, not from the repository"
    ;;
esac
echo "--- requires"; echo "$reqs"
echo "$reqs" | grep -q "libQt6Core\|libqt6core" ; check $? "the Qt core library is a dependency (Qt is linked dynamically, not bundled)"
echo "$reqs" | grep -q "libQt6Qml\|libqt6qml" ; check $? "the Qt Qml library is a dependency"
case $KIND in
rpm)
    echo "$reqs" | grep -qx "qt6-qtwayland" ; check $? "qt6-qtwayland (the Wayland platform plugin) is required"
    echo "$reqs" | grep -qx "layer-shell-qt" ; check $? "layer-shell-qt (the overlay platform plugin) is required"
    ;;
deb)
    echo "$reqs" | grep -qx "qt6-wayland" ; check $? "qt6-wayland (the Wayland platform plugin) is a dependency"
    echo "$reqs" | grep -qx "layer-shell-qt" ; check $? "layer-shell-qt (the overlay platform plugin) is a dependency"
    echo "$reqs" | grep -qx "qml6-module-qtquick" ; check $? "qml6-module-qtquick (the QML module main.qml imports) is a dependency"
    echo "$reqs" | grep -qx "qml6-module-qt-labs-platform" ; check $? "qml6-module-qt-labs-platform (the tray module) is a dependency"
    ;;
esac
! echo "$reqs" | grep -qi "fcitx\|ibus\|pinshuo" ; check $? "the helper depends on no input method framework and no other pinshuo package"

# --- Qt 的链接方式(合规清单 2.1)---
# 取包里的可执行文件本身(已 strip),不是构建目录里的。
mkdir -p /work/x && cd /work/x
case $KIND in
rpm) rpm2cpio "/work/pkg/$PKG" | cpio -idm --quiet ;;
deb) dpkg-deb -x "/work/pkg/$PKG" . ;;
esac
EXE=/work/x/usr/bin/pinshuo-ui
check $([ -x "$EXE" ]; echo $?) "the executable is in the package and is executable"
libs=$(ldd "$EXE")
missing=$(echo "$libs" | grep "not found" || true)
[ -z "$missing" ]; check $? "every shared library resolves"
echo "$libs" | grep -q "libQt6Core\.so"; check $? "Qt Core is linked as a shared library"
qtlibs=$(echo "$libs" | awk '{print $1}' | grep "^libQt6" || true)
echo "--- Qt libraries linked:"; echo "$qtlibs"
# Qt 6.12 官方许可证页的"仅 GPL"模块(docs/compliance/qt-lgpl.md 第 1 节),按库名比对,命中即失败。
gpl_only='Qt6(CanvasPainter|Coap|Graphs|Grpc|HttpServer|Lottie|Mqtt|NetworkAuth|QmlCompiler|Quick3D|QuickTimeline|VirtualKeyboard|WaylandCompositor)'
! echo "$qtlibs" | grep -E "$gpl_only" ; check $? "no GPL-only Qt module is linked"
! strings "$EXE" | grep -qE "libQt6(WaylandCompositor|QuickTimeline|VirtualKeyboard)" ; check $? "the executable names no GPL-only Qt module"
# 静态链接的 Qt 会让 libQt6Core 不出现在 ldd 里,上面已经查过;再确认可执行文件里没有内嵌 Qt 的版本串以外的整库(体积粗查)。
size=$(stat -c %s "$EXE")
echo "executable size: $size bytes"
check $([ "$size" -lt 60000000 ]; echo $?) "the executable is far too small to contain a static Qt (under 60 MB)"
"$EXE" --version | grep -qx "pinshuo-ui 0.1.0"; check $? "--version prints the package version"

# --- 安装、卸载、什么都不留 ---
cd /work/pkg
before=$(find /usr /etc -type f 2>/dev/null | sort | md5sum)
case $KIND in
rpm) rpm -i --nosignature --nodeps "$PKG" >/work/install.log 2>&1 ;; # 构建容器里依赖的开发包已经装了;依赖是否够用由干净容器检查
deb) dpkg -i --force-depends "$PKG" >/work/install.log 2>&1 ;;
esac
check $? "the package installs"
check $([ -x /usr/bin/pinshuo-ui ]; echo $?) "the installed executable is where the package says"
# 桌面条目的 Icon 要指向包里装的那个图标,Exec 要指向装好的程序;文件格式合法(有 desktop-file-validate 时才查)。
ENTRY=/usr/share/applications/pinshuo-ui.desktop
grep -qx "Icon=pinshuo-ui" "$ENTRY" && [ -f /usr/share/icons/hicolor/scalable/apps/pinshuo-ui.svg ]; check $? "the desktop entry names the icon the package installs"
grep -qx "Exec=pinshuo-ui" "$ENTRY"; check $? "the desktop entry starts the installed executable"
if command -v desktop-file-validate >/dev/null; then desktop-file-validate "$ENTRY"; check $? "the desktop entry is valid"; fi
case $KIND in
rpm) rpm -e pinshuo-ui >/work/remove.log 2>&1 ;;
deb) dpkg -r pinshuo-ui >/work/remove.log 2>&1 ;;
esac
check $? "the package removes"
after=$(find /usr /etc -type f 2>/dev/null | sort | md5sum)
check $([ "$before" = "$after" ]; echo $?) "removing it leaves no file behind"
check $([ ! -e /usr/share/doc/pinshuo-ui ] && [ ! -e /usr/bin/pinshuo-ui ]; echo $?) "its directories are gone too"

mkdir -p /out && cp "/work/pkg/$PKG" /out/ && echo "package: /out/$PKG"
if [ "$failed" -gt 0 ]; then echo "package($KIND): $failed check(s) FAILED" >&2; exit 1; fi
echo "package($KIND): all checks passed"
