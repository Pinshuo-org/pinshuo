# Windows 前端(Rust)

拼音输入法在 Windows 上的前端:一个薄 TSF DLL 加一个代理进程。架构见决策 [0015](../../docs/decisions/0015-windows-tsf-thin-dll-and-proxy.md),实现语言改为 Rust 见 [0016](../../docs/decisions/0016-windows-frontend-in-rust.md)。这里没有 C++;原来的 C++ 实现(约 2800 行加 CMake 和 vcpkg 构建)已删除,留在 git 历史里。

第一版只含拼音,语音不在这里。候选卡片、悬浮工具栏和托盘由界面辅助进程 `pinshuo-ui.exe`(`frontends/ui`,Rust + Qt Quick)画,代理经命名管道上的 gRPC(`UiService.Session`)与它通信,协议和 Linux 上相同;辅助进程不可用时回到 GDI 候选窗(见下面的“界面辅助进程”)。

## 布局

独立的 Cargo 工作区(和 `frontends/ui` 一样不属根工作区:这些 crate 只在 Windows 上有意义,根工作区的 `cargo build --workspace` 要在 Linux 上通过)。

| 目录 | 产物 | 内容 |
| --- | --- | --- |
| `ipc/` | 库 | DLL 与代理之间的线协议。帧是 u32 小端长度加载荷,载荷是 u8 类型加字段;字节与旧 C++ `ipc.h` 一致,由 C++ 编译出的黄金字节测过 |
| `proxy/` | `pinshuo-proxy.exe` | 拼音状态机、Gateway 客户端(tonic)、命名管道服务端。逻辑与传输分开:逻辑在 Linux 上用 TCP 回环测,Windows 上才用命名管道 |
| `dll/` | `pinshuo_tsf.dll` | TSF 文本服务:按键、编辑会话、组合、GDI 候选窗、代理客户端、注册。只依赖系统库,不带 gRPC |
| `desktop-test/` | `desktop-test.exe`、`fake-gateway.exe` | 端到端测试:假 Gateway 加一个真实窗口里的真 TSF |
| `scripts/` | | `build.sh`(Linux 上交叉构建)、`register.ps1`(注册和卸载)、`desktop-test.ps1`(端到端测试,`-Ui` 带上辅助进程) |

DLL 只依赖系统库、静态链接 C 运行库、不开线程。panic 不能穿出 COM 边界和窗口过程:每个入口都包了 `catch_unwind`,所以 release profile 必须保持 `panic = "unwind"`(在工作区根的 `Cargo.toml`)。

## 构建

在 Linux 上交叉编译,需要 `cargo-xwin` 和 Windows 目标(`rustup target add x86_64-pc-windows-msvc` 等),不需要 Windows、Visual Studio、vcpkg。

```bash
cd frontends/tsf
cargo test --workspace            # Linux 上的逻辑和管道级测试
scripts/build.sh                  # x86_64,产物在 dist/x86_64/
scripts/build.sh i686 aarch64     # 其他架构
```

32 位和 ARM64 要多下 SDK 库,脚本里已经设了 `XWIN_ARCH`。`dist/` 已被忽略。

## 界面辅助进程

和 Linux 的 fcitx5、IBus 前端一样,代理复用 `frontends/core` 的 `UiClient`、`CardView`、`StatusWatcher`:

- **候选卡片**:代理在 `conn.rs` 里把拼音状态交给 `CardView`,DLL 用 `ToProxy::Caret` 把光标矩形(`GetTextExt`,换算成屏幕物理像素)告诉代理,辅助进程再换算成 Qt 逻辑坐标并摆在光标旁边。辅助进程确认显示后(`SceneResult` SHOWN),代理在 `RenderState.card` 里告诉 DLL 让位:DLL 隐藏 GDI 候选窗,并改用“虚拟组合”——不再保持 TSF 组合(Win32 的 EDIT 会终止空组合),只记着当前输入上下文轮询推送,上屏在选区处插入。辅助进程没连上、超时或掉线,DLL 回到真实的 TSF 组合和 GDI 候选窗。
- **悬浮工具栏**:输入框获得焦点(或在已有焦点的输入框里激活拼说)时 DLL 发 `Focus`,代理让辅助进程显示工具栏,失焦收起。
- **托盘**:代理起来就用 `StatusWatcher` 读 Gateway 的 `WatchStatus` 交给辅助进程(`PINSHUO_UI_TRAY=off` 关)。
- **拉起**:代理在第一次获得焦点时连管道,连不上就拉起 `pinshuo-ui.exe`(先找代理所在目录,再找 `PATH`;`PINSHUO_UI_BIN` 可改,设成空不拉起;`PINSHUO_UI=off` 整个关掉;`PINSHUO_UI_SOCKET` 改管道名,默认 `\\.\pipe\pinshuo-ui-<用户名>`)。Qt 冷启动要几秒,辅助进程连上时第一次组合已经开始,代理每 400 毫秒看一次(最多 16 秒),连上就把正在进行的组合画成卡片。
- **打包**:`frontends/ui/scripts/package-windows.ps1` 在 Windows 上构建辅助进程并用 `windeployqt` 收好 Qt 库,把产物目录放到代理旁边即可。

