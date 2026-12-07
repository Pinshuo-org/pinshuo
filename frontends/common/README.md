# 前端核心(框架无关)

fcitx5 和 IBus 两个前端共用的代码(决策 0004)。不引用任何输入法框架;框架相关的事由适配层经接口注入。
不是独立工程:两个前端的 `CMakeLists.txt` 用 `add_subdirectory(../common common)` 引入,定义共享库 `pinshuo_core` 和测试辅助库 `pinshuo_test_support`。

| 文件 | 作用 |
| --- | --- |
| `src/gateway-address.*` | `PINSHUO_GATEWAY_ADDR` 的解析,只接受 `unix:/绝对路径` 和 `127.0.0.1:端口` |
| `src/gateway-connection.*` | 前端到 Gateway 的唯一连接 |
| `src/pinyin-client.*` | 同步 gRPC 调用(带截止时间),日志只写方法名和错误码 |
| `src/gateway-session.*` | 一个输入上下文的会话、使用权计数(`SessionLease`)、拼音与语音互相可见的标志、按输入上下文共享的 `SessionTable` |
| `src/voice-controller.*` | 语音状态机;框架相关的事经 `VoiceHost` 注入 |
| `src/pinyin-controller.*` | 拼音按键分流和组合状态;框架相关的事经 `PinyinHost` 注入;`mapKeySym` 是键符号到虚拟键码的映射 |
| `src/ui-client.*` | 界面辅助进程(`pinshuo-ui`)的客户端:找到或拉起、开 `UiService.Session` 流、握手、发 `Scene`、交回 `SceneResult` 和取消请求(契约 `protocol/ui/ui.proto`) |
| `src/card-view.*`、`src/pinyin-view.h`、`src/ui-host.h` | 候选卡片画在哪(与 `voice-view` 并列):辅助进程能覆盖、能跟随光标、前端有全局光标坐标(今天只有 X11)才发卡片,`SHOWN` 之后才收起系统候选窗;累计行、位置、一轮输入的结束规则见决策 0004。`UiHost` 是语音和拼音适配层共用的定时器、回主线程、日志 |
| `src/voice-view.*` | 语音面板画在哪:辅助进程确认 `SHOWN`(且能覆盖)才收起预编辑;200 毫秒无结果、`FAILED`、断流立刻回到预编辑 |
| `cmake/PinshuoPackaging.cmake` | RPM 打包:每个前端按组件拆成 `common`、`pinyin`、`voice` 三个包 |
| `tests/fake-gateway.*` | 假 Gateway:真 gRPC 服务,FIFO 脚本应答,记录每次请求 |
| `tests/fake-helper.*`、`tests/fake-helper-main.cpp` | 假界面辅助进程:真 gRPC 的 `UiService` 服务端,Hello 版本和 overlay 能力、对 Scene 的回应(SHOWN、FAILED、不回)可调,可主动推取消、断流;可执行文件版本用来测"前端拉起辅助进程" |
| `tests/voice-core-harness.cpp` | 语音核心和候选卡片的 35 个场景(11 个语音状态机、14 个界面辅助进程里的语音面板、10 个候选卡片),不链接任何输入法框架 |

## 界面辅助进程

语音面板优先画在辅助进程里,不占应用的预编辑;辅助进程不可用时画在预编辑里(`VoiceController` 的第三个参数,为空即纯预编辑)。
环境变量:`PINSHUO_UI=off` 关闭;`PINSHUO_UI_SOCKET`(默认 `$XDG_RUNTIME_DIR/pinshuo-ui.sock`);`PINSHUO_UI_BIN`(默认 `pinshuo-ui`,设为空表示只连已有的不拉起);
`PINSHUO_UI_PREVIEW=1`(辅助进程不能覆盖时仍发 Scene 看效果,系统界面照旧)。辅助进程没有覆盖层能力(`overlay=false`)时默认不用它。
`client.proto` 和 `ui.proto` 都以 `protocol/` 为包含根生成,头文件按 `client/client.grpc.pb.h`、`ui/ui.grpc.pb.h` 引用(`ui.proto` 导入 `client/client.proto`,描述符池按这个路径认)。

`pinshuo_core` 是共享库而不是静态库:生成的 `client.proto` 和 `ui.proto` 在加载时注册到 protobuf 的全局描述符池,一个进程里只能有一份。fcitx5 的两个插件也靠它在进程内唯一来共享会话表。

测试入口在各前端的脚本里:`bash frontends/fcitx5/tests/run-in-container.sh core` 跑语音核心的场景。
