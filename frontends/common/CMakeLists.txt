# 框架无关的前端核心(决策 0004):Gateway 连接、会话、语音状态机、拼音按键状态机。不引用任何输入法框架。
# 不是独立工程:由 fcitx5 和 ibus 的 CMakeLists.txt 用 add_subdirectory 引入,它们先 find_package(Protobuf、gRPC)。
# 它定义目标 pinshuo_core(共享库)和测试辅助库 pinshuo_test_support。
#
# pinshuo_core 是共享库而不是静态库:生成的 client.proto 和 ui.proto 在加载时注册到 protobuf 的全局描述符池,一个进程里只能有一份。
# 静态库会在插件和测试可执行文件里各带一份,注册两次就会中止。fcitx5 的两个插件也靠它在进程内唯一来共享会话表。

# 契约在仓库根的 protocol/。前端只读它,生成 C++ 代码。
set(PINSHUO_PROTOCOL_DIR "${CMAKE_CURRENT_SOURCE_DIR}/../../protocol" CACHE PATH "The protocol/ directory of the repository")
get_filename_component(PINSHUO_PROTOCOL_DIR "${PINSHUO_PROTOCOL_DIR}" ABSOLUTE)

find_program(GRPC_CPP_PLUGIN NAMES grpc_cpp_plugin REQUIRED)

# client.proto and ui.proto -> *.pb.{h,cc} and *.grpc.pb.{h,cc}. The include root is protocol/ itself, because ui.proto imports
# "client/client.proto": both files must be known to protobuf under those paths (the descriptor pool is keyed by them), so the
# generated headers are included as "client/client.grpc.pb.h" and "ui/ui.grpc.pb.h".
set(PINSHUO_GEN_DIR "${CMAKE_CURRENT_BINARY_DIR}/gen")
set(CLIENT_PROTO "${PINSHUO_PROTOCOL_DIR}/client/client.proto")
set(UI_PROTO "${PINSHUO_PROTOCOL_DIR}/ui/ui.proto")
set(PROTO_GENERATED
    "${PINSHUO_GEN_DIR}/client/client.pb.h"
    "${PINSHUO_GEN_DIR}/client/client.pb.cc"
    "${PINSHUO_GEN_DIR}/client/client.grpc.pb.h"
    "${PINSHUO_GEN_DIR}/client/client.grpc.pb.cc"
    "${PINSHUO_GEN_DIR}/ui/ui.pb.h"
    "${PINSHUO_GEN_DIR}/ui/ui.pb.cc"
    "${PINSHUO_GEN_DIR}/ui/ui.grpc.pb.h"
    "${PINSHUO_GEN_DIR}/ui/ui.grpc.pb.cc")
file(MAKE_DIRECTORY "${PINSHUO_GEN_DIR}")
add_custom_command(
    OUTPUT ${PROTO_GENERATED}
    COMMAND "${Protobuf_PROTOC_EXECUTABLE}"
            "--cpp_out=${PINSHUO_GEN_DIR}"
            "--grpc_out=${PINSHUO_GEN_DIR}"
            "--plugin=protoc-gen-grpc=${GRPC_CPP_PLUGIN}"
            "-I${PINSHUO_PROTOCOL_DIR}"
            "${CLIENT_PROTO}" "${UI_PROTO}"
    DEPENDS "${CLIENT_PROTO}" "${UI_PROTO}"
    COMMENT "protoc: client.proto and ui.proto -> C++ messages and gRPC stubs"
    VERBATIM)

# Windows:静态库。上面的"进程内只能一份"在 Windows 前端里由结构保证(只有代理进程 pinshuo-proxy.exe 链接它,TSF 的 DLL 不链接),
# 而共享库在 MSVC 下要给每个类加导出标记。fcitx5 和 IBus 保持共享库。
if(WIN32)
    set(PINSHUO_CORE_LIBRARY_TYPE STATIC)
else()
    set(PINSHUO_CORE_LIBRARY_TYPE SHARED)
endif()
add_library(pinshuo_core ${PINSHUO_CORE_LIBRARY_TYPE}
    src/gateway-address.cpp
    src/gateway-connection.cpp
    src/pinyin-client.cpp
    src/gateway-session.cpp
    src/voice-controller.cpp
    src/pinyin-controller.cpp
    src/ui-client.cpp
    src/status-watcher.cpp
    src/voice-view.cpp
    src/card-view.cpp
    src/speech-engines.cpp
    src/config-files.cpp
    src/voice-key.cpp
    src/candidate-ui.cpp
    ${PROTO_GENERATED})
target_include_directories(pinshuo_core PUBLIC "${CMAKE_CURRENT_SOURCE_DIR}/src" "${PINSHUO_GEN_DIR}")
target_link_libraries(pinshuo_core PUBLIC gRPC::grpc++ protobuf::libprotobuf)
if(NOT WIN32)
    set_target_properties(pinshuo_core PROPERTIES INSTALL_RPATH "$ORIGIN")
endif()

if(PINSHUO_BUILD_TESTS)
    # 假 Gateway(真 gRPC 服务,脚本应答)、假界面辅助进程(真 gRPC 服务,行为可调)和看门狗,fcitx5 和 ibus 的测试共用。
    add_library(pinshuo_test_support STATIC tests/fake-gateway.cpp tests/fake-helper.cpp)
    target_include_directories(pinshuo_test_support PUBLIC "${CMAKE_CURRENT_SOURCE_DIR}/tests")
    target_link_libraries(pinshuo_test_support PUBLIC pinshuo_core)

    # 框架无关的语音核心。只链接 pinshuo_core,不含任何输入法框架:它能构建和运行就是要点。
    add_executable(voice-core-harness tests/voice-core-harness.cpp)
    target_link_libraries(voice-core-harness PRIVATE pinshuo_test_support)
    # Gateway 状态监视和托盘状态转发(StatusWatcher、UiClient::setServiceOverview)。
    add_executable(status-watch-harness tests/status-watch-harness.cpp)
    target_link_libraries(status-watch-harness PRIVATE pinshuo_test_support)
    # 假辅助进程的可执行文件:测"前端拉起辅助进程"(ui-launch 场景)。
    add_executable(fake-helper-server tests/fake-helper-main.cpp)
    target_link_libraries(fake-helper-server PRIVATE pinshuo_test_support)
endif()
