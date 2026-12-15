# 界面辅助进程 pinshuo-ui 的发行包(RPM 和 DEB)。程序本身由 Cargo 构建(Rust + cxx-qt + Qt Quick),这个文件只做三件事:
# 调用 cargo build --release、把产物装到前缀下、用 CPack 打成一个包。
# 平时开发不需要它:日常构建和测试用 frontends/ui/tests/run-in-container.sh build|test。
#
# 一个包,不分组件:辅助进程是单个可执行文件加两份文档,没有可单独安装的部分。包名 pinshuo-ui,
# 就是 fcitx5 和 IBus 的 voice、pinyin 包在"建议"里写的那个名字(决策 0004)。
# 共享库依赖(Qt、layer-shell-qt、wayland-client)由 rpmbuild(RPM)或 dpkg-shlibdeps(DEB)按 ELF 自动算出。
# 另外写明的运行时依赖,是 ELF 看不出来的:Qt 的 Wayland 平台插件、QML 模块、layer-shell 的平台插件。
# 发行版自带 Qt:Qt 由发行版分发,这里只声明依赖(docs/compliance/qt-lgpl.md 2.4)。
#
# 构建:cmake -S frontends/ui -B <构建目录> -DCMAKE_INSTALL_PREFIX=/usr -DCMAKE_BUILD_TYPE=Release,然后在构建目录里:
#   cmake --build .
#   cpack -G RPM
#   cpack -G DEB     需要在配置时给 -DPINSHUO_PACKAGE_MAINTAINER="名字 <邮箱>":DEB 的 Maintainer 字段必填,仓库里不替发行者写。
# 要联网:cargo 要下载 crates(Cargo.lock 锁定了版本,构建加 --locked)。
cmake_minimum_required(VERSION 3.20)
project(pinshuo-ui VERSION 0.1.0 LANGUAGES NONE)

include(GNUInstallDirs)

# 包的版本必须和 Cargo.toml 一致:--version 打印的是 Cargo 的,包管理器看的是这里的。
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
# 图标和桌面条目:设置窗口在任务栏和标题栏里用。Qt 在 Wayland 上把 app id 设成程序名 pinshuo-ui,桌面按它找 pinshuo-ui.desktop。
# 图标和输入法前端是同一份设计(各自一份拷贝),但装成 pinshuo-ui.svg:前端的包拥有 pinshuo.svg,两个包不能拥有同一个路径(DEB 会拒绝)。
install(FILES "${CMAKE_CURRENT_SOURCE_DIR}/icons/pinshuo.svg"
        DESTINATION "${CMAKE_INSTALL_DATADIR}/icons/hicolor/scalable/apps" RENAME "pinshuo-ui.svg")
install(FILES "${CMAKE_CURRENT_SOURCE_DIR}/packaging/pinshuo-ui.desktop" DESTINATION "${CMAKE_INSTALL_DATADIR}/applications")

set(release "1")
set(summary "Pinshuo UI helper: candidate card and voice panel")
set(description "Draws the Pinshuo candidate card, voice panel and status notices in a separate Qt Quick process, so the input method plugins do not link Qt. Optional: without it the pinyin and voice frontends fall back to the input method framework's own candidate window and preedit. Started on demand by the fcitx5 and IBus frontends.")

set(CPACK_GENERATOR "RPM")
set(CPACK_PACKAGE_NAME "pinshuo-ui")
# 发行构建用 -DPINSHUO_RELEASE_VERSION=x.y.z 覆盖包版本(取自发布标签);不设则用 project() 里的占位版本
# (它要和 Cargo.toml 的版本一致,上面检查过)。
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
# ELF 看不出来的运行时依赖:Qt 的 Wayland 平台插件(qt6-qtwayland)和 layer-shell 的平台插件(layer-shell-qt,
# 它的接口库已经由 ELF 依赖带进来,插件在同一个包里)。QML 模块在 qt6-qtdeclarative,同样被 ELF 依赖带进来。
# 图标主题和桌面条目的目录归 hicolor-icon-theme、桌面环境所有,这个包只往里放文件;文档目录是它自己的。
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
# Debian 把 QML 模块拆成独立的包,ELF 依赖看不到 QtQuick 和托盘用的 Qt.labs.platform。
set(CPACK_DEBIAN_PACKAGE_DEPENDS "qml6-module-qtquick, qml6-module-qt-labs-platform, qt6-wayland, layer-shell-qt")
# 发行者在配置时给 PINSHUO_PACKAGE_MAINTAINER;不给就不设,cpack -G DEB 会因缺 Maintainer 而失败(这是想要的)。
if(PINSHUO_PACKAGE_MAINTAINER)
    set(CPACK_DEBIAN_PACKAGE_MAINTAINER "${PINSHUO_PACKAGE_MAINTAINER}")
endif()

include(CPack)
