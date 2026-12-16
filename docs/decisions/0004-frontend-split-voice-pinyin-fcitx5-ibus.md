# 0004 前端拆分:语音与拼音可分开安装,fcitx5 与 IBus 都适配

状态:已接受(2026-12-07)。fcitx5 和 IBus 两侧都已实现并有测试(见"实现与验证结果")。

> 2026-12-08 更新:下文提到的 `frontends/common/`(C++ 核心)已被 Rust 的 `frontends/core` 取代并删除,fcitx5 改为 Rust cdylib 加 C++ 薄壳,IBus 改为纯 Rust(决策 0020)。下文是当时的实现记录,文件名和测试名以那时为准;拆分、打包组件、界面辅助进程等决定仍然有效。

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
7. **代码布局。** `frontends/common/` 放框架无关的核心(Gateway 连接、会话、语音状态机、拼音状态机、测试用的假 Gateway),以 CMake 子目录的形式被两个前端引入;`frontends/fcitx5/`、`frontends/ibus/` 放各自的适配。2026-12-07 已搬迁完成。

## 后果

- 用户可以只装语音:fcitx5 上它不改变用户现有的输入法;IBus 上要把"拼说语音"设为当前引擎,因此**不能与另一个 IBus 输入法并用**。
- fcitx5 上语音的已知限制(来自台阶):语音草稿用预编辑显示,别的输入法正在显示自己的预编辑时会被覆盖;没有走 fcitx5 输入协议的应用、部分密码框收不到上屏。
- 两个 fcitx5 插件共享会话,依赖它们加载的是同一个 `libpinshuo_core.so`。`frontends/fcitx5/README.md` 已写明共享库在进程内必须唯一(protobuf 全局描述符池),这个前提保持。
- 要为"拼说未激活时语音仍可用"、"只装语音"、"只装拼音"各加测试场景。
- 放弃了:独立语音进程自己往别的应用里注入文字(Wayland 下限制多、不能显示预编辑、各平台各写一套);在 Gateway 做跨会话互斥(没有必要,共享会话已经够用)。

## IBus 限制的核对结果(2026-12-06)

对照 IBus 1.5.35 上游源码(`bus/inputcontext.c`、`bus/ibusimpl.c`),本机安装的也是 1.5.35:

- **按键只发给当前输入上下文的当前引擎。** `_ic_process_key_event` 只在 `context->has_focus && context->engine` 且不是假上下文时,才调用 `bus_engine_proxy_process_key_event`;否则直接回复"未处理"。没有把按键广播给其他引擎的路径。
- **守护进程自己的全局按键只有输入法切换键。** `bus_ibus_impl_process_key_event` 只匹配 `ime_switcher_keys`(用户在 IBus 设置里配置的切换键)。引擎不能注册自己的全局热键。
- **上屏只能由引擎做。** `CommitText` 是引擎发给输入上下文的信号(`inputcontext.c` 里处理),`InputContext` 的方法表里没有"外部客户端上屏"的方法。
- **外部切换引擎有接口。** `org.freedesktop.IBus` 有 `SetGlobalEngine`。理论上可以让一个外部程序在热键触发时把当前引擎临时切到语音引擎、上屏、再切回。但热键本身仍要由别的东西提供(合成器的快捷键或 Global Shortcuts portal),这是变通方案,不在本决定范围内,以后有需要再记。

结论:决定 5(IBus 上语音只在拼说引擎是当前引擎时可用)成立。"两个并用 IBus 输入法"的限制也成立。

## 实现与验证结果(2026-12-07)

**fcitx5(已实现)。** `libpinshuo_core.so` 里有 `GatewaySession`(带使用者计数的 `SessionLease`、拼音有无组合与语音是否进行中的共享标志)和按输入上下文共享的 `SessionTable`;`pinshuo`(拼音输入法)和 `pinshuo-voice`(`Category=Module`,`OnDemand=False`,`PreInputMethod` 监听热键、失焦、重置)是两个独立插件,CMake 里分属 `pinyin` 和 `voice` 两个安装组件。两个插件之间没有别的通道,所以"拼音有组合"、"语音进行中"、"面板被拼音重画过"、"Gateway 丢弃了组合"都经共享会话传递。

