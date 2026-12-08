# 0016 Windows 前端改用 Rust,淘汰其 C++ 实现

状态:已接受(2026-12-08)。范围只有 Windows 前端(`frontends/tsf/`);仓库里其余的 C++ 没有动,评估见"范围"。

## 背景

0003 定下"Gateway 和后端用 Rust,前端用 C++"。0015 在这个前提下做了 Windows 的薄 TSF DLL 加代理进程,用 Visual Studio 和 vcpkg 的 gRPC 在 Windows 上构建(从零装 gRPC 用了 45 分钟)。

随后做了一次实验:用 Rust 完整重写这两个组件,在 Linux 上交叉编译,在 Windows 桌面上用同一套端到端测试验证。结果是可行,并且 C++ 与 Rust 的 DLL、代理可以任意互换(协议字节一致)。维护者的意见是:如果能全面淘汰 C++,就用 Rust 全面重写并替换。

## 决定

1. **Windows 前端用 Rust,删除 C++ 实现。** `frontends/tsf/` 现在是一个独立的 Cargo 工作区(和 `frontends/ui` 一样不属根工作区:这些 crate 只在 Windows 上有意义,根工作区的 `cargo build --workspace` 要在 Linux 上通过)。C++ 版留在 git 历史里。
2. **0015 的架构不变。** 两个进程、命名管道协议、同步应答、按键翻译在 DLL、候选窗在 DLL 里、注册不等于启用,都照旧。变的只是实现语言和构建方式:
   - 协议由 `ipc` crate 定义,字节与旧 `ipc.h` 一致,由 C++ 编译出的黄金字节保证。
   - 0015 第 10 条(`pinshuo_core` 在 Windows 上是静态库)不再适用:代理里的拼音状态机是 Rust 的。
   - 构建用 `cargo-xwin` 在 Linux 上交叉编译 x86_64、i686、ARM64,不再需要 Visual Studio 和 vcpkg。
3. **测试程序也是 Rust。** 端到端桌面测试、假 Gateway 都用 Rust 重写;管道级测试(原 `pipe-harness`)变成代理的集成测试,在 Linux 上跑。
4. **DLL 的纪律不变且更明确**:只依赖系统库、静态链接 C 运行库、不开线程、panic 不跨出 COM 边界(每个入口 `catch_unwind`,release 保持 `panic = "unwind"`)。

## 范围:其余的 C++ 没有动

仓库里 C/C++ 合计约 1.2 万行。下表是评估,**没有验证过**,不是决定。

| 位置 | 行数 | 为什么现在还是 C/C++ | 评估 |
| --- | --- | --- | --- |
| `frontends/common` | 约 7100 | fcitx5 和 IBus 共用的框架无关核心(拼音、语音、界面辅助进程客户端),链接 gRPC C++ | 逻辑上可以用 Rust 重写(Windows 代理里已有一份 Rust 的拼音状态机和 tonic 客户端,语音部分没有)。但它的使用者是 fcitx5 和 IBus 的 C++ 适配层,要先决定它们 |
| `frontends/fcitx5` | 约 2900 | 链接 fcitx5 的 C++ 插件 API | 没找到成熟的 Rust 插件绑定;有人用 Rust 库的做法是保留一层 C++ 插件。可行的方向是插件缩成薄壳,逻辑放进 Rust 进程,但那仍然留有 C++ |
| `frontends/ibus` | 约 1300 | 用 libibus(C/GLib) | 有几个实验性的 Rust IBus 实现(纯 Rust 走 D-Bus 的 `librush`,按 libibus 手写绑定的 `ibus-dl`),成熟度和许可证(`librush` 是 LGPL/GPL)没有评估 |
| `frontends/ui/cpp` | 约 320 | cxx-qt 桥,Qt 的 C++ 类和 Wayland | Qt 本身是 C++,桥接代码在 cxx-qt 的模型里本来就要有一点 C++;换界面框架才能去掉,不在本决策内 |
| `backends/wanxiang/csrc` | 132 | `pw_rime.c`,librime 的 C API 封装 | 已在决策 0017 里改成 Rust 直接调,`csrc/` 删除 |
| `backends/sogou/shim` | 55 | `LD_PRELOAD` 垫片,覆盖搜狗二进制里的 Qt C++ 符号 | 已在决策 0019 里改成 Rust 的 cdylib(导出重整名符号,自己读 `QString` 布局),`qtext.cpp` 删除 |

要"全面淘汰 C++",最大的问题是 fcitx5 和界面辅助进程:它们依赖的宿主(fcitx5、Qt)本身就是 C++。能做到的上限很可能是"每个宿主只留一层很薄的 C++ 壳,逻辑全在 Rust",而不是零 C++。这一条要单独决定,本决策不做。

## 后果

- Windows 上的拼音逻辑现在有两份:Windows 的 Rust 代理一份,`frontends/core`(Rust,fcitx5 和 IBus 共用,取代已删除的 C++ `frontends/common`,决策 0020)一份。它们行为要保持一致;把代理并入 core 是可选的后续,没做。(原文:C++ 的 `frontends/common` 一份,直到 `common` 也迁移。)已有的做法是代理测试从 C++ 的管道场景逐条移植(35 条断言,另加一条"先 Reset 再 CloseSession"的顺序断言)。
- 0003 里"前端是 C++"对 Windows 不再成立;其余平台仍按它。
- Rust 版相对 C++ 版的已知差异:只接受 `127.0.0.1:端口` 形式的 Gateway 地址;`frontend_id` 是 `tsf`;语音、界面卡片、定时器、`Caret` 没移植(C++ 版的 Windows 前端本来也没有语音)。
- `frontends/common` 里当初为在 Windows 上编译 C++ 代理加的移植代码(`config-files.cpp`、`ui-client.cpp` 和 `CMakeLists.txt` 里的 Windows 分支)现在没有使用者了,是死代码。**已随 `frontends/common` 一起删除(2026-12-08,决策 0020)。**
- 验证记录和没有验证的部分在 `frontends/tsf/README.md`。
