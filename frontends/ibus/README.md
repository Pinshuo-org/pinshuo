# IBus 前端

IBus 引擎进程 `ibus-engine-pinshuo`,**纯 Rust**(决策 0004、0020),经 `protocol/client/client.proto` 与 Gateway 通信。
引擎用 glib-rs 子类化 `IBusEngine`,libibus 的 C 接口手写 FFI(`src/ffi.rs`);框架无关的核心是 Rust crate `../core`(`pinshuo-frontend-core`:会话、语音状态机、拼音状态机、Gateway 客户端),和别的前端共用。
不再有 C 或 C++ 代码,不依赖 gRPC 和 protobuf 的 C++ 库。CMake 只剩安装和打包(见下),不编译任何东西。全部在 podman 容器里构建和测试。

## 布局

```
frontends/ibus/
├── Cargo.toml            包 pinshuo-ibus:库 pinshuo_ibus、二进制 ibus-engine-pinshuo、示例 ibus-harness(测试用的"应用")
├── CMakeLists.txt        只管安装和打包(LANGUAGES NONE):调 cargo 构建,install() 分三个组件,CPack 出 RPM 和 DEB
├── cmake/PinshuoPackaging.cmake   打包函数。拷贝自 ../common/cmake,去掉了核心库相关的参数(核心静态链进引擎)
├── Containerfile         测试镜像(Fedora:rust、ibus-devel、rpm-build、cmake)
├── Containerfile.debian  DEB 检查镜像(Debian 13 + rustup)
├── icons/pinshuo.svg     图标(拷贝自 ../common/icons)
├── src/
│   ├── main.rs           参数、环境、连接 Gateway、启动检查、注册两个引擎
│   ├── ffi.rs            libibus 的 FFI 声明、实测的布局数字、布局核对
│   ├── engine_base.rs    IBusEngine 的 GObject 子类化封装(虚函数槽、catch_unwind、预编辑/候选表/按钮的安全方法)
│   ├── engine.rs         PinshuoEngine:按键分流、焦点和会话、设置按钮
│   ├── host.rs           把核心 crate 的 UiHost/PinyinHost/VoiceHost 接到 IBus(预编辑、候选表、上屏、定时器、回主线程)
│   ├── keys.rs           热键名解析、修饰键掩码
│   ├── pinshuo.xml.in    组件文件模板(拼音加语音)
│   └── pinshuo-voice.xml.in  组件文件模板(只有语音)
└── tests/
    ├── run-in-container.sh   engine | unit | scenarios | package | package-deb
    ├── harness/              场景(Rust 示例程序,经真实 libibus 扮演应用)
    ├── package-check.sh      RPM 构建、内容、依赖、安装步骤
    ├── package-check-deb.sh, package-deb.sh   同上,DEB(Debian 13 容器)
```

## 两个引擎,两个组件文件

IBus 的引擎是 `ibus-daemon` 启动的独立进程,同一时间只有一个当前引擎,所以拼音和语音在同一个进程里、共用一个会话。
一个可执行文件提供两个引擎,用 `--engine pinshuo|pinshuo-voice` 选(再加 `--ibus` 表示由守护进程拉起),各有自己的组件文件,可以分开安装:

| 引擎 | 组件文件 | 行为 |
| --- | --- | --- |
| `pinshuo`(拼说) | `pinshuo.xml`(安装组件 `pinyin`) | 拼音加语音 |
| `pinshuo-voice`(拼说语音) | `pinshuo-voice.xml`(安装组件 `voice`) | 只有语音;其余按键全部放行(返回 FALSE),不影响正常输入 |

安装组件:`common`(`libexec/ibus-engine-pinshuo` 和图标)、`pinyin`、`voice`。后两个的包依赖 `common`。核心库静态链进引擎,没有单独的 `.so`。
两个组件文件的 `<exec>` 和 `<icon>` 写装好的路径(`<icon>` 是 `share/icons/hicolor/scalable/apps/pinshuo.svg`,属 `common` 组件)。

