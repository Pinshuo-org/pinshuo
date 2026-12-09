# 0020 剩余的 C++:fcitx5 和 IBus 改成 Rust 的方案

状态:**已接受**(2026-12-08)。维护者的决定:fcitx5 保留薄 C++ 壳,其余能转 Rust 的全部转。证据来自两个可行性验证,验证代码在会话的临时目录里,没有放进仓库。移植进度见文末"进度"。

## 背景

0016 把 Windows 前端改成了 Rust,0017、0019 去掉了万象后端的 C 垫片和搜狗后端的 C++ 适配层。剩下的 C/C++:

| 位置 | 行数 | 状态 |
| --- | --- | --- |
| `frontends/common` | 约 7100(源码约 4400,其余是测试) | fcitx5 和 IBus 共用的核心,链接 gRPC C++ |
| `frontends/fcitx5` | 约 3000(源码约 660,其余是测试) | fcitx5 插件 |
| `frontends/ibus` | 约 1370(引擎约 490) | libibus 引擎进程;`experiment/` 里还有两个早期 C 文件 |
| `frontends/ui/cpp` | 约 320 | 覆盖层窗口,用 layer-shell-qt 和 Qt 窗口的 C++ 类 |

## 验证结果(2026-12-08,均在容器里,没有改仓库)

**IBus 引擎可以纯 Rust**(有条件):
- glib-rs 子类化 `IBusEngine`,手写 libibus 的 FFI(约 200 行),引擎源码共 473 行。
- 真实 `ibus-daemon` 按 component XML 拉起它,20 项端到端检查通过;换成什么都不做的对照引擎后 10 项失败。
- tokio 线程经 `MainContext::invoke` 回到 GLib 主线程更新候选表有效;进程内 tonic 往返有效。
- 依赖 90 个 crate,没有 GPL 或 LGPL;动态链接 libibus 和 glib。

**fcitx5 插件可以缩成薄壳,逻辑全在 Rust**(有条件):
- 一个 Rust cdylib(1.32 MB,只依赖 libgcc_s、libm、libc)加两个 C++ 壳(拼音 143 行、语音 146 行,各含一份 92 行的共用头文件)。真实 fcitx5 5.1.23 进程内加载,拼音、语音、失焦先 Reset、两个插件共享同一个核心实例(会话只开一次)都通过;壳不转发时断言失败。
- 4 个场景各重复 10 次,40/40 通过,线程在卸载后归零。
- 体积:Rust 核心加两个壳约 1.45 MB;现在的安装目录里 `libpinshuo_core.so` 加 gRPC、protobuf 六个库约 13.7 MB。
- **fcitx5 这一条留不下零 C++**:插件必须是继承 fcitx5 C++ 类的 C++ 对象。能做到的下限是约 240 行壳。

**不能淘汰:`frontends/ui/cpp/overlay.cpp`**。它调 layer-shell-qt 的 C++ 类,没有 C 接口,要去掉得换界面方案。0016 的判断不变。

## 建议的方案

1. **新建 Rust 的前端核心 crate**,取代 `frontends/common`:Gateway 连接、会话表、拼音状态机、语音状态机(含热键、点按不闪、Esc)、`speech-engines`、配置文件读取,对外是回调接口(渲染、上屏、定时器、投递到主线程)。Windows 代理里已有一份拼音状态机;移植时合并成一份,避免继续有两份行为要对齐。测试从 `voice-core-harness.cpp` 等逐条移植,假 Gateway 用 Rust 重写。
2. **界面辅助进程的客户端和状态**(`ui-client`、`card-view`、`voice-view`、`status-watcher`,约 1150 行)也进核心 crate。验证没有覆盖这部分,是最大的未知量。
3. **IBus 引擎**用核心 crate,写成 Rust 进程;`experiment/` 删除。
4. **fcitx5**:两个插件各一个 C++ 壳(约 240 行),链接 Rust 的 cdylib(进程内唯一,继续满足决策 0004 第 6 条)。
5. 全部完成后删除 `frontends/common` 的 C++ 和 CMake,以及 0016 记的 Windows 移植死代码。

完成后仓库里的 C++ 只剩:fcitx5 壳约 240 行(必须)、`frontends/ui/cpp/overlay.cpp` 约 255 行(换界面方案之前不能去)。

## 决定

