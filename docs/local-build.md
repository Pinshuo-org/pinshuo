# 本机构建(Fedora)

大部分组件可以直接在本机构建和测试,不必走容器。本页记录 Fedora 45 上验证过的依赖和命令。容器路径(`tests/run-in-container.sh`)仍然可用,CI 和打包检查用的是它。

## 依赖

Rust 用 rustup 装 `stable`,再加 Windows 目标:

```bash
rustup target add x86_64-pc-windows-msvc i686-pc-windows-msvc aarch64-pc-windows-msvc
cargo install cargo-xwin
```

系统包:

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

| 包 | 用在哪里 |
| --- | --- |
| `clang` `lld` `llvm` | `cargo xwin` 交叉编译 Windows 目标时处理 C 依赖 |
| `mingw-nsis-base` | 提供 `makensis`,Windows 安装器(`build-installer.sh`) |
| `cmake` `ninja-build` | `frontends/fcitx5`、`frontends/ibus` 的 CMake 构建 |
| `ibus-devel` `glib2-devel` | `frontends/ibus` |
| `fcitx5-devel` | `frontends/fcitx5`、`backends/libime` |
| `libime-devel` `libime-data` | `backends/libime` |
| `qt6-*`、`layer-shell-qt-devel`、`wayland-devel`、`libxkbcommon-devel`、`mesa-libGL-devel` | `frontends/ui` |
| `librime-devel` | `backends/wanxiang`。缺了也能编,但以"无引擎"方式构建,只给 warning |

检查:

```bash
for p in ibus-1.0 glib-2.0 Fcitx5Core xkbcommon wayland-client; do printf '%-14s' $p; pkg-config --exists $p && echo ok || echo missing; done
command -v clang-cl clang cmake lld-link; ls /usr/include/rime_api.h
```

`cargo xwin` 第一次运行会把 Windows SDK 和 CRT 下到 `~/.cache/cargo-xwin`(约 1.6 GB)。

## 命令

| 组件 | 命令 | 备注 |
| --- | --- | --- |
| 根工作区(Gateway、后端、前端核心、IBus、fcitx5 核心、命令行) | `cargo build --locked --workspace`、`cargo test --locked --workspace` | |
| fcitx5 前端(C++ 薄壳加 Rust 核心) | `cmake -S frontends/fcitx5 -B <构建目录> -G Ninja -DCMAKE_BUILD_TYPE=Debug` 再 `cmake --build <构建目录>` | 构建目录放在仓库外,测试 harness 只编译,运行要 fcitx5 环境(容器里的 `load`、`pinyin`、`voice`、`shell`) |
| IBus 前端 | `cmake -S frontends/ibus -B <构建目录> -G Ninja` 再 `cmake --build <构建目录>`,或 `cargo build --locked -p pinshuo-ibus` | |
| 界面辅助进程 | 在 `frontends/ui/` 里 `cargo build --locked`(只编译)。测试一律走容器:`frontends/ui/tests/run-in-container.sh test` | 独立工作区。UI 测试不在本机跑:会拉起窗口、读开发机的配置,干扰正在使用的桌面。见下面"已知问题" |
| 万象后端(真实 librime) | `cargo test --locked -p pinshuo-backend-wanxiang` | 需要 `librime-devel`。`build.rs` 没有监视头文件:先编过一次"无引擎"版本再装 `librime-devel`,缓存的 warning 会一直重放,真实 librime 测试(`real_rime*.rs`,`#![cfg(pinshuo_rime)]`)被整个跳过。装完运行 `cargo clean -p pinshuo-backend-wanxiang`,输出里不应再有"未找到 rime_api.h" |
| libime 后端 | 在 `backends/libime/` 里 `cargo build --locked`、`cargo test --locked` | 独立工作区 |
| Windows 前端(TSF) | `frontends/tsf/scripts/build.sh [x86_64\|i686\|aarch64]` | 产物在 `frontends/tsf/dist/<架构>/`。i686 会有一批 `LNK4099` 链接 warning(找不到 `libcmt.i386.pdb`),只影响调试符号 |
| Windows 安装器(NSIS) | `frontends/tsf/scripts/build-installer.sh [x86_64\|i686\|aarch64] --out <目录>` | 先跑 `build.sh`;要 `makensis`,见"已知问题" |

## 本机运行 fcitx5 harness

harness 是进程内的 fcitx5 加载测试,不需要启动 fcitx5 守护进程。本机已经有 fcitx5 在运行时,给它一套隔离的 `XDG_*` 目录并去掉 `WAYLAND_DISPLAY`、`DISPLAY`,不会碰到正在用的输入法。场景列表在 `frontends/fcitx5/tests/run-in-container.sh` 开头(`LOAD_MODES`、`PINYIN_SCENARIOS`、`VOICE_SCENARIOS`、`SHELL_SCENARIOS`),一个场景一个进程:

