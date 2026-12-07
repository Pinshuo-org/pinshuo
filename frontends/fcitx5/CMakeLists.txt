# 原生 fcitx5 前端(插件)。独立的 CMake 工程,不进 Cargo 工作区。
# 在容器里构建和测试:tests/run-in-container.sh load(见 README.md)。
cmake_minimum_required(VERSION 3.18)
project(pinshuo_fcitx5 LANGUAGES C CXX)

set(CMAKE_CXX_STANDARD 20)
set(CMAKE_CXX_STANDARD_REQUIRED ON)
set(CMAKE_CXX_EXTENSIONS OFF)
set(CMAKE_POSITION_INDEPENDENT_CODE ON)

# CMAKE_INSTALL_LIBDIR and CMAKE_INSTALL_DATADIR come from here. Without it they are empty, and the install destinations below
# become absolute paths (/fcitx5/...), which would install into the filesystem root.
include(GNUInstallDirs)

option(PINSHUO_BUILD_TESTS "Build the test harnesses" ON)

# 契约在仓库根的 protocol/。前端只读它,生成 C++ 代码。
set(PINSHUO_PROTOCOL_DIR "${CMAKE_CURRENT_SOURCE_DIR}/../../protocol" CACHE PATH "The protocol/ directory of the repository")
get_filename_component(PINSHUO_PROTOCOL_DIR "${PINSHUO_PROTOCOL_DIR}" ABSOLUTE)

find_package(PkgConfig REQUIRED)
pkg_check_modules(FCITX5CORE REQUIRED IMPORTED_TARGET Fcitx5Core)
find_package(Protobuf REQUIRED)
find_package(gRPC CONFIG REQUIRED)
find_program(GRPC_CPP_PLUGIN NAMES grpc_cpp_plugin REQUIRED)

# client.proto -> client.pb.{h,cc} and client.grpc.pb.{h,cc}. The protocol directory is the include path, so the
# generated headers are included as "client.grpc.pb.h".
set(PINSHUO_GEN_DIR "${CMAKE_CURRENT_BINARY_DIR}/gen")
set(CLIENT_PROTO "${PINSHUO_PROTOCOL_DIR}/client/client.proto")
set(CLIENT_GENERATED
    "${PINSHUO_GEN_DIR}/client.pb.h"
    "${PINSHUO_GEN_DIR}/client.pb.cc"
    "${PINSHUO_GEN_DIR}/client.grpc.pb.h"
    "${PINSHUO_GEN_DIR}/client.grpc.pb.cc")
add_custom_command(
    OUTPUT ${CLIENT_GENERATED}
    COMMAND "${Protobuf_PROTOC_EXECUTABLE}"
            "--cpp_out=${PINSHUO_GEN_DIR}"
            "--grpc_out=${PINSHUO_GEN_DIR}"
            "--plugin=protoc-gen-grpc=${GRPC_CPP_PLUGIN}"
            "-I${PINSHUO_PROTOCOL_DIR}/client"
            "${CLIENT_PROTO}"
    DEPENDS "${CLIENT_PROTO}"
    COMMENT "protoc: client.proto -> C++ messages and gRPC stubs"
    VERBATIM)

# Everything that talks to the Gateway and does not depend on fcitx5. F1 and F2 build their input logic on it, and the tests link it.
# It is a shared library, not a static one: the generated client.proto registers itself in protobuf's global descriptor pool when
# loaded, and a process must hold it once. A static copy in both the addon and the test harness would register it twice and abort.
add_library(pinshuo_core SHARED
    src/gateway-address.cpp
    src/gateway-connection.cpp
    src/pinyin-client.cpp
    src/gateway-session.cpp
    src/voice-controller.cpp
    ${CLIENT_GENERATED})
target_include_directories(pinshuo_core PUBLIC "${CMAKE_CURRENT_SOURCE_DIR}/src" "${PINSHUO_GEN_DIR}")
target_link_libraries(pinshuo_core PUBLIC gRPC::grpc++ protobuf::libprotobuf)