测试(`frontends/fcitx5/tests/run-in-container.sh`):

- `voice` 加了 `ime-inactive`(拼说装了但不是当前输入法,当前只有普通键盘布局)、`voice-only`(没装拼音插件)。组合丢失不再经语音事件流中转(见 0018),对应的 `composition-lost-event` 场景已删除,由 `pinyin-events-lost` 取代。已有的 `pinyin-after-voice` 同时检查两个插件共用同一个会话。
- `core` 加了 `lease-shared`(两种放手顺序)、`voice-active-mirror`、`stale-stream`(会话在别处被遗忘重开后,旧事件流作废重开)、`hint-invalidated-by-pinyin`。
- 对新逻辑各做了一次变异检查,都被测试发现:去掉流与会话的对应检查、放手时无条件关闭会话、提示不随面板版本失效、不镜像语音进行中标志、不注册组合丢失的处理函数。

**IBus(只做了最小试验,`frontends/ibus/experiment/`)。** 一个直通引擎(收到的键写日志后返回"未处理",F12 上屏"语音"),在容器里的真实 `ibus-daemon`(1.5.35)下,用客户端扮演两个应用的输入上下文:

- 引擎是当前引擎时,收到普通键并放行(`process_key_event` 返回 FALSE,键继续交给应用);F12 的上屏到达了有焦点的上下文。
- IBus 默认是全局引擎:另一个应用的输入上下文里的键也到同一个引擎。
- 用户切到别的引擎(`xkb:us::eng`)后,引擎收到 `disable`,之后按任何键它都收不到;切回来恢复。这是决定 5 的运行验证:IBus 上语音只在拼说引擎是当前引擎时可用。
- 反向检查:把"切到别的引擎"改成"还是它自己",这条检查会失败。
- 观察到但没有深究:试验里只对输入上下文调用 `SetEngine` 时,守护进程没有拉起引擎进程(引擎日志文件都没有创建);用 `SetGlobalEngine` 才拉起。真正的引擎实现要按目标环境的配置(全局引擎模式或每个上下文各自的引擎)再核对。

没有验证的:真实应用里连续输入时直通引擎的影响(试验只在协议层确认"键不被消费、不上屏");与 IBus 输入法切换键、面板、别的引擎并用的交互;Wayland 下的真实焦点。这些留给真正的 IBus 引擎实现时再做。

### 补充:IBus 引擎、核心搬迁、已知限制(2026-12-07)

**核心搬迁到 `frontends/common/`。** 会话、语音状态机原样搬入;拼音的按键分流和组合状态从 fcitx5 引擎里抽成框架无关的 `PinyinController`(`PinyinHost` 注入预编辑、候选窗和上屏),fcitx5 和 IBus 共用同一份。fcitx5 的拼音和语音测试(26 + 13 个场景)在抽取后全部保持通过。

**IBus 引擎 `ibus-engine-pinshuo`(`frontends/ibus/`)。** 一个可执行文件、两个引擎(`pinshuo`:拼音加语音;`pinshuo-voice`:只有语音,其余按键放行),两个组件文件,三个安装组件(`common`、`pinyin`、`voice`)。测试在容器里用真实 `ibus-daemon` 1.5.35、真实引擎进程和假 Gateway 跑 8 个场景,包括:语音引擎对普通键一律放行且不碰 Gateway(带"引擎确实在线"的对照)、拼音与语音共用一个会话、失焦时 `PinyinReset` 先于 `CloseSession`。两次变异检查都被发现。早先的观察"只给输入上下文设引擎时引擎没被拉起"有了源码解释:`SetEngine` 在 `use-global-engine` 开启(默认)时被守护进程拒绝,所以用 `SetGlobalEngine`;关掉全局引擎的模式没有测试。

