#!/bin/bash
# Runs in the build container: builds the pinshuo-ui release package (RPM or DEB) and checks what it installs, what it depends on, and whether Qt is linked correctly,
# then installs it into this container, removes it, and confirms nothing is left behind. Finally, it copies the package to /out for the clean-container install check (package-install-check.sh).
# Called by run-in-container.sh package and package-deb. Source is in /src (read-only), the build is in /work/pkg, and the output directory is /out.
# No set -e: each failed check is recorded and the script carries on, with a summary at the end.
set -uo pipefail

KIND=${1:?usage: package-check.sh <rpm|deb>}
failed=0
check() { # check <0 means pass> <description>
    if [ "$1" -eq 0 ]; then echo "PASS $2"; else echo "FAIL $2"; failed=$((failed + 1)); fi
}
files_of() { # files_of <pkg>: the files in the package (no directories), as absolute paths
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

# --- What is inside ---
EXPECTED="/usr/bin/pinshuo-ui
/usr/share/doc/pinshuo-ui/LICENSE
/usr/share/doc/pinshuo-ui/NOTICE
/usr/share/doc/pinshuo-ui/THIRD-PARTY-NOTICES.md
/usr/share/applications/pinshuo-ui.desktop
/usr/share/icons/hicolor/scalable/apps/pinshuo-ui.svg"
# The RPM file list also has the directory it owns (/usr/share/doc/pinshuo-ui). That directory belongs to this package alone, so it counts as expected; the DEB list has already dropped directories.
[ "$KIND" = rpm ] && EXPECTED="$EXPECTED
/usr/share/doc/pinshuo-ui"
actual=$(files_of "$PKG")
if [ "$actual" = "$(printf '%s\n' "$EXPECTED" | sort)" ]; then check 0 "the package holds the executable, the license, the notices, the desktop entry and the icon, nothing else"
else echo "--- expected"; echo "$EXPECTED"; echo "--- actual"; echo "$actual"; check 1 "the package file list"; fi

# --- Dependencies ---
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

# --- How Qt is linked (compliance checklist 2.1) ---
# Take the executable from inside the package (already stripped), not the one in the build directory.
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
# The "GPL-only" modules on the official Qt 6.12 license page (docs/compliance/qt-lgpl.md, section 1), matched by library name; a match fails the check.
gpl_only='Qt6(CanvasPainter|Coap|Graphs|Grpc|HttpServer|Lottie|Mqtt|NetworkAuth|QmlCompiler|Quick3D|QuickTimeline|VirtualKeyboard|WaylandCompositor)'
! echo "$qtlibs" | grep -E "$gpl_only" ; check $? "no GPL-only Qt module is linked"
! strings "$EXE" | grep -qE "libQt6(WaylandCompositor|QuickTimeline|VirtualKeyboard)" ; check $? "the executable names no GPL-only Qt module"
# A statically linked Qt would keep libQt6Core out of ldd (already checked above). This also confirms the executable does not embed a whole Qt library beyond version strings (a rough size check).
size=$(stat -c %s "$EXE")
echo "executable size: $size bytes"
check $([ "$size" -lt 60000000 ]; echo $?) "the executable is far too small to contain a static Qt (under 60 MB)"
"$EXE" --version | grep -qx "pinshuo-ui 0.1.0"; check $? "--version prints the package version"

# --- Install, remove, leave nothing behind ---
cd /work/pkg
before=$(find /usr /etc -type f 2>/dev/null | sort | md5sum)
case $KIND in
rpm) rpm -i --nosignature --nodeps "$PKG" >/work/install.log 2>&1 ;; # The development packages the package needs are already installed in the build container; whether the dependencies are enough is checked in the clean container
deb) dpkg -i --force-depends "$PKG" >/work/install.log 2>&1 ;;
esac
check $? "the package installs"
check $([ -x /usr/bin/pinshuo-ui ]; echo $?) "the installed executable is where the package says"
# The desktop entry's Icon must point to the icon the package installs, and Exec to the installed program; the file format must be valid (checked only when desktop-file-validate is available).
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
