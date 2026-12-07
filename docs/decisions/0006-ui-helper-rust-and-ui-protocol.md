# 0006 界面辅助进程:用 Rust 实现,契约是 protocol/ui

状态:已接受(2026-12-07)。细化 0005 的第 3 点,并补上 0005 留下的"实现语言"。

## 背景

0005 定了界面用 Qt Quick 辅助进程绘制,但留了两件事:辅助进程用什么语言写,以及它和前端之间说什么。0005 第 3 点写的是辅助进程"订阅 `protocol/client/` 中的 UI 状态消息",这等于让辅助进程自己去连 Gateway,和"按键、候选、语音事件都归前端与 Gateway"的分工冲突:辅助进程要重复一套会话、重连和降级逻辑,还要拿到用户的输入内容。

用户的运行时没有额外要求:不要求装 Python 或 Rust,Linux 上用发行版的 Qt,Windows 和 macOS 的发行包自带 Qt 库。

## 决定

1. **辅助进程用 Rust 写,经 cxx-qt 接 Qt Quick。** 位置 `frontends/ui/`,独立的 Cargo 工作区(它需要 Qt,不能进根工作区,否则没有 Qt 的机器上 `cargo build` 整个仓库会失败)。QML 在 `frontends/ui/qml/`,构建时由 cxx-qt-build 预编译进可执行文件。
2. **辅助进程不连 Gateway。** 前端把"此刻界面该是什么样"整理成 Scene,经本机地址发给辅助进程;鼠标点选和取消作为"请求"发回前端,前端再转成 `client.proto` 的 `PinyinSelect`、`PinyinPage`、`SpeechCancel`。这改写了 0005 第 3 点:契约是新的 `protocol/ui/ui.proto`(前端到辅助进程),不是 `protocol/client/` 里加 UI 消息。候选页和语音阶段直接复用 `client.proto` 的类型。
3. **契约用 gRPC 双向流,走本机 socket。** `UiService.Session` 一条流,Unix socket(Linux、macOS)或命名管道(Windows)。流的存亡就是辅助进程的存活信号;沿用 0002 的工具链,`pinshuo-proto` 一起生成 Rust 代码。
4. **安全规则写进契约:** 每个 Scene 在 200 毫秒内必须得到 SceneResult;前端只在收到 SHOWN 之后才收起系统自带候选窗;FAILED、超时、流断开、版本不一致,一律立刻显示系统自带候选窗。辅助进程在 Hello 里如实报告能力(覆盖层、光标跟随、鼠标点选、动画),前端据此决定要不要依赖它。
5. **协议是状态,不是命令。** 整份 Scene 替换,`seq` 单调递增,过期的 Scene 不应用但仍然回话;缺席的面板就是隐藏。这样丢一条消息不会让界面错位。

## 选 Rust 的依据

在 Fedora 45(Qt 6.11.2)的容器里实际做了:

- 探针:Rust 后台线程经 `qt_thread().queue` 更新 QML 属性,QML 打印出新值;可执行文件只动态链接 Qt6 Core、Gui、Qml 等,约 2 MB。
- 原型(`frontends/ui/`):gRPC 服务(tonic)在自己的线程里收 Scene,排回 Qt 主线程更新 `UiBridge` 的属性,QML 绘制;19 个测试通过,其中 5 个启动真实进程(Qt offscreen 加软件渲染),经 Unix socket 说协议,检查握手、SHOWN/HIDDEN、旧序号、版本不一致、首条不是 Hello,并检查渲染出的 PNG。肉眼看过候选卡片(高亮、预编辑、页码、累计行)和语音面板的图。
- 复用:`pinshuo-proto`(生成的 gRPC 代码)、tokio、tonic 与 Gateway 和后端是同一套;契约测试和假 Gateway 的写法可以照搬。
- 许可证:cxx-qt 是 MIT OR Apache-2.0,与本仓库的 Apache-2.0 兼容;Qt 仍然动态链接(见 `docs/compliance/qt-lgpl.md`)。

比较过的另外两条路:

- **Python + PySide6**:台阶已有现成实现,开发最快。放弃的原因:发行包要再带约 12 MB 的绑定和 Python 运行时;多一条发行链和一套与 Gateway 重复的 gRPC 代码;与仓库其余部分不是同一种语言。
- **C++**:没有额外桥接。放弃的原因:仓库里没有别的 C++ 服务端代码可复用(fcitx5 前端除外,它是插件不是服务),gRPC C++ 的构建依赖重,而 Rust 路线已经验证可行。

## 后果

