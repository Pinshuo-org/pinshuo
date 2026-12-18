# Native fcitx5 frontend: a Rust cdylib (core/, pinshuo-fcitx5-core) plus the thinnest C++ shell (src/, two plugin libraries). Decision 0020.
# No dependency on gRPC, protobuf or frontends/common: those live on the Rust side (statically linked into the cdylib).
# Build and test in a container: tests/run-in-container.sh load (see README.md).
cmake_minimum_required(VERSION 3.18)
project(pinshuo_fcitx5 VERSION 0.1.0 LANGUAGES C CXX)

set(CMAKE_CXX_STANDARD 20)
set(CMAKE_CXX_STANDARD_REQUIRED ON)
set(CMAKE_CXX_EXTENSIONS OFF)
set(CMAKE_POSITION_INDEPENDENT_CODE ON)
# The shell's symbols are not exported (except the FCITX_ADDON_FACTORY entry point): each of the two plugin libraries has its own Shell::hostOps,
# if exported, whichever loads first would override the other, and after the pinyin plugin unloads the voice plugin would call into unloaded code.
set(CMAKE_CXX_VISIBILITY_PRESET hidden)
set(CMAKE_VISIBILITY_INLINES_HIDDEN ON)

# CMAKE_INSTALL_LIBDIR and CMAKE_INSTALL_DATADIR come from here. Without it they are empty, and the install destinations below
# become absolute paths (/fcitx5/...), which would install into the filesystem root.
include(GNUInstallDirs)

option(PINSHUO_BUILD_TESTS "Build the test harnesses (and the fake Gateway they use)" ON)
# The shell harness calls one extra function the core exports only with the test-hooks feature. Packages are built without it.
option(PINSHUO_TEST_HOOKS "Build the core with the test-hooks feature (needed by shell-harness)" ${PINSHUO_BUILD_TESTS})

find_package(PkgConfig REQUIRED)
pkg_check_modules(FCITX5CORE REQUIRED IMPORTED_TARGET Fcitx5Core)
find_program(CARGO cargo REQUIRED)

# ---- The Rust core: libpinshuo_fcitx5_core.so (and the fake Gateway for the harnesses) ----
# cargo runs in the workspace (../..): the core builds on frontends/core and the protocol crate. The target directory is in the
# build tree. --locked: Cargo.lock decides the versions (reproducible; the build never edits it).
if(CMAKE_BUILD_TYPE MATCHES "^(Release|RelWithDebInfo|MinSizeRel)$")
    set(PINSHUO_CARGO_PROFILE release)
    set(PINSHUO_CARGO_FLAGS --release)
else()
    set(PINSHUO_CARGO_PROFILE debug)
    set(PINSHUO_CARGO_FLAGS)
endif()
set(PINSHUO_CARGO_DIR "${CMAKE_CURRENT_BINARY_DIR}/cargo")
set(PINSHUO_CORE_LIBRARY "${PINSHUO_CARGO_DIR}/${PINSHUO_CARGO_PROFILE}/libpinshuo_fcitx5_core.so")
set(PINSHUO_FAKE_GATEWAY "${PINSHUO_CARGO_DIR}/${PINSHUO_CARGO_PROFILE}/pinshuo-fcitx5-fake-gateway")
set(PINSHUO_CARGO_PACKAGES -p pinshuo-fcitx5-core)
if(PINSHUO_TEST_HOOKS)
    list(APPEND PINSHUO_CARGO_FLAGS --features pinshuo-fcitx5-core/test-hooks)
endif()
set(PINSHUO_CARGO_OUTPUTS "${PINSHUO_CORE_LIBRARY}")
if(PINSHUO_BUILD_TESTS)
    list(APPEND PINSHUO_CARGO_PACKAGES -p pinshuo-fcitx5-fake-gateway)
    list(APPEND PINSHUO_CARGO_OUTPUTS "${PINSHUO_FAKE_GATEWAY}")
endif()
add_custom_target(pinshuo_rust ALL
    COMMAND ${CMAKE_COMMAND} -E env CARGO_TARGET_DIR=${PINSHUO_CARGO_DIR}
            ${CARGO} build --locked ${PINSHUO_CARGO_FLAGS} ${PINSHUO_CARGO_PACKAGES}
    WORKING_DIRECTORY "${CMAKE_CURRENT_SOURCE_DIR}/../.."
    BYPRODUCTS ${PINSHUO_CARGO_OUTPUTS}
    USES_TERMINAL
    COMMENT "cargo build pinshuo-fcitx5-core")
add_library(pinshuo_fcitx5_core SHARED IMPORTED)
set_target_properties(pinshuo_fcitx5_core PROPERTIES
    IMPORTED_LOCATION "${PINSHUO_CORE_LIBRARY}"
    IMPORTED_SONAME libpinshuo_fcitx5_core.so
    INTERFACE_INCLUDE_DIRECTORIES "${CMAKE_CURRENT_SOURCE_DIR}/core/include")
add_dependencies(pinshuo_fcitx5_core pinshuo_rust)

# ---- The C++ shell: two addon libraries, no logic (src/) ----
# Both link the one libpinshuo_fcitx5_core.so, which holds the session table they share: it must exist once per process.
add_library(pinshuo SHARED src/pinyin.cpp src/shell.cpp)
target_link_libraries(pinshuo PRIVATE pinshuo_fcitx5_core PkgConfig::FCITX5CORE)
add_library(pinshuo_voice SHARED src/voice.cpp src/shell.cpp)
target_link_libraries(pinshuo_voice PRIVATE pinshuo_fcitx5_core PkgConfig::FCITX5CORE)
set_target_properties(pinshuo_voice PROPERTIES OUTPUT_NAME pinshuo-voice)
set_target_properties(pinshuo pinshuo_voice PROPERTIES INSTALL_RPATH "$ORIGIN")