端到端测试加 `-Ui <产物目录>` 就测这一整套(见下)。

## 测试

Linux(`cargo test --workspace`):

| 范围 | 测试数 |
| --- | --- |
| `ipc`:黄金字节、垃圾输入、帧长度限制、非法 UTF-8 | 5 |
| `dll` 的纯函数:虚拟键到 keysym、UTF-8 到 UTF-16 偏移 | 8 |
| `proxy`:3 单元、14 行为(协议错误、效果顺序、`UNKNOWN_SESSION`、`composition_lost`、清理、超时,以及 5 个拼音事件流推送:候选更新、组合丢弃、组合结束后忽略、老 Gateway、断开时放手订阅)、3 二进制、7 个管道场景 | 27 |
| `desktop-test`:假 Gateway 的应答脚本、能力、写地址文件 | 4 |

7 个管道场景逐条移植自旧 C++ 的 `pipe-harness`(`compose`、`modifiers-and-release`、`focus-out`、`pick-row`、`disconnect-cleans-up`、`two-connections`、`gateway-failure`,35 条断言,另加一条"先 Reset 再 CloseSession"的顺序断言)。

Windows(交叉编译出 exe,在真实 Windows 上跑):

- **代理的管道测试**,`proxy/tests/winpipe.rs`(`cfg(windows)`),13 个。管道名唯一,不碰真实管道。用 `cargo xwin test --no-run --target x86_64-pc-windows-msvc -p pinshuo-tsf-proxy` 编出测试 exe。覆盖:Hello 往返与完整按键往返;同名第二个监听器被拒(`FILE_FLAG_FIRST_PIPE_INSTANCE`);名字被别的管道先占时监听被拒;DACL 只有当前用户和 AppContainer,没有 Everyone、匿名、已验证用户或 Users;低完整性标签;经 `\\主机名\pipe\…` 的回环访问被拒;坏帧、版本不对、方向不对、半截帧只断那一条连接;断开后先 Reset 再 CloseSession 且监听器继续工作;两条并发连接互不串扰;用与 DLL 相同的 `SECURITY_IDENTIFICATION` 打开仍能通信;停服后管道名释放;单实例互斥量(这一个默认 `#[ignore]`,因为互斥量名写死在源码里,会占真实的互斥量,要加 `--include-ignored` 才跑)。
- **端到端桌面测试**,`scripts/desktop-test.ps1`:真 TSF、真 DLL、DLL 自己拉起的真代理、假 Gateway。9 条断言:窗口在前台、`ActivateProfile` 成功、组合期间缓冲区为空(预编辑是 TSF 组合)、候选窗可见、数字 1 上屏"你好"、候选窗收起、无组合时空格交还应用、测试撤销自己的启用。它只对测试进程激活拼说(`TF_IPPMF_FORPROCESS`),不改用户的默认输入法。必须在交互式桌面会话里跑,窗口会在桌面上出现几秒钟并敲键,期间不要碰键盘。带 45 秒看门狗:超时就截屏、记下最后一步并以 99 退出,不会把窗口永远留在桌面上。

加 `-Ui` 后(`desktop-test.ps1 -Dir … -Out … -Ui <package-windows.ps1 的产物目录>`)再多这些断言:代理自己拉起的辅助进程出现了候选卡片(置顶、点击穿透、不激活)、GDI 候选窗让位、悬浮工具栏出现、卡片摆在光标所在输入框附近、数字 1 上屏、空格交还应用、结束后卡片消失。卡片最多等 12 秒(辅助进程冷启动)。

注册是就地的:COM 类指向 `-Dir` 里的 `pinshuo_tsf.dll`,所以产物目录之后不能移动或删除。`register.ps1` 要管理员,卸载(`-Unregister`)除了 `HKLM` 的 COM 类和 `CTF\TIP`,也清当前用户下的 `HKCU\Software\Microsoft\CTF\TIP\{CLSID}`。注册不等于启用(`bEnabledByDefault` 为 `FALSE`):传 `TRUE` 时系统会把 DLL 装进该语言下所有正在运行的应用,这些应用不退出就一直占着 DLL 文件。用户在"设置 > 时间和语言 > 语言和区域 > 中文 > 键盘"里自己添加。

## 验证记录

2026-12-08,在 win01(一台 Windows 桌面)上。

| 项 | 结果 |
| --- | --- |
| 管道测试 `winpipe-tests.exe`(13 个,含被忽略的互斥量那个) | 全部通过。输出里管道的 DACL 是 `D:(A;;FA;;;<当前用户 SID>)(A;;0x12019f;;;AC)`,标签是 `S:AI(ML;;NW;;;LW)`。回环访问那条打印了"confirmed":对照用的管道能连,经 UNC 路径访问代理管道得到 Win32 错误 5 |
| 端到端桌面测试,全 Rust(Rust DLL、Rust 代理、Rust 假 Gateway、Rust `desktop-test`) | 9/9 通过 |
| 换着用:Rust DLL 配 C++ 代理 | 9/9 通过 |
| 换着用:C++ DLL 配 Rust 代理 | 9/9 通过 |
| 每次测完 | 卸载后 `HKLM` 的 CLSID 与 `CTF\TIP`、`HKCU` 的 `CTF\TIP` 都不存在,没有残留的测试进程 |

