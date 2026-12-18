# Local build (Fedora)

Most components can be built and tested directly on the host, without a container. This page records the dependencies and commands verified on Fedora 45. The container path (`tests/run-in-container.sh`) still works, and CI and packaging checks use it.

## Dependencies

Install Rust `stable` with rustup, then add the Windows targets:

```bash
rustup target add x86_64-pc-windows-msvc i686-pc-windows-msvc aarch64-pc-windows-msvc
cargo install cargo-xwin
```

System packages:

```bash
sudo dnf -y install \
  gcc gcc-c++ make cmake ninja-build pkgconf-pkg-config \
  clang lld llvm \
  ibus-devel glib2-devel \
  fcitx5-devel libime-devel libime-data \
  qt6-qtbase-devel qt6-qtdeclarative-devel qt6-qtshadertools-devel qt6-qtwayland-devel \
  mesa-libGL-devel libxkbcommon-devel layer-shell-qt-devel wayland-devel \
  librime-devel openssl-devel mingw-nsis-base
```

| Package | Used for |
| --- | --- |
| `clang` `lld` `llvm` | Handling C dependencies when `cargo xwin` cross-compiles the Windows targets |
| `mingw-nsis-base` | Provides `makensis` for the Windows installer (`build-installer.sh`) |
| `cmake` `ninja-build` | CMake builds of `frontends/fcitx5` and `frontends/ibus` |
| `ibus-devel` `glib2-devel` | `frontends/ibus` |
| `fcitx5-devel` | `frontends/fcitx5`, `backends/libime` |
| `libime-devel` `libime-data` | `backends/libime` |
| `qt6-*`, `layer-shell-qt-devel`, `wayland-devel`, `libxkbcommon-devel`, `mesa-libGL-devel` | `frontends/ui` |
| `librime-devel` | `backends/wanxiang`. It still builds without it, but in "no engine" mode, with a warning only |

Check:

```bash
for p in ibus-1.0 glib-2.0 Fcitx5Core xkbcommon wayland-client; do printf '%-14s' $p; pkg-config --exists $p && echo ok || echo missing; done
command -v clang-cl clang cmake lld-link; ls /usr/include/rime_api.h
```

The first run of `cargo xwin` downloads the Windows SDK and CRT to `~/.cache/cargo-xwin` (about 1.6 GB).

## Commands

| Component | Command | Notes |
| --- | --- | --- |
| Root workspace (Gateway, backends, frontend core, IBus, fcitx5 core, CLI) | `cargo build --locked --workspace`, `cargo test --locked --workspace` | |
| fcitx5 frontend (C++ shim plus Rust core) | `cmake -S frontends/fcitx5 -B <build dir> -G Ninja -DCMAKE_BUILD_TYPE=Debug`, then `cmake --build <build dir>` | Keep the build directory outside the repository. The test harness only compiles; running it needs the fcitx5 environment (the `load`, `pinyin`, `voice` and `shell` runs in the container) |
| IBus frontend | `cmake -S frontends/ibus -B <build dir> -G Ninja`, then `cmake --build <build dir>`, or `cargo build --locked -p pinshuo-ibus` | |
| Interface helper process | `cargo build --locked` inside `frontends/ui/` (compile only). Tests always go through the container: `frontends/ui/tests/run-in-container.sh test` | Separate workspace. UI tests do not run on the host: they open windows, read the developer's configuration, and disturb the desktop in use. See "Known issues" below |
| Wanxiang backend (real librime) | `cargo test --locked -p pinshuo-backend-wanxiang` | Needs `librime-devel`. `build.rs` does not watch the header: if you build the "no engine" version first and then install `librime-devel`, the cached warning keeps replaying and the real librime tests (`real_rime*.rs`, `#![cfg(pinshuo_rime)]`) are skipped entirely. After installing, run `cargo clean -p pinshuo-backend-wanxiang`; the output should no longer report "rime_api.h not found" |
| libime backend | `cargo build --locked` and `cargo test --locked` inside `backends/libime/` | Separate workspace |
| Windows frontend (TSF) | `frontends/tsf/scripts/build.sh [x86_64\|i686\|aarch64]` | Output goes to `frontends/tsf/dist/<arch>/`. i686 prints a batch of `LNK4099` link warnings (`libcmt.i386.pdb` not found); they only affect debug symbols |
| Windows installer (NSIS) | `frontends/tsf/scripts/build-installer.sh [x86_64\|i686\|aarch64] --out <dir>` | Run `build.sh` first; needs `makensis`, see "Known issues" |

## Running the fcitx5 harness on the host