# The addon conf. The build-tree copy names the library by absolute path (the tests load it from there); the installed copy
# names it as fcitx5 finds it in its own library directory.
# Category=InputMethod in pinshuo.conf makes fcitx5 treat the addon as an input method: it calls listInputMethods() on the
# addon, so the addon class must derive from InputMethodEngine(V2) (see src/pinyin.cpp). The entry in
# inputmethod/pinshuo.conf names the input method itself; without it the addon is listed as an addon, not an input method.
set(PINSHUO_ADDON_LIBRARY "${CMAKE_CURRENT_BINARY_DIR}/libpinshuo")
configure_file(src/pinshuo.conf.in "${CMAKE_CURRENT_BINARY_DIR}/pinshuo.conf" @ONLY)
set(PINSHUO_ADDON_LIBRARY "libpinshuo")
configure_file(src/pinshuo.conf.in "${CMAKE_CURRENT_BINARY_DIR}/install/pinshuo.conf" @ONLY)
configure_file(src/pinshuo-im.conf "${CMAKE_CURRENT_BINARY_DIR}/inputmethod/pinshuo.conf" COPYONLY)
configure_file(src/pinshuo-im.conf "${CMAKE_CURRENT_BINARY_DIR}/install/inputmethod/pinshuo.conf" COPYONLY)

set(PINSHUO_VOICE_ADDON_LIBRARY "${CMAKE_CURRENT_BINARY_DIR}/libpinshuo-voice")
configure_file(src/pinshuo-voice.conf.in "${CMAKE_CURRENT_BINARY_DIR}/pinshuo-voice.conf" @ONLY)
set(PINSHUO_VOICE_ADDON_LIBRARY "libpinshuo-voice")
configure_file(src/pinshuo-voice.conf.in "${CMAKE_CURRENT_BINARY_DIR}/install/pinshuo-voice.conf" @ONLY)

# Three install components, so the pinyin and the voice addon can be packaged and installed separately (see PinshuoPackaging.cmake).
# common holds libpinshuo_fcitx5_core.so, which both addons need and share: it must exist once per process (the shared session
# table), so it is its own component and both packages depend on it. Install common plus whichever you want.
install(PROGRAMS "${PINSHUO_CORE_LIBRARY}" DESTINATION "${CMAKE_INSTALL_LIBDIR}/fcitx5" COMPONENT common)
install(TARGETS pinshuo LIBRARY DESTINATION "${CMAKE_INSTALL_LIBDIR}/fcitx5" COMPONENT pinyin)
install(TARGETS pinshuo_voice LIBRARY DESTINATION "${CMAKE_INSTALL_LIBDIR}/fcitx5" COMPONENT voice)
install(FILES "${CMAKE_CURRENT_BINARY_DIR}/install/pinshuo-voice.conf" DESTINATION "${CMAKE_INSTALL_DATADIR}/fcitx5/addon" COMPONENT voice)
install(FILES "${CMAKE_CURRENT_BINARY_DIR}/install/pinshuo.conf" DESTINATION "${CMAKE_INSTALL_DATADIR}/fcitx5/addon" COMPONENT pinyin)
install(FILES "${CMAKE_CURRENT_BINARY_DIR}/install/inputmethod/pinshuo.conf" DESTINATION "${CMAKE_INSTALL_DATADIR}/fcitx5/inputmethod" COMPONENT pinyin)
# The icon the input method entry names (Icon=pinshuo). Both addons use it and the voice package works alone, so it goes in common,
# which both depend on; a second copy in pinyin and voice would make the two packages own the same file.
install(FILES icons/pinshuo.svg DESTINATION "${CMAKE_INSTALL_DATADIR}/icons/hicolor/scalable/apps" COMPONENT common)

include(cmake/PinshuoPackaging.cmake)
# The addon and conf directories belong to the fcitx5 packages; ours only put files into them.
pinshuo_packaging(FRONTEND fcitx5 FRAMEWORK fcitx5 CORE_LIBSUBDIR fcitx5
    EXCLUDE_DIRS "${CMAKE_INSTALL_FULL_LIBDIR}/fcitx5" "${CMAKE_INSTALL_FULL_DATADIR}/fcitx5"
                 "${CMAKE_INSTALL_FULL_DATADIR}/fcitx5/addon" "${CMAKE_INSTALL_FULL_DATADIR}/fcitx5/inputmethod")

if(PINSHUO_BUILD_TESTS)
    # Shell integration harnesses: in-process fcitx5 + a fake input field + the fake Gateway process (Rust executable).
    set(PINSHUO_HARNESSES load-harness pinyin-harness voice-shell-harness)
    # shell-harness compiles the shell's own source (src/shell.cpp) into the test executable and drives its callbacks directly.
    if(PINSHUO_TEST_HOOKS)
        list(APPEND PINSHUO_HARNESSES shell-harness)
    endif()
    foreach(harness ${PINSHUO_HARNESSES})
        add_executable(${harness} tests/${harness}.cpp)
        target_link_libraries(${harness} PRIVATE PkgConfig::FCITX5CORE pinshuo_fcitx5_core)
        target_include_directories(${harness} PRIVATE tests)
        target_compile_definitions(${harness} PRIVATE PINSHUO_FAKE_GATEWAY="${PINSHUO_FAKE_GATEWAY}")
    endforeach()
    if(PINSHUO_TEST_HOOKS)
        target_sources(shell-harness PRIVATE src/shell.cpp)
        target_include_directories(shell-harness PRIVATE src)
    endif()
endif()
