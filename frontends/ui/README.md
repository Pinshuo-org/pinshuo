# 界面辅助进程(pinshuo-ui)

用 Qt Quick 绘制候选卡片、语音面板和能力状态提示的独立进程。输入法前端(fcitx5、IBus、TSF 代理、macOS)拉起它,经本机 socket 说 `protocol/ui/` 的界面协议。它只显示,不处理按键,也不连 Gateway。决策见 `docs/decisions/0005`、`0006`。

当前是**原型**:协议、渲染和安全规则可用;Linux 上有覆盖层(不抢焦点、置顶、点击穿透)和光标跟随。没有鼠标点选。音量条的数据由前端按 `VoicePanel.level` 送来(来源见 0006)。Hello 里它按实际模式报告 `overlay`、`caret_follow`:Wayland 且合成器有 wlr-layer-shell(KDE、sway 等)或 X11 时为真;GNOME、weston 等没有 layer-shell 的合成器,或拿不到覆盖层时为假,前端据此保留系统自带候选窗。Windows、macOS 的窗口薄壳没做。

## 构成

| 文件 | 作用 |
| --- | --- |
| `src/server.rs` | `UiService` 的 gRPC 服务,不依赖 Qt。校验 Hello 和版本,按 seq 过滤过期的 Scene,每个 Scene 回一条 SceneResult,流关闭时收起界面。界面一侧只通过 `Sink` 接口,测试用假实现。 |
| `src/view.rs` | 把 Scene 展平成 QML 能直接用的状态(候选用 U+001F 连成一个字符串、高亮越界截断、音量限幅、能力提示文字)。 |
| `src/bridge.rs` | cxx-qt 的 `UiBridge`:属性即界面状态;`Sink` 的 Qt 实现经 `qt_thread().queue` 把更新排回主线程。 |
| `qml/main.qml` | 候选卡片(高亮方块移动、累计行、页码)、语音面板(状态、音量条、草稿)、提示条;`PINSHUO_UI_SNAPSHOT_DIR` 设置后每个 Scene 渲染成 `scene-<seq>.png`。 |
| `cpp/overlay.{h,cpp}`、`src/overlay.rs` | 覆盖层薄壳:启动时探测合成器是否有 layer-shell(模式 0 普通窗口、1 layer-shell、2 X11),把窗口接到 layer-shell 或 X11,按坐标移动。 |
| `src/real_tests.rs`、`tests/real-desktop.sh` | 真实 KDE Wayland 会话里的覆盖层验证(每块输出、不同缩放),全部 `#[ignore]`。 |
| `src/overlay_tests.rs` | 覆盖层与跟随光标的测试:无头 sway(2 块屏)、Xvfb、weston(无 layer-shell)。全部 `#[ignore]`,由 `run-in-container.sh overlay` 运行。 |
| `src/session_tests.rs` | 启动真实进程(Qt offscreen、软件渲染),经 Unix socket 说协议的端到端测试。 |

## 运行

```
pinshuo-ui [--listen <socket 路径>]      默认 $XDG_RUNTIME_DIR/pinshuo-ui.sock
```

环境变量:`PINSHUO_UI_SNAPSHOT_DIR`(渲染快照目录)。Qt 的平台、渲染后端用 Qt 自己的变量(`QT_QPA_PLATFORM`、`QT_QUICK_BACKEND`)。socket 权限 0600。

## 构建和测试

宿主只需要 podman;镜像是 Fedora 45 加 Qt 6.11、gcc、Rust(`Containerfile`)。

```
frontends/ui/tests/run-in-container.sh build   # 构建
frontends/ui/tests/run-in-container.sh test    # 全部测试
frontends/ui/tests/run-in-container.sh shots   # 会话测试,PNG 留在 target-shots/<测试名>/
frontends/ui/tests/run-in-container.sh overlay # 覆盖层:无头 sway、Xvfb、weston,用截图量窗口位置
frontends/ui/tests/run-in-container.sh package     # RPM(Fedora 容器)+ 干净容器里装上并启动
frontends/ui/tests/run-in-container.sh package-deb # DEB(Debian 13 容器)+ 干净容器里装上并启动
frontends/ui/tests/real-desktop.sh             # 在你正在用的 KDE Wayland 会话里验证覆盖层(见下)
```

