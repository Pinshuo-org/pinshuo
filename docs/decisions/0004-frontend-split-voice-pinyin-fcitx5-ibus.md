# 0004 前端拆分:语音与拼音可分开安装,fcitx5 与 IBus 都适配

状态:提议(2026-12-06)。IBus 一侧有待验证项(见"待验证"),验证后改为"已接受"。

## 背景

fcitx5 前端现在是一个插件,语音(热键、浮层、上屏)写在拼音引擎的 `keyEvent` 里,所以只有拼说是当前激活的输入法时语音才可用。用户希望:

- 语音和拼音可以一起安装,也可以分开安装。
- 语音不依赖"拼说被切换为当前输入法"。
- 除 fcitx5 外,也要适配 IBus。

参照:台阶输入法(`newbe-mono/repos/taijie-ime`)的语音键是全局的。它的插件随 fcitx5 启动加载,用 `watchEvent(InputContextKeyEvent, PreInputMethod)` 监听热键,不管当前激活的是哪个输入法。

## 对 Gateway 的核对

读了 `gateway/src/frontend/session.rs`、`service.rs`、`speech.rs`、`pinyin.rs`:

- `OpenSession` 只带 `frontend_id`,会话不绑定能力。只用语音的前端打开会话后只调语音 RPC,只用拼音的前端只调拼音 RPC,Gateway 都不拒绝。
- 拼音与语音的互斥发生在**同一个会话内部**:`SessionState` 里的 `composition` 和 `speech` 在同一把状态锁下检查(`speech.rs` 返回 `PINYIN_COMPOSING`,`pinyin.rs` 的 `reject_during_speech` 返回 `SPEECH_IN_PROGRESS`)。
- 所以**不需要改 Gateway 和协议**。要注意的是:同一输入上下文里的拼音和语音若各开一个会话,Gateway 看不到彼此,互斥就失效。它们必须共用一个会话。

## 决定

1. **分三层。** 框架无关的前端核心(Gateway 连接、会话、语音状态机、提示文案)、语音适配、拼音适配。每个输入法框架各写适配层。核心不引用任何 `fcitx::` 或 IBus 类型,框架相关的事(热键、预编辑、上屏、焦点、定时器)由适配层通过接口注入。
2. **语音与拼音按能力分开打包。** 每个框架都提供"只装拼音"、"只装语音"、"两者都装"。
3. **fcitx5:两个插件加一个共享库。**

   | 部分 | 内容 | 类型 |
   | --- | --- | --- |
   | `pinshuo-core` | `libpinshuo_core.so`:Gateway 连接、会话表、语音状态机 | 共享库,进程内唯一 |
   | `pinshuo-pinyin` | 现在的 `InputMethodEngineV2`、`inputmethod/pinshuo.conf` | `Category=InputMethod` |
   | `pinshuo-voice` | 全局监听热键、焦点、重置;不注册输入法条目 | 普通插件,`OnDemand=False` |

   语音插件照台阶的做法在输入法看到按键之前处理热键,与当前激活的输入法无关,也不要求拼说在输入法组里。
4. **IBus:以引擎为单位。** IBus 的引擎是 `ibus-daemon` 启动的独立进程,同一时间只有一个当前引擎,所以拼音与语音在同一个引擎进程里,共用一个会话。提供两个引擎条目:"拼说"(拼音加语音)和"拼说语音"(只处理语音,其余按键全部放行)。三个包:`pinshuo-ibus-common`(引擎程序)、`pinshuo-ibus-pinyin`、`pinshuo-ibus-voice`,各带自己的 component XML。
5. **语音的全局性是框架能力,不是产品保证。** fcitx5 上语音全局可用。IBus 上语音只在拼说(或拼说语音)是当前引擎时可用;换成别的 IBus 引擎,语音就没有入口。文档要按这个写,不能承诺 IBus 上全局可用。
6. **同一输入上下文共用一个会话。** 会话表放在 `pinshuo-core` 里,按输入上下文共享并计数:第一个能力用到时打开,最后一个能力放开时关闭。fcitx5 的两个插件加载同一个 `libpinshuo_core.so`,所以共享成立;IBus 在同一进程内。语音按下前,若拼音有组合,按 Gateway 的 `PINYIN_COMPOSING` 处理,与现在一致。
7. **代码布局。** `frontends/common/`(计划)放框架无关的核心;`frontends/fcitx5/`、`frontends/ibus/`(计划)放各自的适配。本决定不搬代码,搬迁另行进行。

## 后果

- 用户可以只装语音:fcitx5 上它不改变用户现有的输入法;IBus 上要把"拼说语音"设为当前引擎,因此**不能与另一个 IBus 输入法并用**。
- fcitx5 上语音的已知限制(来自台阶):语音草稿用预编辑显示,别的输入法正在显示自己的预编辑时会被覆盖;没有走 fcitx5 输入协议的应用、部分密码框收不到上屏。
- 两个 fcitx5 插件共享会话,依赖它们加载的是同一个 `libpinshuo_core.so`。`frontends/fcitx5/README.md` 已写明共享库在进程内必须唯一(protobuf 全局描述符池),这个前提保持。
- 要为"拼说未激活时语音仍可用"、"只装语音"、"只装拼音"各加测试场景。
- 放弃了:独立语音进程自己往别的应用里注入文字(Wayland 下限制多、不能显示预编辑、各平台各写一套);在 Gateway 做跨会话互斥(没有必要,共享会话已经够用)。

## 待验证

- **"拼说语音"引擎放行所有按键后,是否影响用户在 IBus 里的正常输入。** 需要试验。
- **IBus 的限制在源码层面已核对,但没有运行试验。** 见下一节;最小引擎试验还没做。

## IBus 限制的核对结果(2026-12-06)

对照 IBus 1.5.35 上游源码(`bus/inputcontext.c`、`bus/ibusimpl.c`),本机安装的也是 1.5.35:

- **按键只发给当前输入上下文的当前引擎。** `_ic_process_key_event` 只在 `context->has_focus && context->engine` 且不是假上下文时,才调用 `bus_engine_proxy_process_key_event`;否则直接回复"未处理"。没有把按键广播给其他引擎的路径。
- **守护进程自己的全局按键只有输入法切换键。** `bus_ibus_impl_process_key_event` 只匹配 `ime_switcher_keys`(用户在 IBus 设置里配置的切换键)。引擎不能注册自己的全局热键。
- **上屏只能由引擎做。** `CommitText` 是引擎发给输入上下文的信号(`inputcontext.c` 里处理),`InputContext` 的方法表里没有"外部客户端上屏"的方法。
- **外部切换引擎有接口。** `org.freedesktop.IBus` 有 `SetGlobalEngine`。理论上可以让一个外部程序在热键触发时把当前引擎临时切到语音引擎、上屏、再切回。但热键本身仍要由别的东西提供(合成器的快捷键或 Global Shortcuts portal),这是变通方案,不在本决定范围内,以后有需要再记。

结论:决定 5(IBus 上语音只在拼说引擎是当前引擎时可用)成立。"两个并用 IBus 输入法"的限制也成立。
- **共享会话计数**在上下文销毁、焦点切换、插件被单独卸载时是否正确收尾,用 harness 覆盖。
