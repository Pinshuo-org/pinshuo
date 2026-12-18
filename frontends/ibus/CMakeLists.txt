# Install and packaging driver for the IBus frontend (decision 0020). The engine is pure Rust, built by cargo; nothing here compiles C or C++ (LANGUAGES NONE):
# it only does three things: runs the cargo build, installs files per component (install), and produces RPM and DEB with CPack.
# Engine development and testing do not use it: see tests/run-in-container.sh.
#
# Build and package (in a container, see tests/package-check.sh; on the host you need cargo and the libibus development package):
#   cmake -S frontends/ibus -B build -DCMAKE_BUILD_TYPE=Release -DCMAKE_INSTALL_PREFIX=/usr
#   cmake --build build && (cd build && cpack -G RPM)
# The cargo build uses the Cargo workspace at the repo root (--locked; dependency versions are pinned by the root Cargo.lock).
cmake_minimum_required(VERSION 3.18)
project(pinshuo_ibus VERSION 0.1.0 LANGUAGES NONE)

include(GNUInstallDirs)

find_program(PINSHUO_CARGO cargo REQUIRED)
# cargo build output directory. If the CARGO_TARGET_DIR environment variable is set, use it (the test container reuses a cache volume); otherwise put it in the build directory.
if(DEFINED ENV{CARGO_TARGET_DIR} AND NOT "$ENV{CARGO_TARGET_DIR}" STREQUAL "")
    set(PINSHUO_CARGO_TARGET_DIR "$ENV{CARGO_TARGET_DIR}" CACHE PATH "cargo target directory")
else()
    set(PINSHUO_CARGO_TARGET_DIR "${CMAKE_CURRENT_BINARY_DIR}/cargo-target" CACHE PATH "cargo target directory")
endif()
set(PINSHUO_ENGINE_BIN "${PINSHUO_CARGO_TARGET_DIR}/release/ibus-engine-pinshuo")

# Engine process. ibus-daemon starts it per the component file <exec>. cargo runs on every build (it decides for itself whether to rebuild).
add_custom_target(ibus-engine-pinshuo ALL
    COMMAND "${CMAKE_COMMAND}" -E env "CARGO_TARGET_DIR=${PINSHUO_CARGO_TARGET_DIR}"
            "${PINSHUO_CARGO}" build --release --locked --bin ibus-engine-pinshuo
            --manifest-path "${CMAKE_CURRENT_SOURCE_DIR}/Cargo.toml"
    BYPRODUCTS "${PINSHUO_ENGINE_BIN}"
    COMMENT "cargo build --release ibus-engine-pinshuo"
    USES_TERMINAL)

# Two component files, so the pinyin engine and the voice-only engine can be packaged and installed separately. <exec> is the installed engine path, <icon> the installed icon path.
set(PINSHUO_ENGINE_EXEC "${CMAKE_INSTALL_FULL_LIBEXECDIR}/ibus-engine-pinshuo")
set(PINSHUO_ICON "${CMAKE_INSTALL_FULL_DATADIR}/icons/hicolor/scalable/apps/ibus-pinshuo.svg")
configure_file(src/pinshuo.xml.in "${CMAKE_CURRENT_BINARY_DIR}/install/pinshuo.xml" @ONLY)
configure_file(src/pinshuo-voice.xml.in "${CMAKE_CURRENT_BINARY_DIR}/install/pinshuo-voice.xml" @ONLY)

# Components: common (engine program and icon), pinyin, voice. The pinyin and voice packages depend on common.
install(PROGRAMS "${PINSHUO_ENGINE_BIN}" DESTINATION "${CMAKE_INSTALL_LIBEXECDIR}" COMPONENT common)
# Icon written by both component files. Like the engine program, it lives in common, so whichever engine package is installed can find it.
# Installed as ibus-pinshuo.svg: the fcitx5 frontend package owns pinshuo.svg, and two packages cannot own the same path (DEB rejects it; installing both frontends would fail).
install(FILES icons/pinshuo.svg DESTINATION "${CMAKE_INSTALL_DATADIR}/icons/hicolor/scalable/apps" RENAME ibus-pinshuo.svg COMPONENT common)
install(FILES "${CMAKE_CURRENT_BINARY_DIR}/install/pinshuo.xml" DESTINATION "${CMAKE_INSTALL_DATADIR}/ibus/component" COMPONENT pinyin)
install(FILES "${CMAKE_CURRENT_BINARY_DIR}/install/pinshuo-voice.xml" DESTINATION "${CMAKE_INSTALL_DATADIR}/ibus/component" COMPONENT voice)

include(cmake/PinshuoPackaging.cmake)
# The component directory belongs to the ibus package; the engine is installed under libexec and has no directory of its own.
pinshuo_packaging(FRONTEND ibus FRAMEWORK IBus
    EXCLUDE_DIRS "${CMAKE_INSTALL_FULL_DATADIR}/ibus" "${CMAKE_INSTALL_FULL_DATADIR}/ibus/component")
