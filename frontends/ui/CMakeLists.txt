# Release packages (RPM and DEB) for the pinshuo-ui helper process. The program itself is built by Cargo (Rust + cxx-qt + Qt Quick). This file does three things only:
# run cargo build --release, install the output under the prefix, and pack it into one package with CPack.
# Daily development does not need it: daily build and test use frontends/ui/tests/run-in-container.sh build|test.
#
# One package, no components: the helper is one executable plus two documents, with no part that can be installed separately. The package name pinshuo-ui is the name that the voice and pinyin packages of the fcitx5 and IBus frontends list in "Suggests" (decision 0004).
# Shared library dependencies (Qt, layer-shell-qt, wayland-client) are computed from the ELF files automatically by rpmbuild (RPM) or dpkg-shlibdeps (DEB).
# Other runtime dependencies, which ELF cannot show, are declared here: the Qt Wayland platform plugin, the QML modules, and the layer-shell platform plugin.
# Qt is supplied by the distribution; this file only declares the dependency (docs/compliance/qt-lgpl.md 2.4).
#
# Build: cmake -S frontends/ui -B <build dir> -DCMAKE_INSTALL_PREFIX=/usr -DCMAKE_BUILD_TYPE=Release, then in the build dir:
#   cmake --build .
#   cpack -G RPM
#   cpack -G DEB     needs -DPINSHUO_PACKAGE_MAINTAINER="Name <email>" at configure time: the DEB Maintainer field is required, and the repository does not fill it in for the distributor.
# Network needed: cargo downloads crates (Cargo.lock pins the versions; the build adds --locked).
cmake_minimum_required(VERSION 3.20)
project(pinshuo-ui VERSION 0.1.0 LANGUAGES NONE)

include(GNUInstallDirs)

# The package version must match Cargo.toml: --version prints Cargo's, and the package manager reads the one here.
file(READ "${CMAKE_CURRENT_SOURCE_DIR}/Cargo.toml" cargo_toml)
if(NOT cargo_toml MATCHES "\nversion = \"([^\"]+)\"")
    message(FATAL_ERROR "no version in Cargo.toml")
endif()
if(NOT CMAKE_MATCH_1 STREQUAL PROJECT_VERSION)
    message(FATAL_ERROR "Cargo.toml version ${CMAKE_MATCH_1} differs from the package version ${PROJECT_VERSION}; change both")
endif()

find_program(PINSHUO_CARGO cargo REQUIRED)
set(PINSHUO_CARGO_TARGET_DIR "${CMAKE_BINARY_DIR}/cargo" CACHE PATH "Where cargo puts its build output")

add_custom_target(pinshuo-ui ALL
    COMMAND "${CMAKE_COMMAND}" -E env "CARGO_TARGET_DIR=${PINSHUO_CARGO_TARGET_DIR}"
            "${PINSHUO_CARGO}" build --release --locked
    WORKING_DIRECTORY "${CMAKE_CURRENT_SOURCE_DIR}"
    COMMENT "cargo build --release (pinshuo-ui)"
    USES_TERMINAL)

install(PROGRAMS "${PINSHUO_CARGO_TARGET_DIR}/release/pinshuo-ui" DESTINATION "${CMAKE_INSTALL_BINDIR}")
install(FILES "${CMAKE_CURRENT_SOURCE_DIR}/../../LICENSE" "${CMAKE_CURRENT_SOURCE_DIR}/../../NOTICE"
              "${CMAKE_CURRENT_SOURCE_DIR}/packaging/THIRD-PARTY-NOTICES.md"
        DESTINATION "${CMAKE_INSTALL_DOCDIR}")
# Icon and desktop entry: the settings window uses them in the taskbar and title bar. On Wayland, Qt sets the app id to the program name pinshuo-ui, and the desktop finds pinshuo-ui.desktop by it.
# The icon and the input method frontend use the same design (one copy each), but are installed as pinshuo-ui.svg: the frontend package owns pinshuo.svg, and two packages cannot own the same path (DEB rejects it).
install(FILES "${CMAKE_CURRENT_SOURCE_DIR}/icons/pinshuo.svg"
        DESTINATION "${CMAKE_INSTALL_DATADIR}/icons/hicolor/scalable/apps" RENAME "pinshuo-ui.svg")