**已知限制,已确认并写入文档,不在本决定内解决:**

- 语音草稿画在预编辑里。fcitx5 上另一个输入法正在显示自己的预编辑时,语音草稿会覆盖它,语音插件也看不到那个输入法的组合状态,所以在别的输入法组合中按语音键,草稿和上屏会与它们的预编辑混在一起。拼说自己的拼音没有这个问题(经共享会话互斥)。要彻底避免,需要不占预编辑的独立语音视图:已按决策 0005、0006 接入(见下一节"补充:独立语音视图与发行打包"),但只在界面辅助进程能覆盖显示(`overlay`)时生效;辅助进程原型还报告 `overlay=false`,所以现在实际仍是预编辑。
- 没有走 fcitx5 输入协议的应用、部分密码框收不到上屏。
- IBus 上语音不是全局的(见上)。

**没有验证的:** 真实应用里的连续输入,IBus 切换键和面板的交互,Wayland 下的焦点,IBus 关闭全局引擎的模式。

### 补充:独立语音视图与发行打包(2026-12-07)

**独立语音视图(决策 0005、0006,契约 `protocol/ui/ui.proto`)。** 语音面板有两个去处:界面辅助进程 `pinshuo-ui`(独立面板,不占应用的预编辑,所以不会盖掉别的输入法的预编辑),或者预编辑(系统自带的退回路径)。两个前端共用同一份实现,在 `frontends/common/`:

- `UiClient`:找到或拉起辅助进程(第一次按语音键时在后台连,不等它;拉起时脱离本进程、不留僵尸、关掉继承的描述符)、开一条 `UiService.Session` 流、握手、发 `Scene`、把 `SceneResult` 和取消请求交回主线程。进程内一个实例,fcitx5 的两个插件和 IBus 的引擎各自用它。
- `VoiceView`:决定画在哪。规则取自契约的"辅助进程必须回话":**预编辑只在收到当前 Scene 的 `SHOWN` 之后才收起,而且辅助进程在 Hello 里报告了 `overlay`**;每个 Scene 200 毫秒内没有结果、收到 `FAILED`、流断开,立刻在预编辑里画当前内容。辅助进程没装、没拉起来、版本不同、不能覆盖,就是纯预编辑,和以前完全一样。Scene 发出后、结果到达前,语音视图不画预编辑(2026-12-15 起;此前是先画再在 `SHOWN` 时擦掉,辅助进程回话慢于一次草稿更新时,应用的输入框里会闪出草稿)。退回到预编辑之后,每次更新接着画,直到收到 `SHOWN`。辅助进程的回话慢于 100 毫秒时,它自己会在日志里记一行 `slow scene reply`(只有序号和耗时)。
- 辅助进程不能覆盖(`overlay=false`,今天的原型就是)时**默认连它都不用**:没有覆盖层属性的窗口可能抢走输入焦点,对输入法是最坏的结果。`PINSHUO_UI_PREVIEW=1` 允许发 Scene 给它看效果,但系统界面照旧显示,`SHOWN` 也不收预编辑。
- 面板属于发它的输入上下文:两个上下文共用一个辅助进程时,先失焦那个的"收起"不会收掉后到那个的面板。
- 面板上的取消(`CancelRequested`)等同按 Esc。最终文字上屏后面板按 `LINGER` 离场,短提示("没听清"、"语音不可用"、"语音识别失败")是 `ENDED` 面板,`outcome` 为 `NO_SPEECH` 或 `FAILED`,到时收起。
- 环境变量:`PINSHUO_UI=off` 关闭;`PINSHUO_UI_SOCKET`(默认 `$XDG_RUNTIME_DIR/pinshuo-ui.sock`);`PINSHUO_UI_BIN`(默认 `pinshuo-ui`,设为空表示只连已有的不拉起);`PINSHUO_UI_PREVIEW=1`。
- 隐私:草稿和最终文字只放进 `Scene` 和预编辑,不写日志。日志只写失败码和固定原因。
- 一个顺带修好的缺陷:语音面板收起两次(最终结果之后又收到 `ENDED`)时,第二次会清掉别的输入法的预编辑。现在只清自己画过的预编辑。点按后收起也不再清预编辑。

