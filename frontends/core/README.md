# 前端核心(Rust,框架无关)

fcitx5 和 IBus 两个前端共用的核心(决策 0004、0020)。取代原来的 C++ `frontends/common`,后者已删除。不引用任何输入法框架;框架相关的事(定时器、回主线程、预编辑、候选窗、上屏)由适配层经 `host` 里的 trait 注入。

- fcitx5:`frontends/fcitx5/core` 把它包成 C ABI 的 cdylib,C++ 薄壳(`frontends/fcitx5/src`)只做 fcitx5 对象和 ABI 之间的翻译。
- IBus:`frontends/ibus` 直接依赖这个 crate,引擎是纯 Rust。
- Windows 的 Rust 代理(`frontends/tsf`,独立工作区)目前仍有自己的一份拼音状态机,没有并入这里。

控制器和视图只在框架的主线程上使用(`Rc`/`RefCell`,不是 `Send`)。gRPC 调用是带截止时间的同步调用:`block_on(timeout(..))`,主线程最多等一个超时(时限由适配层传入)。后台任务(事件流、定时器)经 `host::MainPoster` 回到主线程。进程里只有一个 tokio 多线程运行时。

日志只写方法名和状态码,不写拼音、候选和识别文字。

## 模块

| 模块 | 作用 |
| --- | --- |
| `host` | 适配层给核心的三样东西:定时器、回主线程、日志(`UiHost`) |
| `address`、`connection` | `PINSHUO_GATEWAY_ADDR` 的解析(只接受 `unix:/绝对路径` 和 `127.0.0.1:端口`)、到 Gateway 的唯一连接 |
| `client` | 带截止时间的同步 gRPC 调用和事件流(`SessionEventStream`、`PinyinEventStream`) |
| `session` | 一个输入上下文的会话、使用权(`SessionLease`)、拼音与语音互相可见的标志、按输入上下文共享的 `SessionTable` |
| `pinyin` | 拼音按键分流和组合状态(`PinyinController`);框架相关的事经 `PinyinHost` 注入;`map_key_sym` 是键符号到虚拟键码的映射 |
| `voice`、`voice_view` | 语音状态机(`VoiceController`:按住、点按、Esc、与拼音互斥、多引擎通道和选择卡的键盘)和语音面板画在哪 |
| `ui_client`、`card_view`、`candidate_ui` | 界面辅助进程(`pinshuo-ui`)的客户端、候选卡片、候选窗样式(`custom`/`system`);契约 `protocol/ui/ui.proto` |
| `status_watcher` | 订阅 Gateway 状态 |
| `config_files`、`speech_engines`、`pinyin_engines`、`voice_key` | `~/.config/pinshuo/` 里的偏好文件:`speech-engines`、`pinyin-engines`、`voice-key`、`candidate-ui`、`pinyin-input` 等 |
| `types` | 各模块共用的值类型 |

## 配置(环境变量优先于文件)

- `PINSHUO_GATEWAY_ADDR`:Gateway 地址,缺失或无效时前端拒绝加载并在日志里点出变量名。
- `PINSHUO_VOICE_KEY`:按住说话的键(X11 键名,默认 `Alt_R`);否则读文件 `voice-key`;键名无效回到 `Alt_R`。
- `PINSHUO_PINYIN_ENGINES`:拼音后端偏好(写法同上),否则读文件 `pinyin-engines`;每个拼音按键(和每个分段解析请求)都重读,随 `PinyinKeyRequest.pinyin_engines`、`PinyinResolveRequest.pinyin_engines` 发给 Gateway,Gateway 在一段组合的第一个按键上采纳(决策 0025)。没有偏好时用 Gateway 配置的全部拼音后端。
- `PINSHUO_SPEECH_ENGINES`:识别引擎偏好(`,`、`+` 或空白分隔的 id),否则读文件 `speech-engines`;每次按住语音键时重读,随 `SpeechPress` 发给 Gateway。没有偏好时用 Gateway 配置的全部引擎。
- 界面辅助进程:`PINSHUO_UI=off` 关闭;`PINSHUO_UI_SOCKET`(默认 `$XDG_RUNTIME_DIR/pinshuo-ui.sock`);`PINSHUO_UI_BIN`(默认 `pinshuo-ui`,设为空表示只连已有的不拉起);`PINSHUO_UI_PREVIEW=1`(辅助进程不能覆盖时仍发 Scene 看效果,系统界面照旧)。辅助进程没有覆盖层能力时默认不用它。

## 多引擎语音(决策 0007)

Gateway 配置了两个以上语音引擎时,前端收到 `SpeechLanes`(各通道的状态和文字)和 `SpeechChoice`(结果不一致,等用户选)。通道和选择卡画在辅助进程里;没有辅助进程时画在预编辑里。选择卡打开时语音控制器接管键盘:数字 1 到 9 确认,方向键和 Tab 移动,Enter 确认高亮项,Esc 取消;修饰键放行,其余键吞掉。过期的选择(`choice_id` 更小或已确认之后的回推)忽略。

## 测试

```
cargo test -p pinshuo-frontend-core
```

测试自带真 gRPC 的假 Gateway 和假界面辅助进程(`tests/common/`,可脚本化应答、断流、迟到和超时),约 245 个。它们覆盖原 C++ 的拼音场景、语音核心、候选卡片、多引擎选择卡、状态监视和界面辅助进程协议。适配层各自有集成测试:`frontends/fcitx5/tests/run-in-container.sh`、`frontends/ibus/tests/run-in-container.sh`。