**发行包**:RPM `pinshuo-ibus-common`、`-pinyin`、`-voice`;DEB 同名。`voice` 和 `pinyin` 建议(Suggests)`pinshuo-ui`(界面辅助进程,另一个包,见 `frontends/ui/README.md`)。共享库依赖(libibus、glib 等)由 rpmbuild 或 dpkg-shlibdeps 按 ELF 算出。

```
cmake -S frontends/ibus -B build -G Ninja -DCMAKE_BUILD_TYPE=Release -DCMAKE_INSTALL_PREFIX=/usr
cmake --build build              # 调 cargo build --release --locked(产物目录 = $CARGO_TARGET_DIR,默认在构建目录里)
cmake --install build --component common|pinyin|voice
(cd build && cpack -G RPM)       # 包没有签名,发行前要签
(cd build && cpack -G DEB)       # 配置时要给 -DPINSHUO_PACKAGE_MAINTAINER="名字 <邮箱>",没给 cpack 失败
```

宿主要有 cargo(rustc 1.92 以上,glib-rs 0.22 的要求)和 libibus、glib 的开发包。检查:

```
bash frontends/ibus/tests/run-in-container.sh package        # RPM(Fedora 容器)
bash frontends/ibus/tests/run-in-container.sh package-deb    # DEB(Debian 13 容器)
```

两者都按"只装语音、加装拼音、卸掉拼音、卸光、只装拼音"安装:每一步起真实 `ibus-daemon`,让它按装好的组件文件拉起装好的引擎进程,跑场景;并核对每个包装了什么、依赖什么(引擎不依赖 gRPC、protobuf、libstdc++)。

## 语音在 IBus 上不是全局的

这是 IBus 的限制,不是实现的缺口(决策 0004 第 5 条,有运行验证):守护进程只把键发给当前输入上下文的当前引擎,引擎不能注册自己的全局热键。
所以语音只在拼说或拼说语音是当前引擎时可用,换成别的 IBus 输入法,语音就没有入口。需要全局语音的用户用 fcitx5。

另一个观察,有源码依据:`SetEngine`(给单个输入上下文设引擎)在 `use-global-engine` 开启时被守护进程拒绝(`bus/inputcontext.c` 的 `_ic_set_engine`),
而全局引擎是默认模式,所以测试用 `SetGlobalEngine`。关掉全局引擎的用户走每个上下文各自的引擎,这条路径没有测试。

## 行为

- 热键:默认右 Alt,`PINSHUO_VOICE_KEY` 或配置文件 `~/.config/pinshuo/voice-key`(设置面板"快捷键"页写它)覆盖,环境变量优先(IBus 的键名,如 `Shift_R`),引擎启动时读一次,之后每次按键最多隔一秒再看一眼,所以设置面板里改了键不用重启(环境变量要重启引擎才变);按下 `SpeechPress`,松开 `SpeechRelease`,结果经 `SessionEvents` 上屏。点按不闪(150 ms)、出错有短提示、Esc 取消,与 fcitx5 一致(同一个核心 crate 的 `VoiceController`)。
- 拼音:字母开始组合,空格和数字 1 到 5 选词,其余有虚拟键的键交给 Gateway;候选表只放 Gateway 给的一页。带 Shift、Ctrl、Alt、Super 的键交还应用。拼音组合中语音键交还应用。
- 双击语音键:不录音,重新打开上一次的选择卡(决策 0030,逻辑在共用的前端核心里)。
- 多引擎选择卡:卡片打开时键盘归语音(数字、方向、Tab、Enter),修饰键交还应用,其余键按下时处理、抬起时吞掉。IBus 的选择卡没有候选表,鼠标点选只在辅助进程画着选择卡时有效。
- 会话:一个引擎实例一个会话;失焦、停用时拼音先 `PinyinReset` 再放手,语音停掉事件流并放手,最后一个放手的 `CloseSession`。
- 线程:`PinyinKey` 是同步调用,在 GLib 主线程上阻塞,带 700 ms 的期限(语音的 `SpeechPress/Release` 1.5 s);`SessionEvents` 流在核心的 tokio 线程上收事件,经 `glib::idle_add_once` 回主线程处理。主线程阻塞时事件排队,返回后处理,不丢也不死锁(场景 `pinyin-during-voice-stream` 验证)。
- 地址:`PINSHUO_GATEWAY_ADDR` 只接受 `unix:/绝对路径` 和 `127.0.0.1:端口`,缺失或无效时引擎不启动。守护进程启动引擎时把自己的环境传给它,所以要在启动 `ibus-daemon` 的环境里设这个变量。
- 界面辅助进程:语音面板在辅助进程能覆盖显示时画在它里面,否则画在预编辑里。引擎进程由 `ibus-daemon` 拉起,继承守护进程的环境,拉起辅助进程需要守护进程环境里有图形会话变量(`WAYLAND_DISPLAY`、`DISPLAY`),没有时退回预编辑。
- 设置:引擎在 IBus 的属性面板里注册一个"设置…"按钮,点它打开设置面板(拼音引擎打开拼音页,语音引擎打开语音页)。
- 日志:走 glib 的 `g_message`/`g_warning`,域 `pinshuo`;只写方法名、错误码和状态,不写识别文字和拼音。