**验证。** 假界面辅助进程是真 gRPC 服务端(`frontends/common/tests/fake-helper.*`),所以走的是真实的流、Hello 和 `SceneResult`。语音核心从 11 个场景增加到 23 个(新增 12 个:显示后预编辑收起、`FAILED` 留预编辑、200 毫秒无结果后预编辑接手、流断开后接手、无覆盖层不用、预览模式不收系统界面、版本不同不用、辅助进程缺席、取消、短提示、两个上下文的收起归属、拉起辅助进程)。fcitx5 语音增加 `ui-panel`,IBus 增加 `voice-ui-panel`(引擎进程由真实 `ibus-daemon` 拉起,辅助进程在默认 socket 上)。变异检查:去掉覆盖层判断、去掉收起归属判断、去掉 200 毫秒回退、去掉断流回退、把 `FAILED` 当成功、不校验版本、清预编辑不看是不是自己画的,各自都被对应场景发现;其中最后一项最初没有被发现(场景没有别的输入法的预编辑),补了那个检查,并因此找到上面的缺陷。

**没有做、没有验证的:**
- 辅助进程原型今天报告 `overlay=false`、`caret_follow=false`,所以本机上实际仍走预编辑。独立面板真正替代预编辑,要等辅助进程在对应桌面上实现覆盖层(0006 的待办)。拉起测试(`ui-launch`)用的是假辅助进程的可执行文件。真实 `pinshuo-ui` 进程的联调见下一段。
- `VoicePanel.level`(音量):当时没有数据源;之后已接通(见决策 0006 的"音量来源"),后端声明了才会有。
- 候选卡片(拼音)已接入,见下面"候选卡片(2026-12-07)"一段;`Appearance` 仍没有发(没有用户设置可传,辅助进程读系统)。
- IBus 的引擎进程由 `ibus-daemon` 拉起,继承守护进程的环境;拉起辅助进程需要图形会话变量(`WAYLAND_DISPLAY`、`DISPLAY`),守护进程环境里没有时辅助进程起不来,退回预编辑。

**候选卡片(2026-12-07)。** 拼音的候选窗也可以画在辅助进程里。`frontends/common/src/card-view.*` 与 `VoiceView` 并列,`PinyinController` 的第三个参数(`UiClient*`,为空即纯系统界面)接上它,fcitx5 和 IBus 共用:

