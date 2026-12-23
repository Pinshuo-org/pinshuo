# Input method frontends and UI helper process for Pinshuo: one source package produces eight RPMs (for Fedora COPR).
#   pinshuo-fcitx5-common / -pinyin / -voice   fcitx5 frontend, split by component (decision 0004)
#   pinshuo-ibus-common / -pinyin / -voice     IBus frontend, split the same way
#   pinshuo-ui                                 UI helper process (candidate cards, voice panel, toolbar), shared by both frontends, Qt Quick
#   pinshuo-services                           Gateway and Wanxiang backend as systemd user services, the container-free host mode (decision 0076)
# The frontend and UI names, file lists and dependencies match the packages CPack produces from each frontend's cmake/PinshuoPackaging.cmake and frontends/ui/CMakeLists.txt.
# (The RPMs attached to the GitHub release are the CPack ones; this spec is for COPR, whose build environment has no network, so dependencies come from the vendor package.)
# The version and release numbers are passed in by .copr/Makefile or packaging/rpm/build-rpm.sh through --define; the defaults below are only used with a direct rpmbuild.
%{!?pkgversion: %global pkgversion 0.1.0}
%{!?pkgrelease: %global pkgrelease 1}

Name:           pinshuo
Version:        %{pkgversion}
Release:        %{pkgrelease}%{?dist}
Summary:        Pinshuo input method frontends and UI helper
License:        Apache-2.0
URL:            https://github.com/Pinshuo-org/pinshuo
Source0:        pinshuo-%{version}.tar.gz
# The result of cargo vendor --locked, covering both the root workspace and frontends/ui. COPR's rpm build environment has no network, so dependencies can only come from here.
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
# The UI helper process (cxx-qt + Qt Quick, dynamically linked to Qt).
BuildRequires:  qt6-qtbase-devel
BuildRequires:  qt6-qtdeclarative-devel
BuildRequires:  qt6-qtshadertools-devel
BuildRequires:  qt6-qtwayland-devel
BuildRequires:  layer-shell-qt-devel
BuildRequires:  mesa-libGL-devel
BuildRequires:  libxkbcommon-devel
# The Wanxiang backend links librime; without the header its build.rs quietly builds a backend with no engine, so in-container.sh checks the link.
BuildRequires:  librime-devel
# %%{_userunitdir} and the %%systemd_user_* scriptlets.
BuildRequires:  systemd-rpm-macros

%description
Pinshuo input method. The frontends talk to the Pinshuo Gateway; the Gateway
and the engine backends run as containers (see deploy/ in the source
repository), or, with pinshuo-services, as systemd user services on the host.
This source package builds the fcitx5 and IBus frontends, the Qt Quick UI
helper they share, and the host services.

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
# Runtime dependencies that ELF cannot show: Qt's Wayland platform plugin and the layer-shell platform plugin (same as frontends/ui/CMakeLists.txt).
Requires:       qt6-qtwayland
Requires:       layer-shell-qt

%description -n pinshuo-ui
Draws the Pinshuo candidate card, voice panel and status notices in a
separate Qt Quick process, so the input method plugins do not link Qt.
Optional: without it the pinyin and voice frontends fall back to the input
method framework's own candidate window and preedit. Started on demand by
the fcitx5 and IBus frontends.

# ---- Host services (decision 0076) ----
%package -n pinshuo-services
Summary:        Pinshuo Gateway and Wanxiang pinyin backend as systemd user services
# The Wanxiang scheme needs the Lua and octagram plugins at run time; ELF does not show them.
Requires:       librime
Requires:       librime-lua
Requires:       librime-octagram
%{?systemd_requires}

%description -n pinshuo-services
The container-free host mode of Pinshuo on Linux: the Gateway, the Wanxiang
pinyin backend, its supervisor pinshuo-init and pinshuo-healthcheck, with two
systemd user units. Pinyin only; voice still needs the container mode. The
Wanxiang scheme data is not included: pinshuo-install.sh --mode host
downloads it, writes the Gateway configuration and enables the units.

%prep
%autosetup -n pinshuo-%{version}
tar -xJf %{SOURCE1}
# The configuration at the root also applies to frontends/ui (cargo searches upward from the current directory for .cargo/config.toml); vendor/ is relative to this file.
mkdir -p .cargo
cat > .cargo/config.toml <<'CARGO'
[source.crates-io]
replace-with = "vendored-sources"

[source.vendored-sources]
directory = "vendor"
CARGO

%build
export CARGO_NET_OFFLINE=true
# Each of the three frontends uses its own build directory. The cargo steps are in each CMake (--locked), and the versions come from Cargo.lock; test programs and test hooks are not included.
# Plugin libraries find the core library in the same directory through RUNPATH $ORIGIN (INSTALL_RPATH in fcitx5/CMakeLists.txt): build-rpm.sh checks that all installed libraries resolve.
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

# The host services: four Rust programs from the root workspace (release profile; vendor/ comes from the same .cargo/config.toml).
cargo build --release --locked -p pinshuo-gateway -p pinshuo-backend-wanxiang -p pinshuo-init -p pinshuo-healthcheck

%install
%global __cmake_builddir %{_vpath_builddir}-fcitx5
%cmake_install
%global __cmake_builddir %{_vpath_builddir}-ibus
%cmake_install
%global __cmake_builddir %{_vpath_builddir}-ui
%cmake_install
# The license is handed to %%license; ui's CMake also installs them into the documentation directory, so keeping one copy is enough.
rm -f %{buildroot}%{_docdir}/pinshuo-ui/LICENSE %{buildroot}%{_docdir}/pinshuo-ui/NOTICE
for bin in pinshuo-gateway pinshuo-backend-wanxiang pinshuo-init pinshuo-healthcheck; do
    install -D -m 0755 target/release/$bin %{buildroot}%{_libexecdir}/pinshuo/$bin
done
install -D -m 0644 packaging/systemd/pinshuo-gateway.service %{buildroot}%{_userunitdir}/pinshuo-gateway.service
install -D -m 0644 packaging/systemd/pinshuo-wanxiang.service %{buildroot}%{_userunitdir}/pinshuo-wanxiang.service

# The main package has no files and is not generated; each frontend forms its own package. The icon paths are not shared: fcitx5-common installs pinshuo.svg and ibus-common installs ibus-pinshuo.svg
# (renamed in frontends/ibus/CMakeLists.txt), so the two frontends can be installed together, and so can the DEBs.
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

# The units are user units: nothing is enabled at install time (pinshuo-install.sh --mode host does that per user); removal stops them in every user session.
%preun -n pinshuo-services
%systemd_user_preun pinshuo-gateway.service pinshuo-wanxiang.service

%files -n pinshuo-services
%license LICENSE
%license NOTICE
%dir %{_libexecdir}/pinshuo
%{_libexecdir}/pinshuo/pinshuo-gateway
%{_libexecdir}/pinshuo/pinshuo-backend-wanxiang
%{_libexecdir}/pinshuo/pinshuo-init
%{_libexecdir}/pinshuo/pinshuo-healthcheck
%{_userunitdir}/pinshuo-gateway.service
%{_userunitdir}/pinshuo-wanxiang.service

%changelog
* Mon Dec 14 2026 Pinshuo-org <noreply@pinshuo.hagicode.com> - 0.1.0-1
- Initial source package for the COPR build; releases follow the git tags.
