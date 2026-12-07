# Qt 与 PySide6 许可证:模块核对与合规清单

状态:草案(2026-12-07)。不是法律意见;正式分发前需要熟悉开源合规的人审阅。

## 范围

拼说前端的候选卡片和语音面板,计划沿用台阶输入法(`newbe-mono/repos/taijie-ime`)的做法:一个独立的 Qt Quick 辅助进程负责绘制,输入法插件本身不链接 Qt。本文只管这个辅助进程。仓库本身是 Apache-2.0(`LICENSE`),Qt 走 LGPL v3 选项,动态链接。

## 1. 辅助进程实际用到的 Qt 模块

来源:读台阶 `scripts/taijie-candidates`、`taijie-voice-hud`、`taijie-toolbar` 的 `import`,再用 PySide6 6.12.1 运行一张最小 QML 卡片(`QtQuick`、`QtQuick.Effects`),记录进程真正加载的文件(测量方法见 `qt-bundle-size.md`)。

| 模块或组件 | 用在哪里 | 许可证 | 依据 |
| --- | --- | --- | --- |
| Qt Core、Gui | 全部 | LGPL-3.0-only 或 GPL-3.0-only | Qt 6.12 官方许可证页未将其列入仅 GPL 的模块;本机 `qt6-qtbase` 6.11.2 的 RPM 许可字段 |
| Qt Qml、Quick | 全部 | 同上 | 官方页未列入;本机 `qt6-qtdeclarative` 6.11.2 的 RPM 许可字段 |
| Qt Quick Effects(`QtQuick.Effects`,`MultiEffect` 阴影) | 台阶的 QML 用;**拼说的原型不用**(软件渲染下 MultiEffect 整块内容消失,阴影改用叠加的半透明圆角矩形) | 同上 | 属 `qtdeclarative`,同一份 RPM 许可字段 |
| QmlModels、QmlMeta、QmlWorkerScript、OpenGL | Quick 的内部依赖,运行时被加载 | 同上 | 测量时确实被加载 |
| Qt Network | 仅悬浮工具栏(`QLocalSocket`) | 同上 | 官方页未列入;候选卡片和语音面板不需要 |
| Qt DBus | 仅 Linux,KDE 光标定位与设置同步 | 同上 | 属 `qtbase` |
| Qt Wayland **Client**(`libQt6WaylandClient` 与平台插件) | 仅 Linux Wayland | 同上 | 本机 `qt6-qtwayland` 6.11.2 的 RPM 许可字段;注意它不是 Wayland Compositor |
| LayerShellQt | 仅 Linux,屏幕边缘覆盖层 | LGPL-3.0-or-later、BSD-3-Clause、MIT、CC0-1.0 | 本机 `layer-shell-qt` 6.8.3 的 RPM 许可字段(KDE 项目,非 Qt 公司)。辅助进程的覆盖层薄壳(`frontends/ui/cpp/overlay.cpp`)已**动态链接** `LayerShellQtInterface`(容器里实测 6.8.4);许可字段以实际发行版的包为准,发布前重核 |
| libwayland-client | 仅 Linux,覆盖层薄壳探测合成器是否有 `zwlr_layer_shell_v1`(`wl_registry`) | MIT | 发行版 `libwayland-client` 的许可字段;动态链接 |
| PySide6、Shiboken6(Qt for Python) | 仅当沿用 Python 实现;决策 0006 选了 Rust,所以**不使用** | LGPL-3.0-only 或 GPL-2.0-only 或 GPL-3.0-only | PyPI 上 PySide6-Essentials 6.12.1 的许可表达式 |
| cxx-qt、cxx-qt-lib、cxx-qt-build(KDAB,Rust 与 Qt 的桥) | 辅助进程的实现语言选 Rust(决策 0006),Rust 代码经它们接 Qt | MIT OR Apache-2.0 | crates.io 上 cxx-qt 0.10 的许可表达式;与本仓库 Apache-2.0 兼容 |
| `qmlcachegen`、`qmltyperegistrar`、`moc` 等构建期工具(经 cxx-qt-build 调用) | 只在构建机上运行,产物是编译后的 QML 和元对象代码 | GPL-3.0 加 Qt GPL 例外 1.0(工具);其输出不受工具许可证约束的范围见例外条款 | 本机 `qt6-qtdeclarative-devel` 的 RPM 许可字段;覆盖范围要在合规审阅时确认(第 3 节) |