- **什么时候用辅助进程**(都满足才发 Scene):辅助进程已连上,Hello 里 `overlay` 和 `caret_follow` 都为真;前端拿得到**全局坐标**的光标矩形(X11:fcitx5 的 `cursorRect`、IBus 的 `set_cursor_location` 在 X11 下是屏幕坐标),或者辅助进程自己能定位(下一条)。Wayland 下框架给的矩形是相对应用窗口的,前端换算不出全局位置;**除非辅助进程在 Hello 里报告 `locates_system_popup`,否则 Wayland 下不发卡片,系统候选窗照旧**。原因是:系统候选窗是跟着光标的,换成一个固定在回退位置的卡片是退步。
- **Wayland 定位(2026-12-07,KDE)**:辅助进程启动时经 D-Bus 向 KWin 装一个脚本(`frontends/ui/kwin/pinshuo-caret.js`),脚本盯着带 `inputMethod` 标记的窗口(输入法自己的系统候选窗,KWin 总把它放在光标旁),把它的几何和所在输出报给辅助进程(`org.pinshuo.Ui /caret Locate`)。此时前端发的 `Placement` 是 `caret_known=false`,卡片摆在候选窗的位置;**系统候选窗保持绘制**(KWin 需要它来定位),有卡片时脚本把它设为透明、没有时恢复。辅助进程等不到位置(120 毫秒)就回 `FAILED`(`DISPLAY_FAILURE_CARET_UNKNOWN`),前端继续用系统候选窗。所以 `SHOWN` 在这个模式下**不**收起系统候选窗。验证:前端核心的假辅助进程场景 `card-wayland-locator`;无头 sway 里用假 KWin(私有会话总线)走通整条路。**没验证:真实 KWin 会话**(脚本在 KWin 脚本引擎里的行为只照台阶的做法写,没有运行过)。语音面板不受这两条限制(它本来就在固定位置)。
- **收起系统界面**:同语音,只在收到当前 Scene 的 `SHOWN` 之后;200 毫秒无结果、`FAILED`、断流、或条件不再满足(光标丢了),立刻改回系统界面。收起的是预编辑和候选窗两样(`PinyinView.systemUi` 为假时,适配层不画,IBus 隐藏预编辑和候选表),所以应用里没有内嵌的拼音。
- **位置**:每个 Scene 前先发一条 `Placement`(同一把锁内,位置先到);光标动了(fcitx5 的 `CursorRectChanged`、IBus 的 `set_cursor_location`)只发新位置、不重发 Scene,没变的位置不发。
- **累计行**由前端累计:每次上屏的文字接在后面,两个词之间卡片只剩累计行(退场 `LINGER`)。一轮在这些时候结束并清空累计行:组合结束又没上屏(Esc、退格到空)、非字母键交还应用、失焦或应用重置、停了 1.5 秒。结束时卡片收起。
- **没发的**:`Appearance`;`CandidateCard.picked_in_page`(选中确认动画;选词后卡片的页已经变了,"页内下标"指哪一页契约没说清,先不发);鼠标点选和翻页(`mouse_pick` 为假,窗口是点击穿透)。
- **已知的闪**:每一轮输入的第一个 Scene 发出到收到 `SHOWN` 之间,系统候选窗会被画出来一瞬(契约不允许在收到 `SHOWN` 前收起它)。同一轮里后面的词不再闪。这一瞬有多长、肉眼看不看得见,**没有在真实桌面上看过**。
- 光标矩形按 1:1 当逻辑像素用。X11 下缩放大于 1 时,框架给的是物理像素还是逻辑像素、辅助进程那边的屏幕缩放是多少,**没有核对**。

验证:假辅助进程的核心测试从 25 个场景增加到 35 个,新增的 10 个(`card-*`):条件都满足时的整个流程(位置先于 Scene、累计行跨词累计、同一轮不闪、空闲结束一轮、新一轮累计行为空)、辅助进程不能跟随光标、Wayland、拿不到光标(之后光标有了才发)、光标移动只发位置、`FAILED`、200 毫秒无结果、断流、一轮的几种结束方式、辅助进程缺席;日志里没有输入内容。fcitx5 的 `pinyin`、`voice`、`load` 和 IBus 的 `engine`(真实 `ibus-daemon`)都照常通过。与真 `pinshuo-ui` 联调增加了一步:真辅助进程收下 `Placement` 和带 `card` 的 Scene,1 毫秒内回 `SHOWN`。**没验证**:真实 fcitx5、IBus 在真实 X11 会话里配合真辅助进程的整条路径(容器里的 fcitx5 和 IBus 测试没有可见的桌面,辅助进程那边是 offscreen);GNOME;缩放。