## FFI 的三层保护

IBus 没有 Rust 绑定,`src/ffi.rs` 里的结构体布局和函数声明是手写的。引擎子类化 `IBusEngine` 时,`IBusEngineClass` 的虚函数槽位置错一格,守护进程调用的就是另一个函数。所以有三层:

1. **运行时核对**:`ffi::verify_layout()` 在引擎启动时用 `g_type_query` 取运行中的 libibus 里 `IBusObject`、`IBusService`、`IBusEngine` 的实例大小和类大小,和 Rust 结构体的 `size_of` 比;不一致就**拒绝启动**(退出码 1,日志写明哪个类型、两个数字),而不是带着错位的虚函数表去运行。它挡的是 ibus 升级后结构变大或变小。
2. **布局单元测试**(`cargo test --lib`,12 个):用 `offset_of!` 核对每个字段和每个虚函数槽的偏移、每个结构体的大小、位掩码和键值常量,数字来自下面"实测数字"。它挡的是同大小的重排(槽位调换),运行时核对看不出这种。另有两个测试对着真的 libibus 跑:核对 `g_type_query`,和键名解析(`ibus_keyval_from_name`)。
3. **真实 ibus-daemon 的端到端测试**:每个 FFI 函数(预编辑、候选表、上屏、属性、按键、焦点)都在场景里被真实的守护进程调用到。

函数原型(参数个数和类型)没有运行时手段核对,靠对照头文件、单元测试里的真调用和端到端测试。

### 实测数字,以及升级 ibus 后重新量

数字来自 ibus 1.5.35(Fedora 45,x86_64)里一个临时的 C 程序,对 `<ibus.h>` 取 `sizeof` 和 `offsetof`。这个程序不入库(仓库里不留 C 文件)。

| 类型 | sizeof |
| --- | --- |
| `IBusObject` | 40 |
| `IBusObjectClass` | 200 |
| `IBusService` | 48 |
| `IBusServiceClass` | 264 |
| `IBusEngine` | 88 |
| `IBusEngineClass` | 456 |
| `IBusRectangle` | 16 |

关键偏移:`IBusObject.flags` 24、`priv` 32;`IBusService.priv` 40;`IBusEngine.priv` 48、`enabled` 56、`has_focus` 60、`cursor_area` 64、`client_capabilities` 80;
`IBusObjectClass.destroy` 136、`pdummy` 144;`IBusServiceClass` 200、208、216、224、232;`IBusEngineClass` 的虚函数槽:
`process_key_event` 264、`focus_in` 272、`focus_out` 280、`reset` 288、`enable` 296、`disable` 304、`set_cursor_location` 312、`set_capabilities` 320、`page_up` 328、`page_down` 336、`cursor_up` 344、`cursor_down` 352、`property_activate` 360、`property_show` 368、`property_hide` 376、`candidate_clicked` 384、`set_surrounding_text` 392、`process_hand_writing_event` 400、`cancel_hand_writing` 408、`set_content_type` 416、`focus_in_id` 424、`focus_out_id` 432、`pdummy` 440。
常量:`SHIFT` 1、`LOCK` 2、`CONTROL` 4、`MOD1` 8、`SUPER` 67108864、`HYPER` 134217728、`META` 268435456、`RELEASE` 1073741824;`CAP_PREEDIT` 1、`CAP_LOOKUP` 4、`CAP_FOCUS` 8;`VoidSymbol` 16777215。

