# RPM 和 DEB 打包:按安装组件拆成三个包(决策 0004)。
# 原来是 frontends/common/cmake/PinshuoPackaging.cmake 的副本;现在 fcitx5 自己拥有这份(不再依赖 frontends/common 这个 C++ 目录,决策 0020);
# 与原件的差别只有说明文字:核心库现在是 Rust cdylib(libpinshuo_fcitx5_core.so),不再链接 gRPC 和 protobuf。
#   pinshuo-<frontend>-common   框架无关的核心库(fcitx5 是 libpinshuo_fcitx5_core.so)
#   pinshuo-<frontend>-pinyin   拼音输入法
#   pinshuo-<frontend>-voice    语音输入(不依赖拼音包,也不要求拼说是当前输入法)
# pinyin 和 voice 各自依赖同版本的 common,所以可以只装其中一个,也可以两个都装。
# 共享库依赖(fcitx5 的库、libc 等;Rust 核心把 gRPC 静态链进库里,不再有 grpc、protobuf 依赖)由 rpmbuild(RPM)或 dpkg-shlibdeps(DEB)按 ELF 自动算出,这里不手写;
# 只有包与包之间的依赖(pinyin、voice 依赖同版本的 common)和建议(voice 建议 pinshuo-ui)是写明的。
# 辅助进程 pinshuo-ui(界面:语音面板、候选卡片)是另一个包,由 frontends/ui 打包,两个前端共用同一个;
# 这里的 voice 和 pinyin 包只把它列为建议(Suggests),不是依赖:它要带进 Qt,而没有它输入照常。
#
# 用法(在各前端的 CMakeLists.txt 末尾,所有 install() 之后):
#   include(cmake/PinshuoPackaging.cmake)
#   pinshuo_packaging(FRONTEND fcitx5 FRAMEWORK fcitx5)
# 构建:cmake -DCMAKE_INSTALL_PREFIX=/usr -DCMAKE_BUILD_TYPE=Release ...,然后在构建目录里:
#   cpack -G RPM
#   cpack -G DEB     需要在配置时给 -DPINSHUO_PACKAGE_MAINTAINER="名字 <邮箱>":DEB 的 Maintainer 字段必填,仓库里不替发行者写。
function(pinshuo_packaging)
    cmake_parse_arguments(P "" "FRONTEND;FRAMEWORK;CORE_LIBSUBDIR" "EXCLUDE_DIRS" ${ARGN})
    if(NOT P_FRONTEND OR NOT P_FRAMEWORK)
        message(FATAL_ERROR "pinshuo_packaging needs FRONTEND and FRAMEWORK")
    endif()

    # 发行构建用 -DPINSHUO_RELEASE_VERSION=x.y.z 覆盖包版本(取自发布标签);不设则用 project() 里的占位版本。
    set(PINSHUO_RELEASE_VERSION "" CACHE STRING "Version of the packages; empty means the project version")
    set(version "${PROJECT_VERSION}")
    if(PINSHUO_RELEASE_VERSION)
        set(version "${PINSHUO_RELEASE_VERSION}")
    endif()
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
        "${CMAKE_INSTALL_FULL_LIBDIR}" "${CMAKE_INSTALL_FULL_LIBEXECDIR}" "${CMAKE_INSTALL_FULL_DATADIR}" ${P_EXCLUDE_DIRS}
        # 图标主题的目录归 hicolor-icon-theme 所有,我们的包只往里放一个文件。
        "${CMAKE_INSTALL_FULL_DATADIR}/icons" "${CMAKE_INSTALL_FULL_DATADIR}/icons/hicolor"
        "${CMAKE_INSTALL_FULL_DATADIR}/icons/hicolor/scalable" "${CMAKE_INSTALL_FULL_DATADIR}/icons/hicolor/scalable/apps")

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
    # 界面辅助进程是可选的:有它时语音面板和候选卡片独立显示,没有就画在预编辑和系统候选窗里。
    foreach(comp voice VOICE pinyin PINYIN)
        set(CPACK_RPM_${comp}_PACKAGE_SUGGESTS "pinshuo-ui")
    endforeach()

    # --- DEB ---
    # 发行者在配置时给 PINSHUO_PACKAGE_MAINTAINER;不给就不设,cpack -G DEB 会因缺 Maintainer 而失败(这是想要的)。
    set(CPACK_DEB_COMPONENT_INSTALL ON)
    set(CPACK_DEBIAN_PACKAGE_RELEASE "${release}")
    set(CPACK_DEBIAN_FILE_NAME "DEB-DEFAULT")
    set(CPACK_DEBIAN_PACKAGE_SECTION "utils")
    if(PINSHUO_PACKAGE_MAINTAINER)
        set(CPACK_DEBIAN_PACKAGE_MAINTAINER "${PINSHUO_PACKAGE_MAINTAINER}")
    endif()
    # pinyin、voice 依赖 common:common 里的核心库(libpinshuo_fcitx5_core.so)不在系统的库路径里,dpkg-shlibdeps 要被告知去哪里找它。
    set(CPACK_DEBIAN_PACKAGE_SHLIBDEPS_PRIVATE_DIRS "${CMAKE_INSTALL_FULL_LIBDIR}/${P_CORE_LIBSUBDIR}")
    foreach(comp common pinyin voice)
        string(TOUPPER "${comp}" upper)
        foreach(name "${comp}" "${upper}")
            set(CPACK_DEBIAN_${name}_PACKAGE_NAME "${prefix}-${comp}")
            set(CPACK_DEBIAN_${name}_PACKAGE_DESCRIPTION "${summary_${comp}}\n ${description_${comp}}")
            set(CPACK_DEBIAN_${name}_PACKAGE_SHLIBDEPS ON)
            if(NOT comp STREQUAL "common")
                set(CPACK_DEBIAN_${name}_PACKAGE_DEPENDS "${prefix}-common (= ${version}-${release})")
            endif()
        endforeach()
    endforeach()
    foreach(comp voice VOICE pinyin PINYIN)
        set(CPACK_DEBIAN_${comp}_PACKAGE_SUGGESTS "pinshuo-ui")
    endforeach()

    # 把变量交给 CPack(函数里 set 的变量在 include(CPack) 前对它可见即可,但 include 必须在同一作用域)。
    include(CPack)
endfunction()