**与真辅助进程联调(2026-12-07)。** `frontends/fcitx5/tests/run-in-container.sh ui-interop`:一个容器里跑真的 `pinshuo-ui`(Rust + Qt,offscreen 软件渲染),另一个容器里跑核心测试的 `ui-real-helper` 场景,两边共享一个宿主目录放 socket(Unix socket 是文件系统对象,跨容器可连)和辅助进程渲染的 PNG。结果:握手(版本 1、能力读到)、五个 Scene(聆听、草稿、识别中、结束、收起)的 SceneResult 状态符合契约(带面板为 SHOWN,收起为 HIDDEN,无失败原因)、每个结果在 0 到 10 毫秒内到达(契约上限 200 毫秒;测试里是硬检查)、完整的控制器流程(预览模式)没有退回警告并正常上屏、辅助进程日志里没有口述内容、也没有 panic。渲染出的快照肉眼检查过:识别中的面板显示"识别中…"和草稿。负向检查:socket 指向不存在的路径时场景全部失败(11 项)。要注意的限制:辅助进程是在应用完 Scene 之后就回 SHOWN,不等画面真的画出来(Qt 线程里应用属性即回复),所以耗时量的是协议往返加属性应用,不是首帧上屏时间;它仍报告 `overlay=false`,所以联调用预览模式,不验证"收起预编辑"这一支(那一支由假辅助进程的场景验证)。

**发行打包。** 按安装组件拆成 RPM,每个前端三个包:`pinshuo-fcitx5-{common,pinyin,voice}`、`pinshuo-ibus-{common,pinyin,voice}`。`common` 装核心库(IBus 还有引擎程序),`pinyin` 和 `voice` 各依赖同版本的 `common`,彼此不依赖,所以可以只装语音、只装拼音、或者都装。共享库依赖由 rpmbuild 按 ELF 算出;`voice` 和 `pinyin` 包把 `pinshuo-ui` 列为建议(Suggests;不是依赖:它要带进 Qt,而没有它输入照常)。fcitx5 的组件原来是 `pinyin`、`voice` 两个(各带一份核心库),现在核心库单独成 `common`,因为两个插件必须共用一份(protobuf 描述符池和会话表在进程里只能有一份)。构建:`cmake -DCMAKE_INSTALL_PREFIX=/usr -DCMAKE_BUILD_TYPE=Release`,然后在构建目录里 `cpack -G RPM` 或 `cpack -G DEB`(配置在 `frontends/common/cmake/PinshuoPackaging.cmake`,函数 `pinshuo_packaging`)。

**DEB(2026-12-07)。** 同样的三个包,同样的依赖规则(`pinyin`、`voice` 依赖同版本 `common`,`voice` 建议 `pinshuo-ui`),共享库依赖由 `dpkg-shlibdeps` 按 ELF 算出(`common` 依赖 gRPC、protobuf,`pinyin` 依赖 fcitx5 的库,IBus 的 `common` 依赖 `libibus`)。DEB 的 Maintainer 是必填字段,仓库里不替发行者写:配置时给 `-DPINSHUO_PACKAGE_MAINTAINER="名字 <邮箱>"`,不给则 `cpack -G DEB` 失败(有测试)。检查在 Debian 13 容器里做(`frontends/common/Containerfile.debian`,`frontends/common/tests/package-deb.sh fcitx5|ibus`),检查项与 RPM 的检查一一对应:文件清单、依赖、单装 voice 被拒绝(用 `apt-get -s install`,因为 `dpkg --dry-run` 不查依赖)、只装语音/加装拼音/卸掉拼音/只装拼音每一步用装好的文件跑场景、`dpkg --verify`、卸载无残留。Debian 上库目录是多架构的 `/usr/lib/x86_64-linux-gnu`,安装路径由 `CMAKE_INSTALL_LIBDIR` 算出,没有写死。

