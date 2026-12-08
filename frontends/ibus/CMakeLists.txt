# 原生 IBus 前端(引擎进程)。独立的 CMake 工程,不进 Cargo 工作区。框架无关的核心在 ../common(决策 0004)。
# 在容器里构建和测试:tests/run-in-container.sh(见 README.md)。
cmake_minimum_required(VERSION 3.18)
project(pinshuo_ibus VERSION 0.1.0 LANGUAGES C CXX)

set(CMAKE_CXX_STANDARD 20)
set(CMAKE_CXX_STANDARD_REQUIRED ON)
set(CMAKE_CXX_EXTENSIONS OFF)
set(CMAKE_POSITION_INDEPENDENT_CODE ON)

include(GNUInstallDirs)

option(PINSHUO_BUILD_TESTS "Build the test harnesses" ON)

find_package(PkgConfig REQUIRED)
pkg_check_modules(IBUS REQUIRED IMPORTED_TARGET ibus-1.0)
find_package(Protobuf REQUIRED)
find_package(gRPC CONFIG REQUIRED)

add_subdirectory(../common common)

# The engine process. ibus-daemon starts it from the component file's <exec>.
add_executable(ibus-engine-pinshuo src/engine.cpp)
target_link_libraries(ibus-engine-pinshuo PRIVATE pinshuo_core PkgConfig::IBUS)
set_target_properties(ibus-engine-pinshuo PROPERTIES INSTALL_RPATH "$ORIGIN/../${CMAKE_INSTALL_LIBDIR}/pinshuo")

# Two component files, so the pinyin engine and the voice-only engine can be packaged and installed separately.
# The build-tree copies name the binary by absolute path (the tests start the daemon from them); the installed copies name the
# installed path.
set(PINSHUO_ENGINE_EXEC "${CMAKE_CURRENT_BINARY_DIR}/ibus-engine-pinshuo")
# <icon> takes a file path. The build-tree copies point at the source icon, the installed copies at the installed one.
set(PINSHUO_ICON "${CMAKE_CURRENT_SOURCE_DIR}/../common/icons/pinshuo.svg")
configure_file(src/pinshuo.xml.in "${CMAKE_CURRENT_BINARY_DIR}/component/pinshuo.xml" @ONLY)
configure_file(src/pinshuo-voice.xml.in "${CMAKE_CURRENT_BINARY_DIR}/component/pinshuo-voice.xml" @ONLY)
set(PINSHUO_ENGINE_EXEC "${CMAKE_INSTALL_FULL_LIBEXECDIR}/ibus-engine-pinshuo")
set(PINSHUO_ICON "${CMAKE_INSTALL_FULL_DATADIR}/icons/hicolor/scalable/apps/pinshuo.svg")
configure_file(src/pinshuo.xml.in "${CMAKE_CURRENT_BINARY_DIR}/install/pinshuo.xml" @ONLY)
configure_file(src/pinshuo-voice.xml.in "${CMAKE_CURRENT_BINARY_DIR}/install/pinshuo-voice.xml" @ONLY)

# Components: common (engine binary and core library), pinyin, voice. A package of pinyin or voice depends on common.
install(TARGETS ibus-engine-pinshuo RUNTIME DESTINATION "${CMAKE_INSTALL_LIBEXECDIR}" COMPONENT common)
install(TARGETS pinshuo_core LIBRARY DESTINATION "${CMAKE_INSTALL_LIBDIR}/pinshuo" COMPONENT common)
# The icon both component files name. In common, like the engine binary, so either engine package finds it.
install(FILES ../common/icons/pinshuo.svg DESTINATION "${CMAKE_INSTALL_DATADIR}/icons/hicolor/scalable/apps" COMPONENT common)
install(FILES "${CMAKE_CURRENT_BINARY_DIR}/install/pinshuo.xml" DESTINATION "${CMAKE_INSTALL_DATADIR}/ibus/component" COMPONENT pinyin)
install(FILES "${CMAKE_CURRENT_BINARY_DIR}/install/pinshuo-voice.xml" DESTINATION "${CMAKE_INSTALL_DATADIR}/ibus/component" COMPONENT voice)

include(../common/cmake/PinshuoPackaging.cmake)
# The component directory belongs to the ibus packages; the pinshuo directory under the library directory is ours and is owned by the common package.
pinshuo_packaging(FRONTEND ibus FRAMEWORK IBus CORE_LIBSUBDIR pinshuo
    EXCLUDE_DIRS "${CMAKE_INSTALL_FULL_DATADIR}/ibus" "${CMAKE_INSTALL_FULL_DATADIR}/ibus/component")

if(PINSHUO_BUILD_TESTS)
    add_executable(ibus-harness tests/ibus-harness.cpp)
    target_link_libraries(ibus-harness PRIVATE pinshuo_test_support PkgConfig::IBUS)
endif()