The harness is an in-process fcitx5 loading test and does not need the fcitx5 daemon. If fcitx5 is already running on the host, give the harness an isolated set of `XDG_*` directories and unset `WAYLAND_DISPLAY` and `DISPLAY`, so the input method in use is not touched. The scenario lists are at the top of `frontends/fcitx5/tests/run-in-container.sh` (`LOAD_MODES`, `PINYIN_SCENARIOS`, `VOICE_SCENARIOS`, `SHELL_SCENARIOS`); each scenario runs in its own process:

```bash
B=<build dir>; H=$(mktemp -d); mkdir -p $H/{cfg,data,run,cache}; chmod 700 $H/run
env -u WAYLAND_DISPLAY -u DISPLAY HOME=$H XDG_CONFIG_HOME=$H/cfg XDG_DATA_HOME=$H/data XDG_RUNTIME_DIR=$H/run XDG_CACHE_HOME=$H/cache \
  timeout 120 $B/load-harness unix $B          # other programs: pinyin-harness, voice-shell-harness, shell-harness
```

On Fedora 45 all four groups pass: `load` 5 scenarios, `pinyin` 18, `voice` 13, `shell` 6.

## Known issues

- **UI session tests read the developer's configuration (fixed):** the helper process reads `~/.config/kdeglobals` and `~/.config/pinshuo/` at startup. With KDE's animations sped up (`AnimationDurationFactor=0.5`), the pause on the voice "done" scene is halved, so `choice_gives_way_to_the_final_text`, `voice_panel_is_shown` and `voice_verification_runs_through_its_stages` in `session_tests` do not see `scene-2.png` in time and time out. The container has no such configuration, so the tests always passed there. `Helper::spawn_with_env` now points `XDG_CONFIG_HOME` and `APPDATA` at a temporary directory per test, and host and container results match (322 passed, 0 failed, 31 ignored). Any new test that starts the helper process must also isolate the configuration directory.
- **UI tests run only in the container (decision):** running them on the host disturbs the interface in use, so `frontends/ui/tests/run-in-container.sh test|shots|overlay|package|package-deb` is the entry point for UI tests. The note in the previous item that "host and container results match" only means that the two behave the same once the configuration directory is isolated; it does not recommend running the tests on the host.
- **Parts that only run in the container:** `frontends/ui/tests/run-in-container.sh overlay` (headless sway, Xvfb, weston), and the `package` and `package-deb` steps of each frontend.
- **`--locked` and lock files:** `backends/libime` is a separate workspace that depends on crates of the root workspace. If the root workspace dependencies change and its `Cargo.lock` is not updated, `cargo build --locked` fails with "cannot update the lock file" (the Qingjian backend is the same; not verified). Run `cargo update --workspace` inside that directory and commit the `Cargo.lock`.
- **Read-only checks must not write the lock file:** to see which packages would change, use `cargo update --workspace --dry-run`.
- **IBus scenarios (run on the host, all 17 pass):** `ibus-daemon` reads only `/usr/share/ibus/component`, which is fixed at compile time; it ignores `IBUS_COMPONENT_PATH`, `XDG_DATA_DIRS` and `XDG_DATA_HOME`. So each scenario runs in a private mount namespace from `unshare --map-root-user --mount`: a directory is `mount --bind`-ed onto `/usr/share/ibus/component`, containing the built `pinshuo.xml` and `pinshuo-voice.xml`, **plus all the system's own `*.xml` files** (without `simple.xml`, `toolbar-disable` cannot switch to `xkb:us::eng` and fails). Other key points: `ibus-daemon` runs with `--config=disable` (otherwise it reports "Can not execute default config program"), wrapped in `dbus-run-session`, with `DISPLAY`, `WAYLAND_DISPLAY` and `DBUS_SESSION_BUS_ADDRESS` unset; `HOME`, `XDG_RUNTIME_DIR` and the fake Gateway socket all live under short paths in `/run/user/<uid>/`, because a long path makes `ibus-daemon` fail to start with `SUN_LEN` ("Address already in use"). Scenario names are in the `SCENARIOS` list in `run-in-container.sh`; each scenario runs in its own process, with the harness `target/debug/examples/ibus-harness <scenario> <Gateway socket>`. After the daemon exits it leaves `xdg-desktop-portal` D-Bus noise, which does not affect the results.
- **NSIS installer (verified):** `frontends/tsf/scripts/build-installer.sh <arch> --out <dir>` needs Fedora's `mingw-nsis-base` (provides `/usr/bin/makensis`, version 3.12), and it requires that `scripts/build.sh <arch>` has already produced `dist/<arch>/`. All three architectures (x86_64, i686, aarch64) produce `pinshuo-windows-<arch>-setup.exe` (about 0.9 to 1.0 MB). If `PINSHUO_SIGN_CMD` is not set, it prints "stays unsigned", and the output is unsigned. Only the build was verified; the installer has not been run on Windows. By default the output goes to `frontends/tsf/`; `*.exe` is ignored, and `--out` keeps the directory clean.
