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
| `installer/` | `pinshuo-windows-<架构>-setup.exe` | NSIS 安装器脚本;`scripts/build-installer.sh` 构建,`scripts/sign.sh` 是签名钩子 |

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

`register.ps1` 是开发用的就地注册(发行用安装器见上)。注册是就地的:COM 类指向 `-Dir` 里的 `pinshuo_tsf.dll`,所以产物目录之后不能移动或删除。`register.ps1` 要管理员,卸载(`-Unregister`)除了 `HKLM` 的 COM 类和 `CTF\TIP`,也清当前用户下的 `HKCU\Software\Microsoft\CTF\TIP\{CLSID}`。注册不等于启用(`bEnabledByDefault` 为 `FALSE`):传 `TRUE` 时系统会把 DLL 装进该语言下所有正在运行的应用,这些应用不退出就一直占着 DLL 文件。用户在"设置 > 时间和语言 > 语言和区域 > 中文 > 键盘"里自己添加。

## 安装器(NSIS)

发行用安装器,不是 MSIX:包外进程加载不了包里的 DLL,包内的注册也进不了真实的 `HKLM`(决策 [0024](../../docs/decisions/0024-windows-installer-nsis-not-msix.md))。

```bash
cd frontends/tsf
scripts/build.sh                                    # 先备好 dist/x86_64/
scripts/build-installer.sh x86_64 [--ui <界面辅助进程目录>] [--version 0.1.0] [--out <目录>]
```

产物是 `pinshuo-windows-<架构>-setup.exe`。需要 `makensis`(`apt install nsis`)。CI 的 `windows` 任务在打 zip 之后构建它,一起挂到 Release。

| 命令 | 作用 |
| --- | --- |
| `setup.exe` | 图形安装(欢迎、目录、进度、完成),中文和英文两个界面语言,跟随系统 |
| `setup.exe /S` | 静默安装:不弹窗、不要求重启 |
| `setup.exe /S /D=C:\Pinshuo` | 指定安装目录(`/D=` 必须是最后一个参数,不加引号) |
| `"%ProgramFiles%\Pinshuo\uninstall.exe" /S` | 静默卸载;也能在"设置 > 应用"里卸载,`QuietUninstallString` 就是这条 |

退出码:0 成功,1 用户取消,2 系统不是 64 位,3 注册文本服务失败,4 安装目录不安全(盘符根目录、`Program Files` 本身、Windows 目录)。

安装做的事(`installer/pinshuo.nsi`):结束我们自己的 `pinshuo-proxy.exe` 和 `pinshuo-ui.exe`;复制文件到 `Program Files\Pinshuo`;用 64 位 `regsvr32` 注册 DLL(和 `register.ps1` 一样只注册、不启用);在"应用和功能"登记。升级沿用上次的安装目录。

**DLL 被占用时的升级**:TSF 会把 DLL 装进各个应用,不退出就一直占着。安装器不覆盖它,而是把旧 DLL 改名成 `pinshuo_tsf.dll.old1`(被占用的文件能改名),写入新 DLL 再注册,旧文件登记在重启时删除。输入法不需要重启就能用;已经打开的应用还在用旧 DLL,重新打开才用上新版本。卸载同理:没删掉的文件用 `RMDir /REBOOTOK` 留到重启时删。

**签名:目前不签名,发布的是未签名安装器(决定,见决策 0024)。** 什么都不用配,构建会提示"stays unsigned"并照常出包。以后要签时,`scripts/sign.sh` 是现成的钩子,读环境变量 `PINSHUO_SIGN_CMD`(在 bash 里执行,待签文件路径在 `$PINSHUO_SIGN_FILE`,必须原地签名;例子在脚本头部)。`build-installer.sh` 用它签载荷里自己的 PE 文件(DLL、代理、界面辅助进程),NSIS 的 `!finalize` 和 `!uninstfinalize` 再签卸载器和安装器。没设就只提示、不签;设 `PINSHUO_REQUIRE_SIGN=1` 则没签名就失败(发正式版用)。证书和密码不进仓库:CI 里放在密钥 `PINSHUO_SIGN_CMD`,变量 `PINSHUO_REQUIRE_SIGN`。未签名的后果:Windows 的 SmartScreen 会在运行安装器时警告"未知发布者",用户要点"更多信息 > 仍要运行",UAC 提示里发布者显示"未知"。微软的文档要求第三方输入法必须签名;win01(Windows 11 25H2,Smart App Control 关闭)上实测未签名的 DLL 能注册、能被 TSF 加载并通过端到端测试,但开了 Smart App Control 或企业代码完整性策略的机器可能拦截,这一点没有测过。

安装器的验证见下面的"安装器验证记录"。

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
- 调用期限:代理对普通调用等 700 毫秒(`main.rs` 的 `CALL_TIMEOUT`),选词单独等 2000 毫秒(`gateway.rs` 的 `SELECT_TIMEOUT`):后端在剩余拼音很长时单次选词要几百毫秒到一秒,代理放弃等待会丢掉已经上屏的文字。选词期限必须小于 DLL 等代理应答的上限(`dll/src/client.rs` 的 `REPLY_TIMEOUT_MS`,2500 毫秒)。
- 32 位和 ARM64 要设 `XWIN_ARCH=x86,x86_64,aarch64`,否则缺 SDK 库,链接失败。

## 没有验证的

