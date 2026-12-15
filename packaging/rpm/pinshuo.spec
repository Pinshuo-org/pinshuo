# 拼说的输入法前端和界面辅助进程:一个源码包出七个 RPM(Fedora COPR 用)。
#   pinshuo-fcitx5-common / -pinyin / -voice   fcitx5 前端,按组件拆(决策 0004)
#   pinshuo-ibus-common / -pinyin / -voice     IBus 前端,同样拆法
#   pinshuo-ui                                 界面辅助进程(候选卡片、语音面板、工具栏),两个前端共用,Qt Quick
# 名字、文件清单和依赖与各前端 cmake/PinshuoPackaging.cmake、frontends/ui/CMakeLists.txt 里 CPack 出的包一致
# (GitHub 发布里挂的 RPM 是 CPack 出的那些;这里给 COPR 用,构建环境没有网络,依赖从 vendor 包来)。
# 版本号和发布号由 .copr/Makefile 或 packaging/rpm/build-rpm.sh 经 --define 传入;下面的默认值只在直接 rpmbuild 时用。
%{!?pkgversion: %global pkgversion 0.1.0}
%{!?pkgrelease: %global pkgrelease 1}

Name:           pinshuo
Version:        %{pkgversion}
Release:        %{pkgrelease}%{?dist}
Summary:        Pinshuo input method frontends and UI helper
License:        Apache-2.0
URL:            https://github.com/Pinshuo-org/pinshuo
Source0:        pinshuo-%{version}.tar.gz
# cargo vendor --locked 的结果,同时覆盖根工作区和 frontends/ui。COPR 的 rpm 构建环境没有网络,依赖只能从这里来。
Source1:        pinshuo-%{version}-vendor.tar.xz

ExclusiveArch:  x86_64 aarch64
BuildRequires:  cmake
BuildRequires:  ninja-build
BuildRequires:  gcc-c++
BuildRequires:  cargo
BuildRequires:  rust
BuildRequires:  pkgconfig(Fcitx5Core)
BuildRequires:  pkgconfig(ibus-1.0)
BuildRequires:  pkgconfig(glib-2.0)
# 界面辅助进程(cxx-qt + Qt Quick,动态链接 Qt)。
BuildRequires:  qt6-qtbase-devel
BuildRequires:  qt6-qtdeclarative-devel
BuildRequires:  qt6-qtshadertools-devel
BuildRequires:  qt6-qtwayland-devel
BuildRequires:  layer-shell-qt-devel
BuildRequires:  mesa-libGL-devel
BuildRequires:  libxkbcommon-devel

%description
Pinshuo input method. The frontends talk to the Pinshuo Gateway; the Gateway
and the engine backends run as containers (see deploy/ in the source
repository). This source package builds the fcitx5 and IBus frontends and the
Qt Quick UI helper they share.

# ---- fcitx5 ----
%package -n pinshuo-fcitx5-common
Summary:        Pinshuo fcitx5 frontend: shared core library

%description -n pinshuo-fcitx5-common
The framework-neutral core of the Pinshuo fcitx5 frontend (Gateway
connection, sessions, voice and pinyin state machines). Required by the
pinyin and voice packages.

%package -n pinshuo-fcitx5-pinyin
Summary:        Pinshuo pinyin input method for fcitx5
Requires:       pinshuo-fcitx5-common = %{version}-%{release}
Requires:       fcitx5
Suggests:       pinshuo-ui

%description -n pinshuo-fcitx5-pinyin
Pinshuo pinyin input method for fcitx5. Talks to the Pinshuo Gateway.
Independent of the voice package.

%package -n pinshuo-fcitx5-voice
Summary:        Pinshuo voice input for fcitx5
Requires:       pinshuo-fcitx5-common = %{version}-%{release}
Requires:       fcitx5
Suggests:       pinshuo-ui

%description -n pinshuo-fcitx5-voice
Pinshuo voice input for fcitx5: hold a key to dictate. Works without the
pinyin package and without the Pinshuo input method being the current one.
Talks to the Pinshuo Gateway.

# ---- IBus ----
%package -n pinshuo-ibus-common
Summary:        Pinshuo IBus frontend: shared engine program

%description -n pinshuo-ibus-common
The framework-neutral core of the Pinshuo IBus frontend (Gateway connection,
sessions, voice and pinyin state machines), linked into the engine program.
Required by the pinyin and voice packages.

%package -n pinshuo-ibus-pinyin
Summary:        Pinshuo pinyin input method for IBus
Requires:       pinshuo-ibus-common = %{version}-%{release}
Requires:       ibus
Suggests:       pinshuo-ui

%description -n pinshuo-ibus-pinyin
Pinshuo pinyin input method for IBus. Talks to the Pinshuo Gateway.
Independent of the voice package. After installing, restart IBus
(ibus restart) and add the input method in the system settings.

%package -n pinshuo-ibus-voice
Summary:        Pinshuo voice input for IBus
Requires:       pinshuo-ibus-common = %{version}-%{release}
Requires:       ibus
Suggests:       pinshuo-ui

%description -n pinshuo-ibus-voice
Pinshuo voice input for IBus: hold a key to dictate. Works without the
pinyin package. Talks to the Pinshuo Gateway.