1. **终点**:fcitx5 留约 240 行 C++ 壳(必须);`frontends/ui/cpp/overlay.cpp` 留(换界面方案之前不能去);其余 C++ 全部移植成 Rust。维护者已确认。
2. **IBus 手写 libibus 布局**:接受,靠端到端测试和偏移测试防护(与 0017 同样的取舍)。
3. **顺序**(执行方定):先做 Rust 前端核心 crate(`frontends/core`),再做 IBus 引擎和 fcitx5 的 Rust cdylib 加壳。
4. **不并存**(执行方定):每一块的 Rust 版通过移植过来的测试后就删除对应的 C++ 版,C++ 留在 git 历史里;不为回退保留两套实现。切换点没有回退,所以删除前要求 Rust 版的测试覆盖 C++ 版的全部场景(没移植的场景在进度里列出原因)。

## 验证里没覆盖的

- 状态面板、卡片界面、`speech-engines`、语音热键配置;按键映射只做了子集。
- 真实 Gateway 联调、真实桌面(Wayland、X11)里的输入、候选窗渲染;只在 Fedora 45 容器里试过,没有 Debian、Ubuntu。
- IBus 的同步 `PinyinKey` 调用对主线程的影响、`SessionEvents` 长流与 GLib 主循环并存、逐上下文的 `SetEngine`;过期应答的丢弃竞态(测试里按键间隔 250 ms,没触发)。
- 手写布局没有用 C 的 `offsetof` 对照头文件量过。
- 没有 TSAN 或压力测试。
- fcitx5 验证里发现 `addTimeEvent` 的 `accuracy` 传 0 时,一个 80 ms 的定时器实测 200 ms 才触发。现有 C++ 的 `pinyin-engine.cpp` 和 `voice-addon.cpp` 都传 0,"点按不闪"的 150 ms 阈值在真机上可能被拉长。这是已有的问题,与是否改 Rust 无关,这次没有改。

## 进度

- 2026-12-08:建立 `frontends/core` 骨架(`host.rs`、`types.rs`),并行移植:基础层和拼音(`address`、`connection`、`client`、`session`、`pinyin`、`config_files`、`speech_engines`、`voice_key`),以及界面客户端、候选卡片和状态监视(`ui_client`、`card_view`、`candidate_ui`、`status_watcher`)。语音(`voice`、`voice_view`)、IBus 引擎、fcitx5 壳还没开始。
- 2026-12-08(完成):
  - `frontends/core`(Rust)完成:基础层、拼音、界面客户端、候选卡片、状态监视、语音,约 245 个测试(`cargo test -p pinshuo-frontend-core`),假 Gateway 和假界面辅助进程是 Rust 的 tonic 服务端。
  - IBus:纯 Rust(`frontends/ibus`,glib-rs 子类化 `IBusEngine`,手写 libibus FFI,启动时 `verify_layout()` 核对类大小,偏移用 C 的 `offsetof` 量过并有单元测试);容器里真实 `ibus-daemon` 下 17 个场景(118 项断言)通过;RPM 和 DEB 打包检查通过。旧的 `engine.cpp`、`experiment/`、C++ harness 已删除。
  - fcitx5:Rust cdylib(`frontends/fcitx5/core`,手写 C ABI 头文件)加 242 行 C++ 壳(`frontends/fcitx5/src`);容器里真 fcitx5 下 load、pinyin、voice、shell 场景通过,RPM 打包检查通过。壳里把定时器精度改成 1 µs(原来传 0 会让 80 ms 的定时器拖到 200 ms,上面"验证里没覆盖的"最后一条已修复)。
  - `frontends/common`(C++ 核心、测试、CMake、Containerfile.debian)和 0016 记的 Windows 移植死代码已删除;`frontends/ui` 的图标改用自己的拷贝。
  - 现在仓库里的 C++ 只剩:fcitx5 壳(242 行)和 `frontends/ui/cpp/overlay.cpp`(layer-shell-qt 的 C++ 类)。
  - 没覆盖或有差异:fcitx5 壳的 DEB 只验证过能构建(见 fcitx5 README);旧 voice-harness 里的 `ime-inactive` 场景没有移植;`CardView` 没有实现 `CardSink`,fcitx5 和 IBus 各自包了一层适配类型;Windows 代理的拼音状态机还没并入 core;真实桌面(Wayland、X11)里的输入没有在 Rust 版上重测。