结论:这些模块都在 LGPL 选项之内,没有一个出现在官方的"仅 GPL 模块"名单里。

### 官方"仅 GPL"模块名单(Qt 6.12 许可证页)

Qt Canvas Painter、CoAP、Graphs、GRPC、HTTP Server、Lottie Animation、MQTT、Network Authorization、**Qml Compiler**、Quick 3D、Quick 3D Physics、**Quick Timeline**、**Virtual Keyboard**、**Wayland Compositor**。

这些模块不得进入发行包。几个容易误带的地方:

- **Qt Wayland Compositor**:PySide6 的 Linux wheel 里有 `libQt6WaylandCompositor.so.6`。辅助进程只需要 Wayland **Client**,打包时要按文件白名单取,不能整个目录拷贝。
- **Qt Qml Compiler**:本机用 `ldd` 查过,`libQt6Quick.so.6` 和 `libQt6Qml.so.6` 都不依赖 `libQt6QmlCompiler`,运行时不需要它。构建期的编译工具(`qmlcachegen` 等)属于工具,适用 GPL 加 Qt GPL 例外 1.0;例外条款的实际覆盖范围要在审阅时确认。
- **Quick Timeline**:台阶的 QML 没有用到。写新 QML 时不要 `import QtQuick.Timeline`。
- 每次升级 Qt 或换成其他分发(例如发行版自带的 Qt),要重新对一遍官方页面,名单会变。

## 2. 合规清单

每一条在发布前都要有对应的证据(文件路径、打包脚本的检查或截图)。

### 2.1 链接方式与进程边界

- [x] Qt 以动态库形式分发,不静态链接。Qt 官方明确提示静态链接可能改变"使用库的作品"的认定。证据:`frontends/ui/tests/package-check.sh` 对包内可执行文件跑 `ldd`,`libQt6Core.so` 必须是共享库依赖(RPM、DEB 各跑一遍)。
- [x] 辅助进程是独立的可执行文件,与输入法插件通过 gRPC 通信;输入法插件不链接 Qt。证据:`pinshuo-ui` 是单独的包,前端包只 Suggests 它;前端包的检查脚本核对文件清单和依赖,前端包不依赖 Qt。
- [x] 打包脚本只取白名单文件;发布前用脚本列出包内所有 `libQt6*`,与第 1 节的仅 GPL 名单比对,命中即失败。证据:`package-check.sh` 按库名把 `ldd` 里的 `libQt6*` 与仅 GPL 名单(Qt 6.12 页面,写在脚本里,名单变了要同步)比对。Linux 包不带 Qt 库,Qt 来自发行版。

### 2.2 声明与许可文本

- [ ] 随包带 LGPL-3.0 全文和它所引用的 GPL-3.0 全文。
- [~] 软件的"关于"页或随包的 `THIRD-PARTY-NOTICES` 明确写出:使用 Qt,按 LGPL v3 许可,附 Qt 的版本号与版权声明。已随包带 `THIRD-PARTY-NOTICES.md`(`frontends/ui/packaging/`),写了 Qt 与 LayerShellQt;**Rust 依赖的许可证还没有扫描,文件里如实写了不完整**,所以本项未完成。
- [ ] 随包带 Qt 内置第三方代码的声明(FreeType、HarfBuzz、libpng、PCRE2、ICU 等)。Qt 6.8 起提供 SPDX 格式的 SBOM,可以直接引用。
- [ ] LayerShellQt(BSD、MIT、CC0、LGPL-3.0-or-later)、PySide6 与 Shiboken6、Python 运行时(PSF 许可)各自的声明一并带上;若用到 `jieba`(MIT,仅台阶语音面板的纠错)也要写。
- [ ] 仓库的 `NOTICE` 在第一次随包分发 Qt 时同步更新。

