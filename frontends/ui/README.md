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
frontends/ui/tests/real-desktop.sh             # 在你正在用的 KDE Wayland 会话里验证覆盖层(见下)
```

`real-desktop.sh` 在容器里只构建,测试在宿主上跑,辅助进程用真的 KWin:会在屏幕上短暂弹出卡片和语音面板,约一分钟,不改设置、不点击、不输入。位置不靠截图量(真实桌面的内容在变),而是让 KWin 经一个只读的脚本报告窗口几何(`src/real_tests.rs`)。需要宿主有 Qt 6 运行库、`layer-shell-qt`、`kscreen-doctor`、`busctl`、`dbus-monitor`。

源码只读挂载;构建产物和 crates 缓存在 podman 命名卷里(`pinshuo-ui-target`、`pinshuo-ui-cargo`),不落到宿主仓库。构建要下载 crates,需要网络。`Cargo.lock` 单独以可写方式挂入,所以它会被更新,是要提交的文件。

## 已知事项

- 本 crate 有自己的 `[workspace]`,不在仓库根工作区里:根工作区的 `cargo build` 不需要 Qt。
- cxx-qt-build 会往源码目录写 `.qmlls.ini`(给编辑器的 QML 语言服务用,已被忽略)。容器脚本先在宿主建一个空文件,让它跳过。
- 单元测试的可执行文件被 cxx-qt-build 放在 `target/debug/build/` 深处,会话测试靠 `CARGO_TARGET_DIR` 找 `target/debug/pinshuo-ui`,所以脚本先 `cargo build` 再 `cargo test`。
- 日志不记录预编辑、累计行、候选文字、草稿、最终文字(协议的隐私约定)。
