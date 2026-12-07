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
| `tests/fake-gateway.*` | 假 Gateway:真 gRPC 服务,FIFO 脚本应答,记录每次请求 |
| `tests/voice-core-harness.cpp` | 语音核心的 11 个场景,不链接任何输入法框架 |

`pinshuo_core` 是共享库而不是静态库:生成的 `client.proto` 在加载时注册到 protobuf 的全局描述符池,一个进程里只能有一份。fcitx5 的两个插件也靠它在进程内唯一来共享会话表。

测试入口在各前端的脚本里:`bash frontends/fcitx5/tests/run-in-container.sh core` 跑语音核心的场景。