- 点击候选窗选词(`pick_row` 的窗口消息路径):旧 C++ 版的桌面测试也没覆盖,没有测。
- i686 和 ARM64 只验证了能编译链接,没在对应架构上加载运行。
- 只在一个测试窗口里测了组合。没有在 Notepad、浏览器、Electron、商店应用(AppContainer)等真实应用里逐个验证;DLL 的 DACL 里有 AppContainer 项,但没有从真正的 AppContainer 进程连过。
- 管道的 DACL 是读出来核对的,没有用另一个用户或另一个完整性级别的进程实际尝试过被拒绝。
- 没有用真实 Gateway 联调,只用了假 Gateway。延迟后来用 `tools/pinshuo-latency` 量过一次(真实 Gateway,见它的 README):传输往返不到 1 毫秒,逐键延迟由最慢的拼音后端决定;决策 0002 的"延迟"一项仍未结。
- 只测了美式键盘上的标点翻译。全角/半角和中文标点(`crates/pinshuo-symbols`)也按美式布局翻译 Shift 符号(`dll/src/keys.rs` 的 `shifted_symbol_keysym`);Windows 上没有悬浮工具栏,要切换就直接改 `symbol-width`(`half`/`full`)和 `punctuation`(`english`/`chinese`)两个配置文件,代理每次按符号键读。设置打开后,没有组合时每个符号键都多一次管道往返。这条路径只有代理一侧的 Linux 测试(`proxy/tests/symbols.rs`)和 Windows 目标的编译检查,没有在真实应用里试过。
- 没有压力和长时间运行测试,没有查内存泄漏;也没测杀掉代理进程后 DLL 的恢复。DLL 里 `Core` 和组合 sink 之间有一个引用环,在 `Deactivate` 里解开,宿主不调 `Deactivate` 就退出时只会泄漏到进程结束。
- 没有语音、界面辅助进程、组合文字的下划线、非美式键盘、安装包和签名。
- 与旧 C++ 版的已知差异:只接受 `127.0.0.1:端口` 形式的 Gateway 地址(拒绝 `unix:`);`frontend_id` 是 `tsf`(旧代理发 `fcitx5`);`Caret` 和定时器没有移植;截断的 Focus 消息不再算失焦。

## 安装器验证记录

2026-12-09,在 win01(Windows 11 build 26200)上,安装器用 Debian 13 容器里的 NSIS 3.11 构建。

| 项 | 结果 |
| --- | --- |
| `setup.exe /S` 全新安装 | 退出码 0;`C:\Program Files\Pinshuo` 有 DLL、代理、`uninstall.exe`、LICENSE、NOTICE;`HKLM` 的 COM 类(`InprocServer32` 指向安装目录里的 DLL)和 `CTF\TIP` 都在;"应用和功能"有条目,`QuietUninstallString` 正确 |
| DLL 被另一个进程加载时 `setup.exe /S` 升级 | 先确认直接覆盖会被拒绝;升级退出码 0,不要求重启,旧文件成了 `pinshuo_tsf.dll.old1`,新 DLL 字节与载荷一致且已注册 |
| `uninstall.exe /S` | 退出码 0;安装目录、`HKLM` 的 COM 类和 `CTF\TIP`、卸载条目、`HKCU` 的 `CTF\TIP` 都没有了 |
| 端到端桌面测试,DLL 由安装器装在 `Program Files`(`setup.exe /S`) | 9/9 通过,连续两次;DLL 和代理都从 `C:\Program Files\Pinshuo` 加载。同一台机器上较早的几次失败见下面的"没有验证的" |
| 每次测完 | 清掉测试目录和注册,没有残留进程 |

**没有验证的**:
- **端到端桌面测试:先失败,后通过,失败的原因没查出来。**
  - 失败:当天 win01 装了三个系统更新(`KB5135566`、`KB5135565`、`KB5137282`)并重启后,头几次测试报 4 到 5 项失败。DLL 没有被加载进测试进程,代理也没有启动,`ActivateProfile` 要么返回 `E_FAIL`(`0x80004005`),要么返回成功但按键没被处理。用 `register.ps1` 原来的方式注册、DLL 放在普通目录做对照,同样失败,所以与安装器无关。
  - 已排除:配置没被识别(`ITfInputProcessorProfileMgr::EnumProfiles(0x0804)` 里有拼说的配置)、用户语言列表(只有 `en-US` 时也通过,加上中文也通过)、`HKCU` 的输入法状态(通过前后一致)、`ctfmon` 被重启(进程没变)、Defender(没有任何记录,云防护关)、CodeIntegrity、未签名(DLL 一直未签名,通过时也是)、刚注册(清掉 `HKCU` 记录并重新注册后立刻测也通过)。
  - 之后同一份 DLL、同一台机器,连续多次 9/9 通过,包括安装器装到 `Program Files` 的那份(两次)。从失败转为通过发生在我用 TSF 接口做诊断的那一段时间里(枚举配置、两次 `ActivateProfile`),没有一个操作能单独复现它。
  - 最可能是重启和更新之后一段时间内的系统暂态,没有证据。要查清需要重启 win01 重现,没有得到同意,没有做。**以后在刚更新或刚重启的机器上端到端测试失败,先重跑几次、隔一阵再跑,再怀疑代码。**
- 卸载时 DLL 仍被应用占用的情况(`RMDir /REBOOTOK`)。
- i686、ARM64 的安装器,安装到 `/D=` 指定的目录,中文安装界面的实际显示。
- 签名:不签(决定)。钩子只验证过"没设就放过"、"设了就调用"和"要求签名但没设就失败";开了 Smart App Control 的机器上未签名的 DLL 和安装器是否被拦截没有测。