### 2.3 源码与可替换性

- [ ] 提供所用 Qt 版本的源码获取方式(链接到 Qt 官方源码包,并写明确切版本),保留至少三年。若修改过 Qt,则公开修改部分。
- [ ] 用户可以用自己构建的、接口兼容的 Qt 库替换包内的 Qt 库,辅助进程仍能启动。发布前做一次替换演练并记录。
- [ ] 终端用户许可条款不得禁止对 Qt 相关部分的修改或为调试这些修改而做的逆向工程。
- [ ] 代码签名:Windows 和 macOS 的签名包替换库后签名会失效。需要确认的是"允许替换"与"签名、公证"如何同时满足(例如把 Qt 库放在可替换的独立目录并说明重签名方式)。**待审阅确认。**

### 2.4 分发渠道

- [ ] Microsoft Store、Mac App Store 等渠道的条款可能与 LGPL 冲突(Qt 官方页有同样提示)。上架前逐个确认;确认前只用自有站点或包管理器分发。
- [x] Linux 发行版包直接依赖系统的 Qt 6 时,Qt 由发行版负责分发,拼说只需声明依赖并保留上述声明。`pinshuo-ui` 的 RPM、DEB 就是这样:不带 Qt 库,只声明依赖(见 `frontends/ui/README.md`)。声明与许可文本的缺口见 2.2。

### 2.5 变更触发复审

- [ ] 引入任何新的 Qt 模块或 QML `import`。
- [ ] 升级 Qt 或 PySide6 的大版本。
- [ ] 出现闭源版本、带数字版权保护的版本,或面向消费类设备(LGPL v3 对"用户产品"另有安装信息的要求)。这几种情况下直接评估 Qt 商业许可。
- [ ] 换用其他界面库(例如 Slint)时,同样要做一份对应的许可核对。

## 3. 证据和未核实项

- 官方许可证页:`https://doc.qt.io/qt-6/licensing.html`(2026-12-07 取回,页面版本为 Qt 6.12)。
- 本机包的许可字段:`rpm -qi qt6-qtbase qt6-qtdeclarative qt6-qtwayland qt6-qtsvg layer-shell-qt`。
- PySide6 许可表达式:`https://pypi.org/pypi/PySide6-Essentials/json`。
- **没有逐个读取每个模块源码文件头**,也没有核对 PySide6 wheel 内部各 `.so` 的实际来源;以上是按官方页面和包元数据得出的结论。
- Windows 与 macOS 的 Qt 官方安装包里各模块的许可证,没有逐项核对;预期与 Linux 相同,发布前要确认。
- Rust 辅助进程(`frontends/ui/`)在 Fedora 45 的 Qt 6.11.2 上构建并运行,动态链接 `libQt6Core`、`Gui`、`Qml`(cxx-qt 的链接参数列表里是这三个,加上 Qt 自己的依赖);构建期的 QML 预编译(`qmlcachegen`)由 cxx-qt-build 调用。工具输出是否落在 Qt GPL 例外 1.0 的覆盖内,和上面其他项一样没有逐字核对。
- 发行包(2026-12-07):RPM 在 Fedora 45(Qt 6.11)、DEB 在 Debian 13 上构建,并在干净容器里启动过。**没验证**:Debian 13 的 Qt 与 layer-shell-qt 6.3.4 的许可字段(没有核对发行版包的许可元数据);包签名;2.3 的替换演练;Ubuntu 等其他发行版。
- 没有用 `cargo deny` 或同类工具扫描 `frontends/ui/Cargo.lock` 里全部 Rust 依赖的许可证,发布前要做。