install(FILES "${CMAKE_CURRENT_SOURCE_DIR}/packaging/pinshuo-ui.desktop" DESTINATION "${CMAKE_INSTALL_DATADIR}/applications")

set(release "1")
set(summary "Pinshuo UI helper: candidate card and voice panel")
set(description "Draws the Pinshuo candidate card, voice panel and status notices in a separate Qt Quick process, so the input method plugins do not link Qt. Optional: without it the pinyin and voice frontends fall back to the input method framework's own candidate window and preedit. Started on demand by the fcitx5 and IBus frontends.")

set(CPACK_GENERATOR "RPM")
set(CPACK_PACKAGE_NAME "pinshuo-ui")
# Release builds override the package version with -DPINSHUO_RELEASE_VERSION=x.y.z (taken from the release tag). If unset, the placeholder version in project() is used
# (it must match the version in Cargo.toml, checked above).
set(PINSHUO_RELEASE_VERSION "" CACHE STRING "Version of the packages; empty means the project version")
if(PINSHUO_RELEASE_VERSION)
    set(CPACK_PACKAGE_VERSION "${PINSHUO_RELEASE_VERSION}")
else()
    set(CPACK_PACKAGE_VERSION "${PROJECT_VERSION}")
endif()
set(CPACK_PACKAGE_CONTACT "")
set(CPACK_PACKAGING_INSTALL_PREFIX "${CMAKE_INSTALL_PREFIX}")
set(CPACK_STRIP_FILES ON)

# --- RPM ---
set(CPACK_RPM_PACKAGE_RELEASE "${release}")
set(CPACK_RPM_PACKAGE_LICENSE "Apache-2.0")
set(CPACK_RPM_FILE_NAME "RPM-DEFAULT")
set(CPACK_RPM_PACKAGE_SUMMARY "${summary}")
set(CPACK_RPM_PACKAGE_DESCRIPTION "${description}")
# Runtime dependencies that ELF cannot show: the Qt Wayland platform plugin (qt6-qtwayland) and the layer-shell platform plugin (layer-shell-qt,
# its interface library is already pulled in by the ELF dependency, and the plugin is in the same package). The QML modules are in qt6-qtdeclarative, also pulled in by the ELF dependency.
# The icon theme and desktop entry directories belong to hicolor-icon-theme and the desktop environment; this package only puts files in them. Its documentation directory is its own.
set(CPACK_RPM_EXCLUDE_FROM_AUTO_FILELIST_ADDITION
    "${CMAKE_INSTALL_FULL_DATADIR}/applications" "${CMAKE_INSTALL_FULL_DATADIR}/icons" "${CMAKE_INSTALL_FULL_DATADIR}/icons/hicolor"
    "${CMAKE_INSTALL_FULL_DATADIR}/icons/hicolor/scalable" "${CMAKE_INSTALL_FULL_DATADIR}/icons/hicolor/scalable/apps")
set(CPACK_RPM_PACKAGE_REQUIRES "qt6-qtwayland, layer-shell-qt")

# --- DEB ---
set(CPACK_DEBIAN_PACKAGE_RELEASE "${release}")
set(CPACK_DEBIAN_FILE_NAME "DEB-DEFAULT")
set(CPACK_DEBIAN_PACKAGE_SECTION "utils")
set(CPACK_DEBIAN_PACKAGE_DESCRIPTION "${summary}\n ${description}")
set(CPACK_DEBIAN_PACKAGE_SHLIBDEPS ON)
# Debian splits the QML modules into separate packages; the ELF dependencies do not show QtQuick, or Qt.labs.platform used by the tray.
set(CPACK_DEBIAN_PACKAGE_DEPENDS "qml6-module-qtquick, qml6-module-qt-labs-platform, qt6-wayland, layer-shell-qt")
# The distributor sets PINSHUO_PACKAGE_MAINTAINER at configure time. If it is not given, it stays unset, and cpack -G DEB fails because the Maintainer is missing (this is intended).
if(PINSHUO_PACKAGE_MAINTAINER)
    set(CPACK_DEBIAN_PACKAGE_MAINTAINER "${PINSHUO_PACKAGE_MAINTAINER}")
endif()

include(CPack)
