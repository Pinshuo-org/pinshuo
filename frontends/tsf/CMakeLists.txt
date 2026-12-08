# Windows 前端(TSF 文本服务 + 代理进程)。独立的 CMake 工程,不进 Cargo 工作区。框架无关的核心在 ../common(决策 0004、0015)。
# 构建和测试:scripts/build.ps1、scripts/test.ps1(见 README.md)。只在 Windows 上构建,工具链是 Visual Studio 2022 或更新的 MSVC。
#
# 两个目标,依赖不同,所以可以分开构建:
#   pinshuo-tsf.dll    被加载进每个应用:静态运行库,不链接 gRPC 和 protobuf,只有 Windows SDK。
#   pinshuo-proxy.exe  链接 pinshuo_core(gRPC、protobuf),用 vcpkg 提供。测试 pipe-harness.exe 也在这里。
# -DPINSHUO_TSF_DLL_ONLY=ON 只构建 DLL(不需要 vcpkg)。
cmake_minimum_required(VERSION 3.21)
project(pinshuo_tsf VERSION 0.1.0 LANGUAGES CXX)

if(NOT WIN32)
    message(FATAL_ERROR "frontends/tsf builds on Windows only")
endif()

set(CMAKE_CXX_STANDARD 20)
set(CMAKE_CXX_STANDARD_REQUIRED ON)
set(CMAKE_CXX_EXTENSIONS OFF)

option(PINSHUO_TSF_DLL_ONLY "Build only pinshuo-tsf.dll (no gRPC needed)" OFF)
option(PINSHUO_BUILD_TESTS "Build the test harnesses" ON)

add_compile_definitions(UNICODE _UNICODE WIN32_LEAN_AND_MEAN NOMINMAX _CRT_SECURE_NO_WARNINGS)
if(MSVC)
    add_compile_options(/utf-8 /W4 /permissive- /EHsc)
endif()

# --- DLL ---
# 运行库静态链接:DLL 会进入别人的进程,不能指望那台机器装了 VC 运行库,也不能和宿主的运行库版本冲突。
add_library(pinshuo-tsf SHARED
    src/dll/dllmain.cpp
    src/dll/text-service.cpp
    src/dll/candidate-window.cpp
    src/dll/proxy-client.cpp
    src/dll/pinshuo-tsf.def)
set_target_properties(pinshuo-tsf PROPERTIES MSVC_RUNTIME_LIBRARY "MultiThreaded")
target_link_libraries(pinshuo-tsf PRIVATE ole32 oleaut32 uuid advapi32 user32 gdi32 shell32)
# 桌面测试(只依赖 Windows SDK,和 DLL 一起构建,在交互式桌面会话里跑)。
add_executable(desktop-test tests/desktop-test.cpp)
target_include_directories(desktop-test PRIVATE src/dll)
target_link_libraries(desktop-test PRIVATE ole32 uuid user32 gdi32)
if(PINSHUO_BUILD_TESTS)
    add_executable(ipc-test tests/ipc-test.cpp)
    target_include_directories(ipc-test PRIVATE src)
endif()
# 管理员命令行用 regsvr32 注册:regsvr32 pinshuo-tsf.dll;卸载加 /u。

if(PINSHUO_TSF_DLL_ONLY)
    return()
endif()

# --- 代理进程和测试 ---
find_package(Protobuf CONFIG REQUIRED)
find_package(gRPC CONFIG REQUIRED)
# 共用核心的 CMakeLists 按 find_program 找 protoc 的 gRPC 插件,vcpkg 的 config 包给的是导入目标:
# 这里把它们的路径填进它用的变量。
get_target_property(_protoc protobuf::protoc LOCATION)
set(Protobuf_PROTOC_EXECUTABLE "${_protoc}")
get_target_property(_grpc_plugin gRPC::grpc_cpp_plugin LOCATION)
set(GRPC_CPP_PLUGIN "${_grpc_plugin}" CACHE FILEPATH "grpc_cpp_plugin" FORCE)

add_subdirectory(../common common EXCLUDE_FROM_ALL)
set_target_properties(pinshuo_core PROPERTIES EXCLUDE_FROM_ALL FALSE)

add_library(pinshuo_tsf_server STATIC src/proxy/proxy-server.cpp)
target_include_directories(pinshuo_tsf_server PUBLIC src src/proxy)
target_link_libraries(pinshuo_tsf_server PUBLIC pinshuo_core)

add_executable(pinshuo-proxy src/proxy/proxy-main.cpp)
target_link_libraries(pinshuo-proxy PRIVATE pinshuo_tsf_server)

if(PINSHUO_BUILD_TESTS)
    # 假 Gateway 只要 fake-gateway.cpp。common 的 pinshuo_test_support 还带假界面辅助进程(Unix 套接字),Windows 上不需要。
    add_library(pinshuo_fake_gateway STATIC ../common/tests/fake-gateway.cpp)
    target_include_directories(pinshuo_fake_gateway PUBLIC ../common/tests)
    target_link_libraries(pinshuo_fake_gateway PUBLIC pinshuo_core)

    add_executable(pipe-harness tests/pipe-harness.cpp src/dll/proxy-client.cpp)
    target_link_libraries(pipe-harness PRIVATE pinshuo_tsf_server pinshuo_fake_gateway)

    # 桌面测试用的独立假 Gateway。
    add_executable(fake-gateway tests/fake-gateway-main.cpp)
    target_link_libraries(fake-gateway PRIVATE pinshuo_fake_gateway)
endif()