- 放弃了:台阶 QML 到 Python 的直接搬运(QML 文件可以搬,Python 部分不能)。
- 要付出:cxx-qt 是比 PySide6 年轻的桥,0.x 版本号意味着升级时可能有接口变动,所以 `Cargo.toml` 固定在 0.10 并提交 `Cargo.lock`。构建需要 Qt 开发包和 C++ 工具链,在容器里做(`frontends/ui/tests/run-in-container.sh`),宿主只要 podman。
- 原型的几个选择:
  - 不用 `MultiEffect`。它要着色器,软件渲染(远程桌面、虚拟机、没有 GPU)下整块内容会消失;阴影用叠加的半透明圆角矩形。
  - 单元测试里的会话测试放在二进制 crate 内部(`src/session_tests.rs`),不放 `tests/`:cxx-qt 生成的 C++ 需要本 crate 的 Rust 桥代码,独立的集成测试目标链接不上。
  - 服务端收到流后立刻返回,Hello 的校验放进后台任务;否则先拿到响应再发 Hello 的客户端会和服务端互相等待(这个错误是测试挂住时发现的)。

## 待办(不在原型范围内)

- **音量来源**:已做(2026-12-07)。引擎契约新增 `SpeechLevel` RPC 和能力声明里的 `speech_level`(可选:不声明的后端不受影响);Gateway 在录音期间每 100 毫秒取一次、量化成 0.05 一档、只推变化,作为 `SessionEvent.speech_level` 送给前端;前端把它填进 `VoicePanel.level`。豆包引擎在 Wine 里自己录音、不报告音量,所以豆包后端另起一个读者(容器里是 `parec`,读同一个麦克风,只算峰值,音频不保存也不转发),见 `backends/doubao/src/service/level.rs`。**验证到的**:每一层的自动测试(假后端、网关事件流、前端核心的假辅助进程、豆包后端用假的电平命令),以及 `parec` 在本机 PipeWire 上能读到监听设备的数据。**没验证的**:真实的豆包引擎与真实麦克风(没有真引擎可用),在真实桌面上看到音量条随说话起伏。
- **位置与覆盖层**:Linux 已做(2026-12-07)。Wayland 走 wlr-layer-shell(`frontends/ui/cpp/overlay.cpp`,经 LayerShellQt:overlay 层、锚定左上加边距、键盘交互为无、不占排他区),X11 走 override-redirect;两者窗口都不接收输入(`WindowTransparentForInput`)。摆放规则在 `qml/main.qml`:光标下方,放不下翻到上方,夹进所在屏幕;没有光标时按 `Appearance.fallback_position` 居中。`HelperFeatures.overlay`、`caret_follow` 按实际模式如实报告:合成器没有 layer-shell(GNOME、weston)或在普通窗口模式下报 `false`,前端因此不收起系统候选窗。验证:无头 sway(两块屏、翻转、夹边、跨屏、不抢键盘焦点)、Xvfb(位置、不抢焦点)、weston(无 layer-shell 时报 false),都在容器里(`frontends/ui/tests/run-in-container.sh overlay`)。真实 KDE Plasma(KWin,Wayland)会话也验证过(`frontends/ui/tests/real-desktop.sh`,两块输出,一块缩放 1、一块缩放 1.5):让 KWin 自己报告窗口几何,卡片在光标下方、靠近底缘翻到上方、靠近右缘夹进输出、语音面板按回退位置居中,每块输出上都与预期逐像素相等;显示和收起都不改变活动窗口;layer-shell 请求是 overlay 层、键盘交互为无、输入区域为空(点击穿透在协议层成立);第一次显示到表面提交约 80 毫秒(两个样本)。**没验证**:真实的 GNOME 会话、实际鼠标点击穿过窗口的效果(没有在用户的桌面上合成点击)、缩放 2 及以上、上屏时间(只量到提交)、其他 KDE 版本。**没做**:Windows、macOS 的窗口薄壳。
- **鼠标点选与翻页**:`CandidatePicked`、`PageRequested`、`CancelRequested` 在契约里,原型没有发出。
- **前端一侧**:语音面板和候选卡片都已做(2026-12-07,见决策 0004 的补充):`frontends/common/src/ui-client.*`、`voice-view.*` 负责拉起(第一次激活时,沿用 0005)、连接、握手、发 Scene、200 毫秒的结果期限和退回预编辑,fcitx5 和 IBus 共用;并且与真的 `pinshuo-ui` 联调过(`frontends/fcitx5/tests/run-in-container.sh ui-interop`)。**没做的**:
  - 候选卡片:已做(2026-12-07),见决策 0004 的"候选卡片"一段。要点:辅助进程报告 `overlay` 和 `caret_follow`、前端拿得到全局光标坐标(X11)时才发;Wayland 下只有辅助进程报告 `locates_system_popup`(KDE:KWin 脚本报告系统候选窗的位置,见 0004)才发,否则系统候选窗照旧;`Appearance` 和 `picked_in_page` 没发。
  - 音量:已接通,见上面的"音量来源"。(原先没做的原因:引擎契约没有电平事件,豆包桥接的协议里也没有电平字段。现在由后端自己读麦克风提供。)
- **Windows 与 macOS**:命名管道传输、TSF 代理侧的客户端、Qt 发行包体积和启动时间,都没有验证。
- **依赖许可证扫描**:对 `frontends/ui/Cargo.lock` 跑一次许可证检查,结果写进 `docs/compliance/`。