# ---- UI helper ----
%package -n pinshuo-ui
Summary:        Pinshuo UI helper: candidate card and voice panel
# ELF 看不出来的运行时依赖:Qt 的 Wayland 平台插件和 layer-shell 的平台插件(同 frontends/ui/CMakeLists.txt)。
Requires:       qt6-qtwayland
Requires:       layer-shell-qt

%description -n pinshuo-ui
Draws the Pinshuo candidate card, voice panel and status notices in a
separate Qt Quick process, so the input method plugins do not link Qt.
Optional: without it the pinyin and voice frontends fall back to the input
method framework's own candidate window and preedit. Started on demand by
the fcitx5 and IBus frontends.

%prep
%autosetup -n pinshuo-%{version}
tar -xJf %{SOURCE1}
# 根目录的配置对 frontends/ui 也生效(cargo 从当前目录往上找 .cargo/config.toml),vendor/ 是相对这个文件的。
mkdir -p .cargo
cat > .cargo/config.toml <<'CARGO'
[source.crates-io]
replace-with = "vendored-sources"

[source.vendored-sources]
directory = "vendor"
CARGO

%build
export CARGO_NET_OFFLINE=true
# 三个前端各用一个构建目录。cargo 步骤在各自的 CMake 里(--locked),版本来自 Cargo.lock;不带测试程序和测试钩子。
# 插件库靠 RUNPATH $ORIGIN 找同目录的核心库(fcitx5/CMakeLists.txt 的 INSTALL_RPATH):build-rpm.sh 会核对装好的库都能解析。
%global __cmake_builddir %{_vpath_builddir}-fcitx5
%cmake -S frontends/fcitx5 -G Ninja \
    -DCMAKE_BUILD_TYPE=Release \
    -DPINSHUO_BUILD_TESTS=OFF \
    -DPINSHUO_TEST_HOOKS=OFF \
    -DPINSHUO_RELEASE_VERSION=%{version}
%cmake_build

%global __cmake_builddir %{_vpath_builddir}-ibus
%cmake -S frontends/ibus -G Ninja \
    -DCMAKE_BUILD_TYPE=Release \
    -DPINSHUO_RELEASE_VERSION=%{version}
%cmake_build

%global __cmake_builddir %{_vpath_builddir}-ui
%cmake -S frontends/ui -G Ninja \
    -DCMAKE_BUILD_TYPE=Release \
    -DPINSHUO_RELEASE_VERSION=%{version}
%cmake_build

%install
%global __cmake_builddir %{_vpath_builddir}-fcitx5
%cmake_install
%global __cmake_builddir %{_vpath_builddir}-ibus
%cmake_install
%global __cmake_builddir %{_vpath_builddir}-ui
%cmake_install
# 许可证交给 %%license;ui 的 CMake 把它们也装进了文档目录,留一份就够。
rm -f %{buildroot}%{_docdir}/pinshuo-ui/LICENSE %{buildroot}%{_docdir}/pinshuo-ui/NOTICE

# 主包没有文件,不会生成;各前端自己成包。图标不共用路径:fcitx5-common 装 pinshuo.svg,ibus-common 装 ibus-pinshuo.svg
# (frontends/ibus/CMakeLists.txt 改的名),所以两个前端可以同时装,DEB 也一样。
%files -n pinshuo-fcitx5-common
%license LICENSE
%license NOTICE
%{_libdir}/fcitx5/libpinshuo_fcitx5_core.so
%{_datadir}/icons/hicolor/scalable/apps/pinshuo.svg

%files -n pinshuo-fcitx5-pinyin
%license LICENSE
%license NOTICE
%{_libdir}/fcitx5/libpinshuo.so
%{_datadir}/fcitx5/addon/pinshuo.conf
%{_datadir}/fcitx5/inputmethod/pinshuo.conf

%files -n pinshuo-fcitx5-voice
%license LICENSE
%license NOTICE
%{_libdir}/fcitx5/libpinshuo-voice.so
%{_datadir}/fcitx5/addon/pinshuo-voice.conf

%files -n pinshuo-ibus-common
%license LICENSE
%license NOTICE
%{_libexecdir}/ibus-engine-pinshuo
%{_datadir}/icons/hicolor/scalable/apps/ibus-pinshuo.svg

%files -n pinshuo-ibus-pinyin
%license LICENSE
%license NOTICE
%{_datadir}/ibus/component/pinshuo.xml

%files -n pinshuo-ibus-voice
%license LICENSE
%license NOTICE
%{_datadir}/ibus/component/pinshuo-voice.xml

%files -n pinshuo-ui
%license LICENSE
%license NOTICE
%{_bindir}/pinshuo-ui
%{_datadir}/applications/pinshuo-ui.desktop
%{_datadir}/icons/hicolor/scalable/apps/pinshuo-ui.svg
%dir %{_docdir}/pinshuo-ui
%{_docdir}/pinshuo-ui/THIRD-PARTY-NOTICES.md

%changelog
* Mon Dec 14 2026 Pinshuo-org <noreply@pinshuo.hagicode.com> - 0.1.0-1
- Initial source package for the COPR build; releases follow the git tags.