```bash
B=<构建目录>; H=$(mktemp -d); mkdir -p $H/{cfg,data,run,cache}; chmod 700 $H/run
env -u WAYLAND_DISPLAY -u DISPLAY HOME=$H XDG_CONFIG_HOME=$H/cfg XDG_DATA_HOME=$H/data XDG_RUNTIME_DIR=$H/run XDG_CACHE_HOME=$H/cache \
  timeout 120 $B/load-harness unix $B          # 其余程序:pinyin-harness、voice-shell-harness、shell-harness
```

Fedora 45 上 4 组全部通过:`load` 5 个、`pinyin` 18 个、`voice` 13 个、`shell` 6 个场景。

## 已知问题

- **UI 会话测试读开发机的配置(已修):** 辅助进程启动时会读 `~/.config/kdeglobals` 和 `~/.config/pinshuo/`。KDE 里把动画调快(`AnimationDurationFactor=0.5`)后,语音"完成"那一幕的停留缩短一半,`session_tests` 里的 `choice_gives_way_to_the_final_text`、`voice_panel_is_shown`、`voice_verification_runs_through_its_stages` 就等不到 `scene-2.png`,超时失败。容器里没有这份配置,所以容器里一直是通过的。现在 `Helper::spawn_with_env` 把 `XDG_CONFIG_HOME` 和 `APPDATA` 指向每个测试自己的临时目录,本机和容器结果一致(322 个通过,0 个失败,31 个忽略)。以后新写会启动辅助进程的测试,也要隔离配置目录。
- **UI 测试只在容器里跑(决定):** 本机跑会干扰正在使用的界面,所以 `frontends/ui/tests/run-in-container.sh test|shots|overlay|package|package-deb` 才是 UI 测试的入口;下一条里"本机和容器结果一致"的记录只说明隔离配置目录后两边行为相同,不表示推荐在本机跑。
- **只能在容器里跑的部分:** `frontends/ui/tests/run-in-container.sh overlay`(无头 sway、Xvfb、weston)、各前端的 `package`、`package-deb`。
- **`--locked` 与锁文件:** `backends/libime` 是独立工作区,依赖根工作区的 crate。根工作区的依赖变了而它的 `Cargo.lock` 没更新时,`cargo build --locked` 会报 "cannot update the lock file"(青简后端同理,没有验证过)。在对应目录里运行 `cargo update --workspace` 并提交 `Cargo.lock`。
- **只读检查别写锁文件:** 想看哪些包会变,用 `cargo update --workspace --dry-run`。
- **IBus 场景(本机能跑,17 个全部通过):** `ibus-daemon` 只读编译时写死的 `/usr/share/ibus/component`,不理 `IBUS_COMPONENT_PATH`、`XDG_DATA_DIRS`、`XDG_DATA_HOME`,所以每个场景在 `unshare --map-root-user --mount` 的私有挂载命名空间里跑:把一个目录 `mount --bind` 到 `/usr/share/ibus/component`,目录里放构建出的 `pinshuo.xml`、`pinshuo-voice.xml`,**再加上系统自带的全部 `*.xml`**(缺了 `simple.xml`,`toolbar-disable` 切不到 `xkb:us::eng` 会失败)。其余要点:`ibus-daemon` 加 `--config=disable`(否则报 "Can not execute default config program"),外面套 `dbus-run-session`,去掉 `DISPLAY`、`WAYLAND_DISPLAY`、`DBUS_SESSION_BUS_ADDRESS`;`HOME`、`XDG_RUNTIME_DIR`、假 Gateway 的 socket 都放在 `/run/user/<uid>/` 下的短路径里,路径太长 `ibus-daemon` 会因 `SUN_LEN` 起不来("Address already in use")。场景名见 `run-in-container.sh` 里的 `SCENARIOS`,一个场景一个进程,harness 是 `target/debug/examples/ibus-harness <场景> <Gateway socket>`。daemon 退出后会留下 `xdg-desktop-portal` 的 D-Bus 噪声,不影响结果。
- **NSIS 安装器(已验证):** `frontends/tsf/scripts/build-installer.sh <架构> --out <目录>` 需要 Fedora 的 `mingw-nsis-base`(提供 `/usr/bin/makensis`,版本 3.12),前提是 `scripts/build.sh <架构>` 已经产出 `dist/<架构>/`。x86_64、i686、aarch64 三个架构都能出 `pinshuo-windows-<架构>-setup.exe`(约 0.9 到 1.0 MB)。没有设 `PINSHUO_SIGN_CMD` 时会打印"stays unsigned",产物未签名。这里只验证了能构建,没有在 Windows 上运行过安装器。默认输出到 `frontends/tsf/`,`*.exe` 已被忽略,想保持目录干净就用 `--out`。