后两行是替换前用 C++ 版做的互换验证,证明线协议兼容;C++ 版现在已经删除,这两行不能再复现。断言能失败:只有一个什么都不做的最小 Rust DLL 时,同一个桌面测试报 4 项失败。管道测试的作者做了几处故意破坏(把 AppContainer 项换成 Everyone、降低用户权限、Hello 版本不符时不关连接、未知消息类型时不关连接),每处都让对应测试失败(在 Wine 里做的)。

交叉编译:x86_64、i686、ARM64 的 DLL、代理和测试程序都能编译链接。

## 大小和代码量

| | 旧 C++ | Rust |
| --- | --- | --- |
| DLL(x86_64) | 188 KB | 325 KB(i686 265 KB,ARM64 308 KB) |
| 代理(x86_64) | 14.7 MB(静态链接 gRPC) | 1.5 MB(i686 1.2 MB,ARM64 1.4 MB) |
| 源码(含内嵌测试) | 约 2800 行(含 CMake 和脚本;另有 `frontends/common` 里拼音用到的约 1066 行;该目录已在决策 0020 里被 Rust 的 `frontends/core` 取代并删除) | 约 4160 行(`ipc`、`dll`、`proxy`、`desktop-test` 的 `src`),另有 `tests/` 下约 1570 行 |

口径不完全一样:Rust 的行数包含了内嵌的单元测试,也包含了 C++ 版没有的 Windows 管道安全测试;C++ 的 `common` 是和 fcitx5、IBus 共用的。DLL 比 C++ 大,因为带了标准库的一部分;代理小很多,因为不用静态链接 vcpkg 构建的 gRPC。

## 遇到的 Rust 特有的问题

- `#[implement]` 要求对象 `Send + Sync`,而单元线程(STA)的 COM 对象自然用 `Rc`/`RefCell`。用了一个 `Sta<T>` 包装(`dll/src/service.rs`),它成立的前提是注册表里 `ThreadingModel=Apartment`、对象不被封送到别的线程。这是 DLL 里唯一手写的 `unsafe impl Send/Sync`。
- `[profile.release]` 写在非根 crate 里会被 cargo 忽略(只给警告),必须放在工作区根。
- `windows` crate 0.101:`BOOL` 在 `windows::core`,部分方法要开 feature 才有;32 位上 `SetWindowLongPtrW` 的参数是 `i32` 而不是 `isize`(用 `as _`)。
- 代理里:`tokio::time::timeout` 必须在运行时内创建;edition 2021 的闭包只捕获用到的字段,会绕过包装类型上的 `unsafe impl Send`;`HANDLE` 不是 `Send`。
- 32 位和 ARM64 要设 `XWIN_ARCH=x86,x86_64,aarch64`,否则缺 SDK 库,链接失败。

## 没有验证的

- 点击候选窗选词(`pick_row` 的窗口消息路径):旧 C++ 版的桌面测试也没覆盖,没有测。
- i686 和 ARM64 只验证了能编译链接,没在对应架构上加载运行。
- 只在一个测试窗口里测了组合。没有在 Notepad、浏览器、Electron、商店应用(AppContainer)等真实应用里逐个验证;DLL 的 DACL 里有 AppContainer 项,但没有从真正的 AppContainer 进程连过。
- 管道的 DACL 是读出来核对的,没有用另一个用户或另一个完整性级别的进程实际尝试过被拒绝。
- 没有用真实 Gateway 联调,只用了假 Gateway;延迟没有量(决策 0002 的"延迟"一项仍未结)。
- 只测了美式键盘上的标点翻译。全角/半角和中文标点(`crates/pinshuo-symbols`)也按美式布局翻译 Shift 符号(`dll/src/keys.rs` 的 `shifted_symbol_keysym`);Windows 上没有悬浮工具栏,要切换就直接改 `symbol-width`(`half`/`full`)和 `punctuation`(`english`/`chinese`)两个配置文件,代理每次按符号键读。设置打开后,没有组合时每个符号键都多一次管道往返。这条路径只有代理一侧的 Linux 测试(`proxy/tests/symbols.rs`)和 Windows 目标的编译检查,没有在真实应用里试过。
- 没有压力和长时间运行测试,没有查内存泄漏;也没测杀掉代理进程后 DLL 的恢复。DLL 里 `Core` 和组合 sink 之间有一个引用环,在 `Deactivate` 里解开,宿主不调 `Deactivate` 就退出时只会泄漏到进程结束。
- 没有语音、界面辅助进程、组合文字的下划线、非美式键盘、安装包和签名。
- 与旧 C++ 版的已知差异:只接受 `127.0.0.1:端口` 形式的 Gateway 地址(拒绝 `unix:`);`frontend_id` 是 `tsf`(旧代理发 `fcitx5`);`Caret` 和定时器没有移植;截断的 Focus 消息不再算失焦。
