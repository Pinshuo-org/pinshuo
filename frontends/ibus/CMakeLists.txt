# IBus 前端的安装和打包驱动(决策 0020)。引擎是纯 Rust,由 cargo 构建;这里不编译任何 C 或 C++(LANGUAGES NONE):
# 只做三件事——调 cargo 构建、按组件安装文件(install)、用 CPack 出 RPM 和 DEB。
# 引擎的开发和测试不用它:见 tests/run-in-container.sh。
#
# 构建和打包(在容器里,见 tests/package-check.sh;宿主上要有 cargo、libibus 开发包):
#   cmake -S frontends/ibus -B build -DCMAKE_BUILD_TYPE=Release -DCMAKE_INSTALL_PREFIX=/usr
#   cmake --build build && (cd build && cpack -G RPM)
# cargo 构建用的是仓库根的 Cargo 工作区(--locked,依赖版本由根的 Cargo.lock 定)。
cmake_minimum_required(VERSION 3.18)
project(pinshuo_ibus VERSION 0.1.0 LANGUAGES NONE)

include(GNUInstallDirs)

find_program(PINSHUO_CARGO cargo REQUIRED)
# cargo 的构建产物目录。环境变量 CARGO_TARGET_DIR 有值就用它(测试容器里复用缓存卷),否则放在构建目录里。
if(DEFINED ENV{CARGO_TARGET_DIR} AND NOT "$ENV{CARGO_TARGET_DIR}" STREQUAL "")
    set(PINSHUO_CARGO_TARGET_DIR "$ENV{CARGO_TARGET_DIR}" CACHE PATH "cargo target directory")
else()
    set(PINSHUO_CARGO_TARGET_DIR "${CMAKE_CURRENT_BINARY_DIR}/cargo-target" CACHE PATH "cargo target directory")
endif()
set(PINSHUO_ENGINE_BIN "${PINSHUO_CARGO_TARGET_DIR}/release/ibus-engine-pinshuo")

# 引擎进程。ibus-daemon 按组件文件的 <exec> 启动它。每次构建都调 cargo(它自己判断要不要重编)。
add_custom_target(ibus-engine-pinshuo ALL
    COMMAND "${CMAKE_COMMAND}" -E env "CARGO_TARGET_DIR=${PINSHUO_CARGO_TARGET_DIR}"
            "${PINSHUO_CARGO}" build --release --locked --bin ibus-engine-pinshuo
            --manifest-path "${CMAKE_CURRENT_SOURCE_DIR}/Cargo.toml"
    BYPRODUCTS "${PINSHUO_ENGINE_BIN}"
    COMMENT "cargo build --release ibus-engine-pinshuo"
    USES_TERMINAL)

# 两个组件文件,拼音引擎和只有语音的引擎可以分开打包、分开安装。<exec> 写装好的引擎的路径,<icon> 写装好的图标的路径。
set(PINSHUO_ENGINE_EXEC "${CMAKE_INSTALL_FULL_LIBEXECDIR}/ibus-engine-pinshuo")
set(PINSHUO_ICON "${CMAKE_INSTALL_FULL_DATADIR}/icons/hicolor/scalable/apps/ibus-pinshuo.svg")
configure_file(src/pinshuo.xml.in "${CMAKE_CURRENT_BINARY_DIR}/install/pinshuo.xml" @ONLY)
configure_file(src/pinshuo-voice.xml.in "${CMAKE_CURRENT_BINARY_DIR}/install/pinshuo-voice.xml" @ONLY)

# 组件:common(引擎程序和图标)、pinyin、voice。pinyin 和 voice 的包依赖 common。
install(PROGRAMS "${PINSHUO_ENGINE_BIN}" DESTINATION "${CMAKE_INSTALL_LIBEXECDIR}" COMPONENT common)
# 两个组件文件都写的图标。和引擎程序一样放在 common,装哪个引擎包都找得到。
# 装成 ibus-pinshuo.svg:fcitx5 前端的包拥有 pinshuo.svg,两个包不能拥有同一个路径(DEB 会拒绝,同时装两个前端会失败)。
install(FILES icons/pinshuo.svg DESTINATION "${CMAKE_INSTALL_DATADIR}/icons/hicolor/scalable/apps" RENAME ibus-pinshuo.svg COMPONENT common)
install(FILES "${CMAKE_CURRENT_BINARY_DIR}/install/pinshuo.xml" DESTINATION "${CMAKE_INSTALL_DATADIR}/ibus/component" COMPONENT pinyin)
install(FILES "${CMAKE_CURRENT_BINARY_DIR}/install/pinshuo-voice.xml" DESTINATION "${CMAKE_INSTALL_DATADIR}/ibus/component" COMPONENT voice)

include(cmake/PinshuoPackaging.cmake)
# 组件目录属于 ibus 的包;引擎装在 libexec,没有自己独有的目录。
pinshuo_packaging(FRONTEND ibus FRAMEWORK IBus
    EXCLUDE_DIRS "${CMAKE_INSTALL_FULL_DATADIR}/ibus" "${CMAKE_INSTALL_FULL_DATADIR}/ibus/component")
