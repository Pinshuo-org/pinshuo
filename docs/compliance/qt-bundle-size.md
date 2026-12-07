# Qt Quick 辅助进程的发行包体积测量

状态:草案(2026-12-07)。只实测了 Linux x86_64;Windows 与 macOS 没有实测,只有 PyPI wheel 大小作参照。

## 测量对象

一张最小的 QML 卡片,等价于台阶候选卡片的依赖:`import QtQuick`、`import QtQuick.Effects`(`MultiEffect` 阴影),无边框、置顶、不抢焦点的透明窗口。用 PySide6-Essentials 6.12.1 运行,记录进程真正加载的文件。

不含:Python 解释器、PySide6 的 Python 绑定(`QtCore.abi3.so` 等,约 10.7 MB)、`QtQuick.Controls`。如果辅助进程改用 C++ 或 Rust(例如 cxx-qt),这些本来就不存在。

## 方法(可重复)

1. 在临时目录建 venv,`pip install PySide6-Essentials==6.12.1`。
2. 用 `QT_QPA_PLATFORM=offscreen`、`QT_QUICK_BACKEND=software` 运行 QML,退出前读 `/proc/self/maps`,取其中位于 `site-packages/PySide6` 下的文件。
3. 去掉 Python 绑定,把剩下的 Qt 文件按相同相对路径拷到新目录(包 A:再加上 Wayland 客户端库和平台插件;包 B:只含实际加载的文件)。
4. 量原始大小,再分别压成 `tar.xz -9e` 和 `zip -9`。

## 结果(Linux x86_64,PySide6 6.12.1 自带的 Qt)

| 包 | 文件数 | 原始大小 | tar.xz | zip |
| --- | --- | --- | --- | --- |
| A:实际加载的文件加 Wayland 客户端库和平台插件 | 42 | 79 MB | 20.2 MB | 30.3 MB |
| B:仅实际加载的文件(离屏平台,无 Wayland 库) | 17 | 77 MB | 19.8 MB | 未测 |

包 A 中最大的文件:

| 文件 | 大小 |
| --- | --- |
| `libicudata.so.73` | 30.6 MB |
| `libQt6Gui.so.6` | 11.3 MB |
| `libQt6Quick.so.6` | 8.0 MB |
| `libQt6Core.so.6` | 7.4 MB |
| `libQt6Qml.so.6` | 6.5 MB |
| `libicui18n.so.73` | 4.3 MB |
| `libicuuc.so.73` | 2.5 MB |
| `libQt6Network.so.6` | 2.1 MB |

要点:

- **ICU 占了将近一半。** 三个 ICU 库合计约 37 MB,是包 A 原始大小的 47%。这个 Qt 构建链接了 ICU,即使界面只显示文字也会带上。自己编译 Qt 时关闭 ICU(`-no-icu`)可以去掉这部分,代价是排序、大小写、区域规则等回退到 Qt 自带实现;是否影响中文显示没有验证。
- **Qt 本体(不含 ICU)约 42 MB 原始大小。** Gui、Quick、Core、Qml 四个库约 33 MB。
- **没有被剥离的惊喜。** 本次包里的库是官方 wheel 原样,没有做额外的 strip 或链接时裁剪。

## 参照:未裁剪的完整 wheel

PyPI 上 PySide6-Essentials 6.12.1 的 wheel 大小(这是 Qt 的 Essentials 全套,不是裁剪后的包):

| 平台 | wheel 大小 |
| --- | --- |
| Windows x86_64 | 78.1 MB |
| Windows ARM64 | 59.1 MB |
| macOS universal2 | 110.8 MB |
| Linux x86_64 | 80.7 MB |
| Linux aarch64 | 80.1 MB |

wheel 本身是压缩文件。同一个 Linux wheel 在本机展开后,整个 `PySide6` 目录约 245 MB。

## 对发行包的判断

- **Linux x86_64,自带 Qt、按白名单裁剪:** 原始约 80 MB,压缩后约 20 MB(`tar.xz`)到 30 MB(`zip`)。
- **Linux 走发行版包管理器:** 依赖系统的 Qt 6 和 `layer-shell-qt`,拼说自己只带 QML 和启动器,体积可以忽略。
- **Windows、macOS:** 没有实测。按 wheel 大小参照,不裁剪的 Essentials 全套为 78 MB(Windows)和 111 MB(macOS)压缩后大小。做同样的白名单裁剪,预期可以降到与 Linux 同一个量级(压缩后 20 到 40 MB 之间),但这是推断,需要在这两个平台上实测。
- 如果沿用 Python 实现,还要加上 Python 运行时(本机 `libpython3.15` 为 7.1 MB,另有标准库)和 PySide6 绑定(约 12 MB)。
- 如果自己编译精简版 Qt(关闭 ICU、只留 Core、Gui、Qml、Quick、QuickEffects 与平台插件),体积下限没有测过。

## 没有做的事

- 没有在 Windows 和 macOS 上用部署工具(`windeployqt`、`macdeployqt`)打包,也没有量启动时间和内存。
- 没有测量 Wayland 实际运行时的库集合(这台机器的测量用了离屏平台),包 A 的 Wayland 部分是按文件名手工补入的。
- 没有测量自编译精简版 Qt 的体积。
- 没有测量 Slint 等替代方案。