# The addon itself: the shared library fcitx5 loads. It finds libpinshuo_core.so next to it once installed.
add_library(pinshuo SHARED src/pinshuo-addon.cpp src/pinyin-engine.cpp)
target_link_libraries(pinshuo PRIVATE pinshuo_core PkgConfig::FCITX5CORE)

# The global voice addon (decision 0004): a plain Module, not an input method, so it works whichever input method is current.
# Installed beside the pinyin addon or alone. Both link the one libpinshuo_core.so, which holds the session table they share.
add_library(pinshuo_voice SHARED src/pinshuo-voice-addon.cpp src/voice-addon.cpp)
target_link_libraries(pinshuo_voice PRIVATE pinshuo_core PkgConfig::FCITX5CORE)
set_target_properties(pinshuo_voice PROPERTIES OUTPUT_NAME pinshuo-voice)
set_target_properties(pinshuo pinshuo_voice pinshuo_core PROPERTIES INSTALL_RPATH "$ORIGIN")

# The addon conf. The build-tree copy names the library by absolute path (the tests load it from there); the installed copy
# names it as fcitx5 finds it in its own library directory.
# Category=InputMethod in pinshuo.conf makes fcitx5 treat the addon as an input method: it calls listInputMethods() on the
# addon, so the addon class must derive from InputMethodEngine(V2) (see src/pinyin-engine.h). The entry in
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

# Two install components, so the two can be packaged and installed separately. pinshuo_core goes with both: a package of either
# alone must still work.
install(TARGETS pinshuo_core LIBRARY DESTINATION "${CMAKE_INSTALL_LIBDIR}/fcitx5" COMPONENT pinyin)
install(TARGETS pinshuo_core LIBRARY DESTINATION "${CMAKE_INSTALL_LIBDIR}/fcitx5" COMPONENT voice)
install(TARGETS pinshuo LIBRARY DESTINATION "${CMAKE_INSTALL_LIBDIR}/fcitx5" COMPONENT pinyin)
install(TARGETS pinshuo_voice LIBRARY DESTINATION "${CMAKE_INSTALL_LIBDIR}/fcitx5" COMPONENT voice)
install(FILES "${CMAKE_CURRENT_BINARY_DIR}/install/pinshuo-voice.conf" DESTINATION "${CMAKE_INSTALL_DATADIR}/fcitx5/addon" COMPONENT voice)
install(FILES "${CMAKE_CURRENT_BINARY_DIR}/install/pinshuo.conf" DESTINATION "${CMAKE_INSTALL_DATADIR}/fcitx5/addon" COMPONENT pinyin)
install(FILES "${CMAKE_CURRENT_BINARY_DIR}/install/inputmethod/pinshuo.conf" DESTINATION "${CMAKE_INSTALL_DATADIR}/fcitx5/inputmethod" COMPONENT pinyin)

if(PINSHUO_BUILD_TESTS)
    add_executable(plugin-load-harness tests/plugin-load-harness.cpp tests/fake-gateway.cpp)
    target_link_libraries(plugin-load-harness PRIVATE pinshuo_core PkgConfig::FCITX5CORE)

    add_executable(pinyin-harness tests/pinyin-harness.cpp tests/fake-gateway.cpp)
    target_link_libraries(pinyin-harness PRIVATE pinshuo_core PkgConfig::FCITX5CORE)

    add_executable(voice-harness tests/voice-harness.cpp tests/fake-gateway.cpp)
    target_link_libraries(voice-harness PRIVATE pinshuo_core PkgConfig::FCITX5CORE)

    # The framework-neutral voice core (decision 0004). It links pinshuo_core only, no fcitx5: that it builds and runs is the point.
    add_executable(voice-core-harness tests/voice-core-harness.cpp tests/fake-gateway.cpp)
    target_link_libraries(voice-core-harness PRIVATE pinshuo_core)
endif()
