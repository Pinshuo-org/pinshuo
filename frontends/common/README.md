# 前端核心(框架无关)

fcitx5 和 IBus 两个前端共用的代码(决策 0004)。不引用任何输入法框架;框架相关的事由适配层经接口注入。
不是独立工程:两个前端的 `CMakeLists.txt` 用 `add_subdirectory(../common common)` 引入,定义共享库 `pinshuo_core` 和测试辅助库 `pinshuo_test_support`。

| 文件 | 作用 |
| --- | --- |
| `src/gateway-address.*` | `PINSHUO_GATEWAY_ADDR` 的解析,只接受 `unix:/绝对路径` 和 `127.0.0.1:端口` |
| `src/gateway-connection.*` | 前端到 Gateway 的唯一连接 |
| `src/pinyin-client.*` | 同步 gRPC 调用(带截止时间),日志只写方法名和错误码 |
| `src/gateway-session.*` | 一个输入上下文的会话、使用权计数(`SessionLease`)、拼音与语音互相可见的标志、按输入上下文共享的 `SessionTable` |
| `src/voice-controller.*` | 语音状态机;框架相关的事经 `VoiceHost` 注入。多引擎:通道(`SpeechLanes`)和选择卡(`SpeechChoice`)的状态,选择卡打开时的键盘(`choiceActive`、`handleChoiceKey`、`pickChoice`),键值翻译 `choiceKeyFromKeysym` |
| `src/pinyin-controller.*` | 拼音按键分流和组合状态;框架相关的事经 `PinyinHost` 注入;`mapKeySym` 是键符号到虚拟键码的映射 |
| `src/ui-client.*` | 界面辅助进程(`pinshuo-ui`)的客户端:找到或拉起、开 `UiService.Session` 流、握手、发 `Scene`、交回 `SceneResult` 和取消请求(契约 `protocol/ui/ui.proto`) |
| `src/card-view.*`、`src/pinyin-view.h`、`src/ui-host.h` | 候选卡片画在哪(与 `voice-view` 并列):辅助进程能覆盖、能跟随光标、前端有全局光标坐标(今天只有 X11)才发卡片,`SHOWN` 之后才收起系统候选窗;累计行、位置、一轮输入的结束规则见决策 0004。`UiHost` 是语音和拼音适配层共用的定时器、回主线程、日志 |
| `src/voice-view.*` | 语音面板画在哪:辅助进程确认 `SHOWN`(且能覆盖)才收起预编辑;200 毫秒无结果、`FAILED`、断流立刻回到预编辑;通道和选择卡转成 `VoicePanel.lanes` / `.choice`,鼠标点选(`ChoicePicked`)只认画着选择卡的 Scene |
| `cmake/PinshuoPackaging.cmake` | RPM 打包:每个前端按组件拆成 `common`、`pinyin`、`voice` 三个包 |
| `tests/fake-gateway.*` | 假 Gateway:真 gRPC 服务,FIFO 脚本应答,记录每次请求(含 `SpeechChoose` 的 choice_id、动作和下标) |
| `tests/fake-helper.*`、`tests/fake-helper-main.cpp` | 假界面辅助进程:真 gRPC 的 `UiService` 服务端,Hello 版本和 overlay 能力、对 Scene 的回应(SHOWN、FAILED、不回)可调,可主动推取消、断流;可执行文件版本用来测"前端拉起辅助进程";可推 `ChoicePicked` 模拟鼠标点选,并记录通道和选择卡 |
| `tests/voice-core-harness.cpp` | 语音核心、候选卡片和多引擎选择卡的 48 个场景(语音状态机、界面辅助进程里的语音面板、候选卡片;多引擎的 12 个:通道、选择卡、键盘归语音、MOVE/CONFIRM、鼠标、过期的选择、会话被收回、语音键按着时选择出现),不链接任何输入法框架 |

## 多引擎语音(决策 0007)

Gateway 配置了两个以上语音引擎时,前端收到 `SpeechLanes`(各通道的状态和文字)和 `SpeechChoice`(结果不一致,等用户选)。
- 通道:界面辅助进程画成每个引擎一条(`VoicePanel.lanes`);没有辅助进程时画在预编辑里,一行一个引擎,如 `豆包:你好  讯飞:你号`。单引擎没有这些事件,画面与以前一样。
- 选择卡:辅助进程画(`VoicePanel.choice`);没有辅助进程时预编辑里一行,高亮项用方括号,如 `[1 豆包:你好]  2 讯飞:你号  (1 处不同)`。选择卡打开时语音控制器接管键盘:数字 1 到 9(含小键盘)确认该项;Down、Right、Tab 下移,Up、Left、Shift+Tab 上移(本地立即变,同时发 `SpeechChoose` MOVE,Gateway 回推确认并停止倒计时);Enter 确认高亮项;Esc 走 `SpeechCancel`。修饰键放行,其余键吞掉。确认之后直到 `SpeechFinal` 到达之前,键都只吞掉。
- 过期的选择(`choice_id` 比见过的小,或已确认、段已结束之后的回推)忽略;`SpeechChoose` 返回 `UNKNOWN_SESSION` 时选择和段都结束。
- 辅助进程的鼠标点选只认画着选择卡的那个 Scene(`scene_seq`)。
- 引擎偏好(`speech-engines.cpp`):每次按住语音键时读取,随 `SpeechPress` 发给 Gateway。来源是环境变量 `PINSHUO_SPEECH_ENGINES`(解析出 id 时优先),否则文件 `$XDG_CONFIG_HOME/pinshuo/speech-engines`(默认 `~/.config/pinshuo/speech-engines`);内容是引擎 id,用 `,`、`+` 或空白分隔,如 `doubao,sensevoice`。没有偏好时不带任何引擎,Gateway 用全部配置的引擎。设置改了,下一次按下生效。

## 界面辅助进程

语音面板优先画在辅助进程里,不占应用的预编辑;辅助进程不可用时画在预编辑里(`VoiceController` 的第三个参数,为空即纯预编辑)。
环境变量:`PINSHUO_UI=off` 关闭;`PINSHUO_UI_SOCKET`(默认 `$XDG_RUNTIME_DIR/pinshuo-ui.sock`);`PINSHUO_UI_BIN`(默认 `pinshuo-ui`,设为空表示只连已有的不拉起);
`PINSHUO_UI_PREVIEW=1`(辅助进程不能覆盖时仍发 Scene 看效果,系统界面照旧)。辅助进程没有覆盖层能力(`overlay=false`)时默认不用它。
`client.proto` 和 `ui.proto` 都以 `protocol/` 为包含根生成,头文件按 `client/client.grpc.pb.h`、`ui/ui.grpc.pb.h` 引用(`ui.proto` 导入 `client/client.proto`,描述符池按这个路径认)。

`pinshuo_core` 是共享库而不是静态库:生成的 `client.proto` 和 `ui.proto` 在加载时注册到 protobuf 的全局描述符池,一个进程里只能有一份。fcitx5 的两个插件也靠它在进程内唯一来共享会话表。

测试入口在各前端的脚本里:`bash frontends/fcitx5/tests/run-in-container.sh core` 跑语音核心的场景。