在容器里验证(`frontends/fcitx5/tests/run-in-container.sh package`、`frontends/ibus/tests/run-in-container.sh package`):每个包的文件列表与期望完全一致、依赖正确、单装 `voice` 而不装 `common` 被 rpm 拒绝;再按"只装语音、加装拼音、卸掉拼音、全卸、只装拼音"安装,每一步用测试程序加载**装好的**文件(fcitx5 用进程内 fcitx5 加载 `/usr/lib64/fcitx5` 里的插件;IBus 起真实 `ibus-daemon`,让它按装好的组件文件拉起 `/usr/libexec` 里的引擎),`rpm -V` 通过,卸载后系统里没有残留。变异检查(把语音配置文件放进拼音组件、把核心库放进语音组件)被发现。

**没有做、没有验证的:** Ubuntu 等其他 Debian 系发行版(只在 Debian 13 上验证);RPM 和 DEB 的签名(测试包未签名,安装用了 `--nosignature`,发行包要签);`pinshuo-ui` 的包的缺口见下一段;在真实桌面会话里安装后的使用;fcitx5 测试里加载的核心库是构建目录里那份(插件的依赖靠 `ldd` 确认指向装好的那份),IBus 的引擎进程则完全用装好的核心库。

**`pinshuo-ui` 的发行包(2026-12-07)。** 辅助进程是单独一个包 `pinshuo-ui`(`frontends/ui/CMakeLists.txt`),RPM 和 DEB 都有。`pinyin` 和 `voice` 两种包都把它列为建议(Suggests),因为语音面板和候选卡片都用它;没有它输入照常。依赖和检查方法见 `frontends/ui/README.md` 的"发行包"。

验证:Fedora 45 的 RPM 和 Debian 13 的 DEB 都通过两段检查(文件清单、依赖、Qt 动态链接且没有仅 GPL 的 Qt 库、安装卸载无残留;干净容器里按声明的依赖装上,辅助进程能起来、建 socket、没有 QML 或平台插件错误)。DEB 的负对照证明 `qml6-module-qtquick` 依赖是必要的。前端包"pinyin 建议 pinshuo-ui"的检查也已加上,fcitx5、IBus 的 RPM 检查和两个 DEB 检查都重新通过。

没做、没验证的:覆盖层在 Debian 的 layer-shell-qt 6.3.4 上的行为(只编译和打包,没跑桌面测试);签名;Ubuntu 等其他发行版;装好后真实桌面里的使用;Rust 依赖的许可证扫描。

## 悬浮工具栏与设置入口

两个前端各加一个入口,界面本身在辅助进程里(协议见 `protocol/ui/README.md` 第 7 条)。

- **公共层。** `UiClient` 新增 `supportsToolbar()`、`supportsSettingsPanel()`、`setToolbarActive(订阅, active)` 和 `openSettings(page)`。工具栏的活动状态跟着订阅走:任何一个订阅处于活动就是整体活动,订阅被取消就撤销它的那份;每次连上后重发。`openSettings` 连着时直接发,没连着时拉起辅助进程并在连上后补发,连不上或不支持就丢弃。拼音(`CardView`)和语音(`VoiceView`)两条路径都经由控制器的 `setEngineActive` 和 `openSettings` 使用它。
- **fcitx5。** 拼音引擎的 `activate` / `deactivate` 驱动工具栏;状态区(输入法组)里有"设置…"动作,点击打开设置面板。纯语音插件不是输入法引擎,它的"语音设置…"放在输入法之后的组里(`AfterInputMethod`),点击打开 `voice` 页,并且只在能创建 `UiClient` 时才出现。
- **IBus。** 引擎启用和获得焦点时工具栏为活动,停用时撤销;引擎属性里有"设置…",点击后拼音引擎打开默认页,纯语音引擎打开 `voice` 页。
- **限制。** 没有覆盖层的辅助进程不会被连接,所以也没有这两个入口。真实桌面(KDE、GNOME)里的显示和点击没有验证;容器里的测试用假辅助进程检查了发出的消息(fcitx5 的 `core`、`voice`,IBus 的 `engine`)。
