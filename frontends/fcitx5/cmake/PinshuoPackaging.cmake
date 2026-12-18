# RPM and DEB packaging: split into three packages by install component (decision 0004).
# This was a copy of frontends/common/cmake/PinshuoPackaging.cmake; fcitx5 now owns its own copy (it no longer depends on the frontends/common C++ directory, decision 0020);
# the only difference from the original is the explanatory text: the core library is now a Rust cdylib (libpinshuo_fcitx5_core.so) and no longer links gRPC or protobuf.
#   pinshuo-<frontend>-common   framework-independent core library (for fcitx5, libpinshuo_fcitx5_core.so)
#   pinshuo-<frontend>-pinyin   pinyin input method
#   pinshuo-<frontend>-voice    voice input (does not depend on the pinyin package, and does not require Pinshuo to be the current input method)
# pinyin and voice each depend on the same version of common, so either one can be installed alone, or both.
# Shared-library dependencies (fcitx5's libraries, libc, etc.; the Rust core statically links gRPC into the library, so there are no grpc or protobuf dependencies) are computed automatically from ELF by rpmbuild (RPM) or dpkg-shlibdeps (DEB), and are not written by hand here;
# only the dependencies between packages (pinyin and voice depend on the same version of common) and the recommendation (voice suggests pinshuo-ui) are spelled out.
# The UI helper process pinshuo-ui (voice panel, candidate card) is a separate package built by frontends/ui, shared by both frontends;
# the voice and pinyin packages here only list it as a suggestion (Suggests), not a dependency: it pulls in Qt, and input works without it.
#
# Usage (at the end of each frontend's CMakeLists.txt, after all install() calls):
#   include(cmake/PinshuoPackaging.cmake)
#   pinshuo_packaging(FRONTEND fcitx5 FRAMEWORK fcitx5)
# Build: cmake -DCMAKE_INSTALL_PREFIX=/usr -DCMAKE_BUILD_TYPE=Release ..., then in the build directory:
#   cpack -G RPM
#   cpack -G DEB     requires -DPINSHUO_PACKAGE_MAINTAINER="Name <email>" at configure time: the Maintainer field of the DEB is mandatory, and the repository does not fill it in for the publisher.
function(pinshuo_packaging)
    cmake_parse_arguments(P "" "FRONTEND;FRAMEWORK;CORE_LIBSUBDIR" "EXCLUDE_DIRS" ${ARGN})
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
    # A package must not own directories that belong to other packages (/usr/lib64, the framework's own plugin directories, etc.): uninstall would try to delete them, and they could conflict with those packages.
    # EXCLUDE_DIRS are the directories the frontend installs that belong to the framework package; directories it owns alone (e.g. ibus's lib64/pinshuo) are not excluded and are owned by the common package.
    set(CPACK_RPM_EXCLUDE_FROM_AUTO_FILELIST_ADDITION
        "${CMAKE_INSTALL_FULL_LIBDIR}" "${CMAKE_INSTALL_FULL_LIBEXECDIR}" "${CMAKE_INSTALL_FULL_DATADIR}" ${P_EXCLUDE_DIRS}
        # The icon theme directory belongs to hicolor-icon-theme; our package only puts one file in it.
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
        # The component name in CPack variable names is lowercase or uppercase depending on the version, so both are set.
        foreach(name "${comp}" "${upper}")
            set(CPACK_RPM_${name}_PACKAGE_NAME "${prefix}-${comp}")
            set(CPACK_RPM_${name}_PACKAGE_SUMMARY "${summary_${comp}}")
            set(CPACK_RPM_${name}_PACKAGE_DESCRIPTION "${description_${comp}}")
            if(NOT comp STREQUAL "common")
                set(CPACK_RPM_${name}_PACKAGE_REQUIRES "${prefix}-common = ${version}-${release}")
            endif()
        endforeach()
    endforeach()
    # The UI helper process is optional: when present, the voice panel and candidate card are shown separately; without it they are drawn in the preedit and the system candidate window.
    foreach(comp voice VOICE pinyin PINYIN)
        set(CPACK_RPM_${comp}_PACKAGE_SUGGESTS "pinshuo-ui")
    endforeach()

    # --- DEB ---
    # The publisher gives PINSHUO_PACKAGE_MAINTAINER at configure time; if not given it stays unset, and cpack -G DEB fails for lack of a Maintainer (this is intended).
    set(CPACK_DEB_COMPONENT_INSTALL ON)
    set(CPACK_DEBIAN_PACKAGE_RELEASE "${release}")
    set(CPACK_DEBIAN_FILE_NAME "DEB-DEFAULT")
    set(CPACK_DEBIAN_PACKAGE_SECTION "utils")
    if(PINSHUO_PACKAGE_MAINTAINER)
        set(CPACK_DEBIAN_PACKAGE_MAINTAINER "${PINSHUO_PACKAGE_MAINTAINER}")
    endif()
    # pinyin and voice depend on common: the core library (libpinshuo_fcitx5_core.so) from common is not on the system library path, so dpkg-shlibdeps must be told where to find it.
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

    # Pass the variables to CPack (variables set in the function are visible before include(CPack), but include must be in the same scope).
    include(CPack)
endfunction()
