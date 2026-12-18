# Copied from frontends/common/cmake/PinshuoPackaging.cmake and adapted for the pure-Rust IBus frontend: there is no shared core library (the core is statically linked into the engine),
# so common contains only the engine executable and the icon, and CORE_LIBSUBDIR and the DEB private library directory were removed. The fcitx5 frontend still uses the copy in common.
#
# RPM and DEB packaging: split into three packages by install component (decision 0004):
#   pinshuo-<frontend>-common   engine executable and icon (shared by both engines)
#   pinshuo-<frontend>-pinyin   pinyin input method
#   pinshuo-<frontend>-voice    voice input (does not depend on the pinyin package, and does not require Pinshuo to be the current input method)
# pinyin and voice each depend on the same-version common, so either one or both can be installed.
# Shared-library dependencies (libibus, glib, etc.) are computed automatically from the ELF files by rpmbuild (RPM) or dpkg-shlibdeps (DEB) and are not written by hand here;
# only the package-to-package dependencies (pinyin and voice depend on the same-version common) and the recommendation (voice suggests pinshuo-ui) are declared.
# The helper process pinshuo-ui (UI: voice panel, candidate cards) is a separate package built by frontends/ui and shared by both frontends;
# the voice and pinyin packages here only list it as a suggestion (Suggests), not a dependency: it pulls in Qt, and input works without it.
#
# Usage (at the end of each frontend CMakeLists.txt, after all install() calls):
#   include(cmake/PinshuoPackaging.cmake)
#   pinshuo_packaging(FRONTEND ibus FRAMEWORK IBus)
# Build: cmake -DCMAKE_INSTALL_PREFIX=/usr -DCMAKE_BUILD_TYPE=Release ..., then in the build directory:
#   cpack -G RPM
#   cpack -G DEB     needs -DPINSHUO_PACKAGE_MAINTAINER="Name <email>" at configure time: the DEB Maintainer field is mandatory, and the repo does not fill it in for the distributor.
function(pinshuo_packaging)
    cmake_parse_arguments(P "" "FRONTEND;FRAMEWORK" "EXCLUDE_DIRS" ${ARGN})
    if(NOT P_FRONTEND OR NOT P_FRAMEWORK)
        message(FATAL_ERROR "pinshuo_packaging needs FRONTEND and FRAMEWORK")
    endif()

    # Release builds override the package version with -DPINSHUO_RELEASE_VERSION=x.y.z (taken from the release tag); if unset, the placeholder version from project() is used.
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
    # A package must not own directories of other packages (/usr/lib64, the framework own plugin directories, etc.): uninstall would try to delete them, and they could conflict with those packages.
    # EXCLUDE_DIRS are the installed directories that belong to the framework package.
    set(CPACK_RPM_EXCLUDE_FROM_AUTO_FILELIST_ADDITION
        "${CMAKE_INSTALL_FULL_LIBDIR}" "${CMAKE_INSTALL_FULL_LIBEXECDIR}" "${CMAKE_INSTALL_FULL_DATADIR}" ${P_EXCLUDE_DIRS}
        # The icon theme directories belong to hicolor-icon-theme; our package only puts one file in them.
        "${CMAKE_INSTALL_FULL_DATADIR}/icons" "${CMAKE_INSTALL_FULL_DATADIR}/icons/hicolor"
        "${CMAKE_INSTALL_FULL_DATADIR}/icons/hicolor/scalable" "${CMAKE_INSTALL_FULL_DATADIR}/icons/hicolor/scalable/apps")

    set(summary_common "Pinshuo ${P_FRAMEWORK} frontend: engine program")
    set(summary_pinyin "Pinshuo pinyin input method for ${P_FRAMEWORK}")
    set(summary_voice "Pinshuo voice input for ${P_FRAMEWORK}")
    set(description_common "The Pinshuo ${P_FRAMEWORK} engine program (Gateway connection, sessions, voice and pinyin state machines) and the icon. Required by the pinyin and voice packages.")
    set(description_pinyin "Pinshuo pinyin input method for ${P_FRAMEWORK}. Talks to the Pinshuo Gateway. Independent of the voice package.")
    set(description_voice "Pinshuo voice input for ${P_FRAMEWORK}: hold a key to dictate. Works without the pinyin package and without the Pinshuo input method being the current one. Talks to the Pinshuo Gateway.")

    foreach(comp common pinyin voice)
        string(TOUPPER "${comp}" upper)
        # CPack variable names use lowercase or uppercase component names depending on the version, so set both.
        foreach(name "${comp}" "${upper}")
            set(CPACK_RPM_${name}_PACKAGE_NAME "${prefix}-${comp}")
            set(CPACK_RPM_${name}_PACKAGE_SUMMARY "${summary_${comp}}")
            set(CPACK_RPM_${name}_PACKAGE_DESCRIPTION "${description_${comp}}")
            if(NOT comp STREQUAL "common")
                set(CPACK_RPM_${name}_PACKAGE_REQUIRES "${prefix}-common = ${version}-${release}")
            endif()
        endforeach()
    endforeach()
    # The UI helper process is optional: when present, the voice panel and candidate cards show separately; without it they are drawn in the preedit and the system candidate window.
    foreach(comp voice VOICE pinyin PINYIN)
        set(CPACK_RPM_${comp}_PACKAGE_SUGGESTS "pinshuo-ui")
    endforeach()

    # --- DEB ---
    # The distributor sets PINSHUO_PACKAGE_MAINTAINER at configure time; if it is not set, cpack -G DEB fails for the missing Maintainer (this is intended).
    set(CPACK_DEB_COMPONENT_INSTALL ON)
    set(CPACK_DEBIAN_PACKAGE_RELEASE "${release}")
    set(CPACK_DEBIAN_FILE_NAME "DEB-DEFAULT")
    set(CPACK_DEBIAN_PACKAGE_SECTION "utils")
    if(PINSHUO_PACKAGE_MAINTAINER)
        set(CPACK_DEBIAN_PACKAGE_MAINTAINER "${PINSHUO_PACKAGE_MAINTAINER}")
    endif()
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

    # Hand the variables to CPack (variables set in the function only need to be visible before include(CPack), but include must be in the same scope).
    include(CPack)
endfunction()
