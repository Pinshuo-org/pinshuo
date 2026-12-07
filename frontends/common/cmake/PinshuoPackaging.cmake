# RPM 打包:按安装组件拆成三个包(决策 0004):
#   pinshuo-<frontend>-common   框架无关的核心库(libpinshuo_core.so),以及 ibus 的引擎可执行文件
#   pinshuo-<frontend>-pinyin   拼音输入法
#   pinshuo-<frontend>-voice    语音输入(不依赖拼音包,也不要求拼说是当前输入法)
# pinyin 和 voice 各自依赖同版本的 common,所以可以只装其中一个,也可以两个都装。
# 共享库依赖(grpc、protobuf、fcitx5 或 ibus 的库)由 rpmbuild 按 ELF 自动算出,这里不手写。
#
# 只做 RPM。DEB 的共享库依赖要在 Debian 系环境里用 dpkg-shlibdeps 算,这里没有那样的环境,所以没做。
# 辅助进程 pinshuo-ui(界面)是另一个组件,不在这里打包;voice 包只把它列为建议(Suggests)。
#
# 用法(在各前端的 CMakeLists.txt 末尾,所有 install() 之后):
#   include(../common/cmake/PinshuoPackaging.cmake)
#   pinshuo_rpm_packaging(FRONTEND fcitx5 FRAMEWORK fcitx5)
# 构建:cmake -DCMAKE_INSTALL_PREFIX=/usr -DCMAKE_BUILD_TYPE=Release ...,然后在构建目录里 cpack。
function(pinshuo_rpm_packaging)
    cmake_parse_arguments(P "" "FRONTEND;FRAMEWORK" "EXCLUDE_DIRS" ${ARGN})
    if(NOT P_FRONTEND OR NOT P_FRAMEWORK)
        message(FATAL_ERROR "pinshuo_rpm_packaging needs FRONTEND and FRAMEWORK")
    endif()

    set(version "${PROJECT_VERSION}")
    set(release "1")
    set(prefix "pinshuo-${P_FRONTEND}")

    set(CPACK_GENERATOR "RPM")
    set(CPACK_PACKAGE_NAME "${prefix}")
    set(CPACK_PACKAGE_VERSION "${version}")
    set(CPACK_PACKAGING_INSTALL_PREFIX "${CMAKE_INSTALL_PREFIX}")
    set(CPACK_RPM_COMPONENT_INSTALL ON)
    set(CPACK_RPM_PACKAGE_RELEASE "${release}")
    set(CPACK_RPM_PACKAGE_LICENSE "Apache-2.0")
    set(CPACK_RPM_FILE_NAME "RPM-DEFAULT")
    set(CPACK_COMPONENTS_ALL common pinyin voice)
    # 包不拥有别的包的目录(/usr/lib64、框架自己的插件目录等):否则卸载时会试图删它们,也可能和那些包冲突。
    # EXCLUDE_DIRS 是各前端装进的、属于框架包的目录;自己独有的目录(例如 ibus 的 lib64/pinshuo)不排除,由 common 包拥有。
    set(CPACK_RPM_EXCLUDE_FROM_AUTO_FILELIST_ADDITION
        "${CMAKE_INSTALL_FULL_LIBDIR}" "${CMAKE_INSTALL_FULL_LIBEXECDIR}" "${CMAKE_INSTALL_FULL_DATADIR}" ${P_EXCLUDE_DIRS})

    set(summary_common "Pinshuo ${P_FRAMEWORK} frontend: shared core library")
    set(summary_pinyin "Pinshuo pinyin input method for ${P_FRAMEWORK}")
    set(summary_voice "Pinshuo voice input for ${P_FRAMEWORK}")
    set(description_common "The framework-neutral core of the Pinshuo ${P_FRAMEWORK} frontend (Gateway connection, sessions, voice and pinyin state machines). Required by the pinyin and voice packages.")
    set(description_pinyin "Pinshuo pinyin input method for ${P_FRAMEWORK}. Talks to the Pinshuo Gateway. Independent of the voice package.")
    set(description_voice "Pinshuo voice input for ${P_FRAMEWORK}: hold a key to dictate. Works without the pinyin package and without the Pinshuo input method being the current one. Talks to the Pinshuo Gateway.")

    foreach(comp common pinyin voice)
        string(TOUPPER "${comp}" upper)
        # CPack 的变量名里组件名用小写还是大写随版本而异,两种都设。
        foreach(name "${comp}" "${upper}")
            set(CPACK_RPM_${name}_PACKAGE_NAME "${prefix}-${comp}")
            set(CPACK_RPM_${name}_PACKAGE_SUMMARY "${summary_${comp}}")
            set(CPACK_RPM_${name}_PACKAGE_DESCRIPTION "${description_${comp}}")
            if(NOT comp STREQUAL "common")
                set(CPACK_RPM_${name}_PACKAGE_REQUIRES "${prefix}-common = ${version}-${release}")
            endif()
        endforeach()
    endforeach()
    # 界面辅助进程是可选的:有它时语音面板独立显示,没有就画在预编辑里。
    set(CPACK_RPM_voice_PACKAGE_SUGGESTS "pinshuo-ui")
    set(CPACK_RPM_VOICE_PACKAGE_SUGGESTS "pinshuo-ui")

    # 把变量交给 CPack(函数里 set 的变量在 include(CPack) 前对它可见即可,但 include 必须在同一作用域)。
    include(CPack)
endfunction()