## 发行包

单个包 `pinshuo-ui`(`CMakeLists.txt`,CPack 生成 RPM 和 DEB;CMake 只是包一层 `cargo build --release --locked`)。包里是 `/usr/bin/pinshuo-ui` 和 `LICENSE`、`NOTICE`、`THIRD-PARTY-NOTICES.md`(在 `packaging/`)。Qt 动态链接,依赖发行版自己的 Qt 6:RPM 需要 `qt6-qtwayland`、`layer-shell-qt`,DEB 需要 `qml6-module-qtquick`、`qt6-wayland`、`layer-shell-qt`,其余共享库依赖由 rpmbuild、`dpkg-shlibdeps` 按 ELF 算出。DEB 的 Maintainer 是必填字段,仓库里不替发行者写:配置时给 `-DPINSHUO_PACKAGE_MAINTAINER="名字 <邮箱>"`。

`package` 和 `package-deb` 分两段:第一段在构建容器里检查包里装了什么、依赖什么、`ldd` 里有没有仅 GPL 的 Qt 库(名单见 `docs/compliance/qt-lgpl.md`)、安装卸载后什么都不留;第二段在一个**干净**的容器里只按包声明的依赖安装,启动辅助进程(offscreen),确认 socket 建立、日志里没有 QML 或平台插件错误。DEB 还有一个负对照:去掉 `qml6-module-qtquick` 后辅助进程必须起不来,证明这条依赖是必要的。

Debian 13 自带的 rustc 是 1.85,比 cxx、tonic 需要的 1.88 低,所以 Debian 的构建镜像(`Containerfile.debian`)以官方 `rust:1-trixie` 为底,再装 Qt 6 开发包。Debian 13 的 layer-shell-qt 是 6.3.4,没有 `setWantsToBeOnActiveScreen` 和 `setScreen`(6.4 起才有);`cpp/overlay.cpp` 按编译期可用的接口选,6.3 下指定屏幕的能力较弱。

**没验证的:** 覆盖层在 layer-shell-qt 6.3.4 上的实际行为(Debian 上只编译、打包、起进程,没有跑 `overlay` 那组桌面测试);包没有签名;Ubuntu 等其他发行版;装好后在真实桌面上用;`Cargo.lock` 里 Rust 依赖的许可证没有扫描(`THIRD-PARTY-NOTICES.md` 里如实写了不完整)。

`real-desktop.sh` 在容器里只构建,测试在宿主上跑,辅助进程用真的 KWin:会在屏幕上短暂弹出卡片和语音面板,约一分钟,不改设置、不点击、不输入。位置不靠截图量(真实桌面的内容在变),而是让 KWin 经一个只读的脚本报告窗口几何(`src/real_tests.rs`)。需要宿主有 Qt 6 运行库、`layer-shell-qt`、`kscreen-doctor`、`busctl`、`dbus-monitor`。

源码只读挂载;构建产物和 crates 缓存在 podman 命名卷里(`pinshuo-ui-target`、`pinshuo-ui-cargo`),不落到宿主仓库。构建要下载 crates,需要网络。`Cargo.lock` 单独以可写方式挂入,所以它会被更新,是要提交的文件。

## 已知事项

- 本 crate 有自己的 `[workspace]`,不在仓库根工作区里:根工作区的 `cargo build` 不需要 Qt。
- cxx-qt-build 会往源码目录写 `.qmlls.ini`(给编辑器的 QML 语言服务用,已被忽略)。容器脚本先在宿主建一个空文件,让它跳过。
- 单元测试的可执行文件被 cxx-qt-build 放在 `target/debug/build/` 深处,会话测试靠 `CARGO_TARGET_DIR` 找 `target/debug/pinshuo-ui`,所以脚本先 `cargo build` 再 `cargo test`。
- 日志不记录预编辑、累计行、候选文字、草稿、最终文字(协议的隐私约定)。