**升级 ibus 后重新量**(`ibus-devel` 版本变了,或 `verify_layout` 让引擎拒绝启动时):

1. 在装了新版 `ibus-devel` 的容器里写一个临时 C 文件(放在仓库外),`#include <ibus.h>`,对上表每个类型 `printf("%zu", sizeof(T))`,对每个字段和槽 `printf("%zu", offsetof(T, field))`,再打印上面的常量宏。
   编译:`gcc measure.c $(pkg-config --cflags --libs ibus-1.0) -o measure`。
2. 和 `src/ffi.rs` 里的 `mod measured` 以及 `mod tests` 里的偏移断言逐项对。有变化就先看新版头文件改了什么(新增的槽通常在 `pdummy` 前面,会推后后面的偏移),改 `ffi.rs` 的结构体定义、`measured` 常量和测试数字,三处一起改。
3. `bash frontends/ibus/tests/run-in-container.sh`:12 个单元测试和 17 个场景要全过。
4. 新版里 `IBusEngineClass` 的槽的签名变了(参数个数或类型)时,单元测试看不出,要靠场景;改完确认每个槽对应的场景仍然在跑。

## 测试

```
bash frontends/ibus/tests/run-in-container.sh            # 单元测试加全部场景(默认)
bash frontends/ibus/tests/run-in-container.sh unit       # 只跑单元测试
bash frontends/ibus/tests/run-in-container.sh scenarios  # 只跑场景(验证"故意改坏"时,让场景层单独暴露问题)
```

容器里先联网构建(crate 缓存在卷里,源码以只读挂入),再在 `--network=none` 里跑场景:gRPC 只走 unix socket。环境变量 `PINSHUO_TEST_PREFIX`(默认 `pinshuo-ibus`)是镜像、容器和缓存卷的名字前缀,同时有别的会话在跑时换一个。

每个场景起一个临时的 `ibus-daemon`(`dbus-run-session` 提供会话总线)和一个假 Gateway,引擎进程由守护进程按组件文件启动;不碰宿主的桌面会话。
`tests/harness`(cargo 示例程序 `ibus-harness`)扮演应用:经真实 libibus 创建输入上下文、设全局引擎、发按键,记录引擎发回的上屏、预编辑和候选表信号,断言它们和 Gateway 收到的请求。
假 Gateway 和假界面辅助进程是进程内的 Rust 实现,与核心 crate 的测试共用同一份(`#[path]` 引入 `frontends/core/tests/common/`)。

17 个场景:`voice-hold-release`、`voice-pass-through`(对其余按键放行、不碰 Gateway,带"引擎确实在线"的对照)、`voice-tap`、`voice-cancel`、`pinyin-compose`、`pinyin-blocks-voice`、`focus-out`(`PinyinReset` 先于 `CloseSession`)、`shared-session`(先语音后拼音只 `OpenSession` 一次)、`pinyin-during-voice-stream`(同步 `PinyinKey` 慢答 300 ms,同时事件流上不停有事件)、`voice-ui-panel`、`voice-choice-keys`、`voice-choice-esc`、`voice-choice-ui`、`toolbar-engine`、`toolbar-voice-engine`、`toolbar-disable`、`toolbar-unsupported`(设置按钮和工具栏状态)。

退出码:全部通过 0,有失败 1(跑完全部场景再返回);容器或构建失败返回对应的非零码。

没有验证的:真实应用里连续输入、与 IBus 切换键和面板的交互、Wayland 下的焦点、关闭全局引擎的模式。
