# fcitx5 前端

原生 fcitx5 插件(C++),链接 gRPC,经 `protocol/client/client.proto` 与 Gateway 通信(决策 0002、0003)。
这是独立的 CMake 工程,不进 Cargo 工作区。宿主不装任何开发包,全部在 podman 容器里构建和测试。

## 目录

```
frontends/fcitx5/
  CMakeLists.txt        工程:两个插件(pinshuo、pinshuo-voice)、测试 harness、安装规则(pinyin 与 voice 两个组件);框架无关的核心用 add_subdirectory(../common) 引入
  Containerfile         构建和测试镜像 pinshuo-fcitx5-test(fedora:45)
  src/
    pinshuo-addon.cpp   拼音插件入口:读 PINSHUO_GATEWAY_ADDR,创建 PinyinEngine
    pinyin-engine.*     拼音输入法(InputMethodEngineV2):修饰键过滤、候选窗画法(FcitxPinyinHost)。拼音状态机在 common/ 的 PinyinController。不含语音
    pinshuo-voice-addon.cpp  语音插件入口:读 PINSHUO_GATEWAY_ADDR,创建 VoiceAddon
    voice-addon.*       全局语音插件(普通 Module):PreInputMethod 监听热键、失焦、重置;含 AddonVoiceHost(语音核心的 fcitx5 适配)
    pinshuo.conf.in     拼音插件的 addon 配置模板(Category=InputMethod)
    pinshuo-voice.conf.in  语音插件的 addon 配置模板(Category=Module,OnDemand=False,没有输入法条目)
    pinshuo-im.conf     fcitx5 输入法条目,安装为 inputmethod/pinshuo.conf
  (框架无关的核心在 ../common/src:gateway-address、gateway-connection、pinyin-client、gateway-session、voice-controller、pinyin-controller;
   测试用的假 Gateway 和语音核心的测试在 ../common/tests。fcitx5 和 ibus 两个前端共用它们,见 ../common/CMakeLists.txt)
  tests/
    run-in-container.sh 容器里运行一个测试目标(load / pinyin / voice / core / package / ui-interop)
    plugin-load-harness.cpp  进程内 fcitx5 加载真实插件的测试(F0)
    pinyin-harness.cpp  进程内 fcitx5 + 假输入框 + 假 Gateway 的 26 个拼音场景(F1)
```

构建产物只在容器内 `/work/build` 里,不写入宿主的仓库目录。

## 运行

```
bash frontends/fcitx5/tests/run-in-container.sh pinyin
bash frontends/fcitx5/tests/run-in-container.sh voice
bash frontends/fcitx5/tests/run-in-container.sh load
bash frontends/fcitx5/tests/run-in-container.sh core
bash frontends/fcitx5/tests/run-in-container.sh package
bash frontends/fcitx5/tests/run-in-container.sh ui-interop   # 与真的 pinshuo-ui 联调(需要 frontends/ui 的镜像能构建)
```

| 目标 | 状态 | 说明 |
| --- | --- | --- |
| `pinyin` | 已实现(F1) | 26 个场景,每个场景一个进程,限时 120 秒;任一失败则退出 1,但会跑完全部场景 |
| `voice` | 已实现(F2,决策 0004) | 18 个场景(含 `ui-panel`:辅助进程在时语音面板不占预编辑),覆盖右 Alt 默认热键、点按不闪、草稿与最终上屏、无语音与出错提示、取消、互斥与环境变量热键覆盖,以及"拼说不是当前输入法"、"只装语音插件"、语音事件流清掉拼音插件的预编辑;多引擎选择卡的键(`choice-keys`、拼音没在用的 `choice-ime-inactive`、`choice-esc`、鼠标 `choice-ui`) |
| `core` | 已实现(决策 0004,测试在 `frontends/common/tests`) | 语音核心 48 个场景(含 12 个多引擎场景:键值翻译、预编辑里的通道和选择卡、数字确认、MOVE 再 CONFIRM、Esc、其余键吞掉、过期的选择、会话被收回、鼠标点选、语音键按着时选择出现),含 12 个界面辅助进程场景(按住松开、点按、拼音组合中不处理、按键失败提示、Esc 取消、销毁后迟到的事件、会话共享与使用权计数、进行中标志镜像、会话重开后事件流作废、拼音重画后提示失效;辅助进程显示后预编辑收起、`FAILED`、200 毫秒无结果、断流、无覆盖层、预览、版本不同、缺席、取消、短提示、收起归属、拉起);可执行文件只链接 `pinshuo_core`,不含 fcitx5 |
| `package` | 已实现(决策 0004) | 构建三个 RPM 并检查(DEB 见 `frontends/common/tests/package-deb.sh`):每个包的文件列表、依赖(`pinyin`、`voice` 各依赖同版本 `common`,彼此不依赖)、只装语音/加装拼音/卸掉拼音/只装拼音每一步用装好的文件跑测试程序、`rpm -V`、卸载无残留 |
| `load` | 已实现(F0) | 插件加载、地址解析、一次能力查询;五个模式,遇到第一个失败就停止 |

**安装组件**:`cmake --install <构建目录> --component common|pinyin|voice`。`common` 装 `libpinshuo_core.so`(两个插件必须共用这一份:protobuf 描述符池和会话表在进程里只能有一份),`pinyin` 装拼音插件和输入法条目,`voice` 装语音插件。要用哪个就装 `common` 加哪个。已在容器里核对三个组件各自装出的文件。

**发行包**(RPM):`pinshuo-fcitx5-common`、`pinshuo-fcitx5-pinyin`、`pinshuo-fcitx5-voice`。`pinyin` 和 `voice` 各依赖同版本的 `common`,彼此不依赖,所以可以只装语音、只装拼音或都装;`voice` 和 `pinyin` 建议(Suggests)`pinshuo-ui`(界面辅助进程,另一个包,见 `frontends/ui/README.md`;两个前端共用它)。
构建:`cmake -S frontends/fcitx5 -B build -DCMAKE_INSTALL_PREFIX=/usr -DCMAKE_BUILD_TYPE=Release && cmake --build build && (cd build && cpack)`。包没有签名,发行前要签。DEB:`cpack -G DEB`,配置时要给 `-DPINSHUO_PACKAGE_MAINTAINER="名字 <邮箱>"`;检查见 `frontends/common/tests/package-deb.sh fcitx5`(Debian 13 容器)。

**界面辅助进程**:语音插件在辅助进程能覆盖显示时把语音面板画在它里面,否则画在预编辑里;环境变量见 `../common/README.md`。

退出码:`pinyin`、`voice`、`core` 和 `load` 通过返回 0,失败返回 1;容器或构建失败返回对应的非零码;用法错误返回 2。

## 输入法的行为

插件是真正的输入法(`Category=InputMethod`,输入法名"拼说",图标 `pinshuo`,标签"拼")。图标文件是 `common/icons/pinshuo.svg`,装到 `share/icons/hicolor/scalable/apps/pinshuo.svg`,属 `common` 组件(两个插件共用,单装语音也在)。

**按键映射**(`common/src/pinyin-controller.cpp` 的 `mapKeySym` 与 `PinyinController::key`;fcitx5 一侧只做修饰键过滤)。它对齐 Gateway 的键路径(`gateway/src/frontend/pinyin.rs` 的 `key_locked`):组合中,Gateway 收到的每个有虚拟键的键都由 Gateway 决定结果。

| 按键 | 没有组合时 | 组合中 |
| --- | --- | --- |
| 字母 a–z | 开始组合,发 `PinyinKey`(虚拟键为大写字母) | 发 `PinyinKey` |
| Space | 交还应用 | 发 `PinyinKey`(0x20)。Gateway 选中高亮项,走 `SelectKey::Space`。**不发 `PinyinSelect`** |
| 数字 1–5 | 交还应用 | 发 `PinyinSelect`(页内下标 + 快照),Gateway 选中该页第 n 个,走 `SelectKey::Digit`;该页没有第 n 个时吞掉,组合不变 |
| 数字 0、6–9 | 交还应用 | 发 `PinyinKey`(0x30、0x36–0x39);Gateway 回未处理则交还应用 |
| Up / Down | 交还应用 | 发 `PinyinKey`(0x26、0x28),高亮由 Gateway 移动 |
| PgUp / PgDn | 交还应用 | 发 `PinyinKey`(0x21、0x22),Gateway 翻页并给出新页。**不调用 `PinyinPage`** |
| `-` / `=` | 交还应用 | 发 `PinyinKey`(0xBD、0xBB)。Gateway 的键路径不把它们当翻页键;Gateway 回未处理则交还应用 |
| BackSpace、Tab、Return、KP_Enter、Escape | 交还应用 | 发 `PinyinKey`(0x08、0x09、0x0D、0x1B)。Esc 由 Gateway 清空组合,插件不发 `PinyinReset` |
| Left、Right、Home、End、Insert、Delete | 交还应用 | 发 `PinyinKey`(0x25、0x27、0x24、0x23、0x2D、0x2E) |
| 小键盘数字 0–9 | 交还应用 | 发 `PinyinKey`(0x60–0x69) |
| 标点 `;` `,` `.` `/` `` ` `` `[` `\` `]` `'` | 交还应用 | 发 `PinyinKey`(VK_OEM_*,见 `mapKeySym`) |
| F1–F12、Caps Lock、小键盘运算符等无虚拟键的键 | 交还应用 | 交还应用,不发请求(这是声明的范围,不进 Gateway) |
| Shift / Ctrl / Alt / Super 组合键、抬起事件 | 交还应用,不发请求 | 交还应用,不发请求 |

**空格和数字键都能选词,但走的路径不同**(这是有意的,不是笔误):

- **空格** → `PinyinKey(0x20)`。Gateway 的空格键路径(`SelectKey::Space`)选中高亮项。插件不替它选,也不传下标。
- **数字 1–5** → `PinyinSelect(页内下标, 快照)`。Gateway 的 select 通道固定用 `SelectKey::Digit`,下标是页内下标(0 到 4)。
- 两条路径都让 Gateway 选中同一个候选,但对引擎说的键不同:豆包后端在高亮项是第 0 个时,空格发 VK_SPACE,数字发 `'1'`。所以它们不能互相替代,插件必须按上表分开。
- `client.proto` 里 `PinyinSelectRequest.index_in_page` 的注释写的是"空格选中高亮项,数字 1 到 9 对应 0 到 8"。这与 Gateway 实际行为不符(页大小 5,空格不走这个 RPC);这里以 Gateway 的实际行为为准。协议文件不在前端的修改范围内,注释暂未更正。

其他约定:

- 判断修饰键用 `KeyEvent::rawKey()`。`key()` 是 `normalize()` 之后的键,会去掉字母的 Shift,用它判断会把 Shift+字母当成普通字母。
- Gateway 回 `UNHANDLED` 时,这个键交还应用,组合不变。
- 候选窗每次只显示 Gateway 给的**一页**:翻页和高亮都由 Gateway 决定。标签 1–5,每行一个 `PinyinCandidate`;点击一行与按对应数字键相同(都是 `PinyinSelect`)。

**会话生命周期**(`pinyin-controller.cpp`、`gateway-session.*`):

- 一个输入上下文只有一个 Gateway 会话,拼音和语音两个插件共用它(`SessionTable`,按输入上下文的地址取同一个 `GatewaySession`)。Gateway 的拼音与语音互斥发生在同一个会话内部,各开一个会话互斥就失效。
- 每个能力对会话持有一份使用权(`SessionLease`),用到时才取得;最后一个放手的关闭会话(`CloseSession`)。拼音先放手而语音还在用时,会话保留。
- 会话在第一个字母(或第一次按语音键)时才打开(`OpenSession`),之后同一个输入上下文复用。
- 失焦(`deactivate`)、切换输入法:拼音先 `PinyinReset`(若在组合中)再放手,清空组合。语音在失焦事件里停掉事件流、放手。下一次输入时重新打开。
- 应用重置输入框(`reset`):拼音 `PinyinReset`,清空组合;语音在进行中就 `SpeechCancel`。会话保留。
- 输入上下文销毁:两个插件的属性析构时各自放手,拼音在组合中先 Reset。

**失败处理**:

- 能力不可用(`CAPABILITY_UNAVAILABLE`)、传输失败、超时:按键交还应用,本地组合丢弃,插件不崩溃、不阻塞。下一次按键重试。
- `UNKNOWN_SESSION`:下一次按键重新打开会话。
- 其他业务错误(例如 `STALE_CANDIDATES`,选词时候选过期):丢弃组合,按键交还应用。
- 结果带 `composition_lost` 时,先清空预编辑和候选,再应用这次结果(`UNHANDLED` 时不再有组合可以保留)。
- 日志只写方法名、错误码和状态,不写拼音或候选文字。`pinyin-harness` 会检查日志里没有候选文字。

**地址**:`PINSHUO_GATEWAY_ADDR` 只接受 `unix:/绝对路径` 和 `127.0.0.1:端口`。缺失或写法无效时插件拒绝加载,日志写 `pinshuo: not loaded: ...`,不回退到默认地址。

**语音(F2,`pinshuo-voice` 插件,决策 0004)**:
- 语音是独立插件,在输入法**之前**(`PreInputMethod`)拦截热键,所以拼说不是当前输入法、甚至没装拼音插件时语音照样可用;拼音插件也可以不装语音单独用。两个插件各自读 `PINSHUO_GATEWAY_ADDR`,缺失或无效时各自拒绝加载。
- 与拼音的交互经共享会话:拼音有组合时语音键交还应用;语音进行中拼音键不处理(Esc 由语音插件取消);Gateway 经事件流通知拼音组合丢失时,拼音插件清掉自己的预编辑。拼音重画过面板后,语音之前画的短提示就不再有效。
- 已知限制:语音草稿画在预编辑里,另一个输入法正在显示自己的预编辑时会被覆盖;别的输入法的组合状态语音插件看不到,在它们组合中按语音键,草稿和上屏会与它们的预编辑混在一起。
- 默认热键为右 Alt(`Alt_R`)。可用环境变量 `PINSHUO_VOICE_KEY`(例如 `Shift_R`)或设置面板"快捷键"页写的配置文件 `~/.config/pinshuo/voice-key` 更换,环境变量非空时优先;未设置或键名无效时回退到 `Alt_R`。插件加载时读一次,之后每次按键最多隔一秒再看一眼,所以在设置面板里改了键,下一次按键就生效,不用重启(只有环境变量要重启 fcitx5 才变;读取逻辑在 `frontends/common/src/voice-key.cpp`,与 IBus 共用)。
- 按下热键时(且当前不在拼音组合中):若尚未打开 `SessionEvents` 流则先建立流并等待初始就绪,随后调用 `SpeechPress`,预编辑显示`正在聆听...`。
- 松开热键调用 `SpeechRelease`,通过 `SessionEvents` 接收识别阶段、实时草稿(`SpeechDraft`)、最终上屏(`SpeechFinal`)、无语音(`SpeechNoSpeech`)或语音错误(`SpeechError`)。识别期间按 `Esc` 可调用 `SpeechCancel` 取消。
- 点按不闪(来自台阶输入法):按下后"正在聆听"延迟 150 ms 才画,这之前松开就是点按,界面上什么都不出现。真的有人说话(收到草稿)时不再等。
- 失败要让人知道(同样来自台阶输入法):按住说话后无语音显示"没听清"、引擎出错显示"语音识别失败"、语音不可用显示"语音不可用",约 1.5 秒后自行消失;点按(比如打大写)从不出提示。`SpeechPress` 失败后键交还应用,按住期间的自动重复不再重试。
- 识别草稿与最终结果只在内存和输入上下文中传递,不写任何日志。
- 多引擎(决策 0007,Gateway 配了两个以上语音引擎时):通道和选择卡的事件由 `VoiceController` 处理(见 `../common/README.md` 的"多引擎语音")。选择卡打开时语音插件在输入法之前接管键盘:数字、方向、Tab、Enter、Esc 归选择卡,其余非修饰键吞掉(抬起也吞),修饰键交还应用。这与当前是哪个输入法无关。选择卡的键映射在 `choiceKeyFromKeysym`,这里用 `static_assert` 核对 `FcitxKey_*` 与它用的 X11 keysym 字面值相同。

## 线程和超时

- 所有 gRPC 调用都是**同步**的,每次调用的截止时间是 300 毫秒(`kCallTimeout`)。fcitx5 的主线程在一次按键里最多停这么久。
- 加载时的 `GetCapabilities` 用 2 秒截止时间。超时只让能力状态未知,插件照常加载。
- 同步调用简单,不需要线程间的状态同步;代价是 Gateway 慢的时候每个按键都会多停一次超时。Gateway 在本机,正常是毫秒级。
- 假 Gateway 的脚本延迟上限是 2 秒,所以超时场景的等待也有限。

## 根因:为什么之前是 Module

F0 时插件声明为 `Category=InputMethod` 会段错误(gdb 已确认,见 F0 报告)。根因在 fcitx5 5.1.23 的 `src/lib/fcitx/inputmethodmanager.cpp` 的 `loadDynamicEntries`:

- 对每个非 OnDemand 的 InputMethod 插件,它都执行 `static_cast<InputMethodEngine*>(addonManager_->addon(addonName))`,然后调用虚函数 `listInputMethods()`。
- 普通的 `AddonInstance` 不是 `InputMethodEngine`,这个转换得到的是错误的虚表,调用虚函数时段错误。

修复:插件类派生自 `fcitx::InputMethodEngineV2`(见 `pinyin-engine.h` 的文件头注释),然后在 `inputmethod/pinshuo.conf` 里登记输入法。`newbe-mono/repos/taijie-ime` 的 `DoubaoEngine` 也是这样做的。

## 测试

`pinyin-harness` 在进程内加载真实构建的插件,假输入框(`FakeField`,声明 Preedit、FormattedPreedit、ClientUnfocusCommit,与真实 Wayland 客户端一致)发送按键,假 Gateway 按脚本应答,断言的是 Gateway 收到的请求和输入框的状态。

26 个场景(`run-in-container.sh pinyin` 逐个运行):

| 场景 | 检查的行为 |
| --- | --- |
| `composing` | 字母开始组合;预编辑;每页 5 个候选;标签 1–5;首个候选高亮;字母按虚拟键发送;同一会话 |
| `highlight` | Up/Down 按 Gateway 的 `highlight_in_page` 移动高亮 |
| `paging` | PgDn、PgUp 发 `PinyinKey`(0x22、0x21),高亮到新页;`=`、`-` 发 `PinyinKey`(0xBB、0xBD),Gateway 说未处理时交还应用;不发 `PinyinPage` |
| `space` | 空格发 `PinyinKey`(0x20),不发 `PinyinSelect`;上屏 Gateway 给的高亮项(尼) |
| `space-paged` | 翻到第二页、高亮第二页第二个候选后空格:仍发 `PinyinKey`(0x20),上屏 妮 |
| `digit` | 数字 2 发 `PinyinSelect`,页内下标 1,快照为页的快照;该页没有的数字 5 被吞掉,不发请求;数字从不作为 `PinyinKey` 发送 |
| `partial` | 部分上屏后剩余拼音留在预编辑,候选重新生成;两次空格都发 `PinyinKey`(0x20),不发 `PinyinSelect` |
| `backspace` | BackSpace 交给 Gateway;组合为空后交还应用 |
| `escape` | Esc 发 `PinyinKey`(0x1B),由 Gateway 清空组合;不发 `PinyinReset`;没有组合时交还应用、不发请求 |
| `unhandled` | Gateway 说 `UNHANDLED` 时交还应用、组合不变;没有组合时的无关键、Shift/Control 组合键不发请求;组合中 Tab 发给 Gateway(0x09) |
| `keys` | 按键路由表:没有组合时表里的键都不发请求;组合中每个表内的键都以表定的虚拟键(0x08 到 0xDE)按顺序发给 Gateway;表外的键(F1、Caps Lock、KP_Add)不发 |
| `unavailable` | `CAPABILITY_UNAVAILABLE`:键交还应用,组合丢弃;下一次按键重试,会话不重开 |
| `transport` | `OpenSession` 传输失败:键交还应用;下一次按键重新打开会话 |
| `gateway-down` | 没有服务端(地址有效):插件保持加载,按键交还应用,每次按键在限定时间内返回 |
| `timeout` | Gateway 2 秒后才回答:按键在 300 毫秒截止时交还应用,不显示预编辑 |
| `lost` | `composition_lost`:清空预编辑和候选;之后可继续输入;PgDn 被 Gateway 拒绝(业务错误)时清空组合 |
| `focus-out` | 失焦:`PinyinReset` 后 `CloseSession`;再次获得焦点时开新会话 |
| `app-reset` | 应用重置输入框:`PinyinReset`,会话保留 |
| `destroy` | 输入上下文销毁:`PinyinReset` 后 `CloseSession` |
| `click` | 点击候选窗的第 2 行上屏,与按数字键 2 相同 |
| `enter` | 没有组合时 Enter 原样交还、不发请求;组合中 Enter 发 `PinyinKey`(0x0D),结果上屏则上屏,结果未处理则交还、组合不变 |
| `unknown-session` | `UNKNOWN_SESSION`:按键交还应用,本地组合丢弃;下一次按键重新 `OpenSession`(计数为 2)并正常工作 |
| `lost-composing` | `COMPOSING` 结果带 `composition_lost`:先清空旧预编辑和候选,最终预编辑和候选等于新结果 |
| `switch-im` | 切换到另一个输入法:`PinyinReset` 在前、`CloseSession` 在后(按请求序号断言);切回后开新会话 |
| `log` | 探测序列 `zqxv` 作为预编辑显示,用来确认日志检查不会空转 |
| `invalid-address` | `PINSHUO_GATEWAY_ADDR=localhost:50051` 时插件拒绝加载,日志写出变量名 |

失焦(`focus-out`)和上下文销毁(`destroy`)也按请求序号断言 `PinyinReset` 先于 `CloseSession`。

日志检查没有长度门槛:每个场景里输入框显示过的**每个候选文字和每个预编辑(任意长度)**都不能作为完整字母串出现在日志里。匹配按词边界(前后都不是 ASCII 字母才算出现),所以 fcitx5 自己日志里偶然的子串不误报:`Loaded addon unicode` 里的 `ni` 不算,`pinshuo: preedit ni` 里的 `ni` 算。harness 还自检词边界匹配本身。`log` 场景的 `zqxv` 只是确认检查有内容可查。`load` 的五个模式见 `plugin-load-harness.cpp` 文件头。

**等待都有上限**:gRPC 调用有 300 毫秒截止时间;假服务端的延迟最多 2 秒(代码里钳制);假服务端关闭最多等 3 秒;每个场景进程由 `timeout 120` 限时。测试代码里没有无界的 `wait`/`join`/`recv`。

**变异检查**:在 `scratchpad` 的拷贝里改一处(每个变异一个拷贝),用各自独立的容器构建目录运行全部场景。`CONTROL`(不改动)必须通过(退出码 0)。38 个变异全部被检出(退出码 1 且有场景失败)。变异定义和运行脚本不放进仓库。

| 变异 | 失败的场景 |
| --- | --- |
| M01 空格改为 `PinyinSelect` 第 0 项 | `partial`、`space`、`space-paged` |
| M02 数字选词下标错一位 | `digit` |
| M03 PgUp/PgDn 本地吞掉,不发送 | `keys`、`lost`、`paging`、`space-paged` |
| M04 失焦不关闭会话 | `focus-out`、`switch-im` |
| M05 关闭前不发 `PinyinReset` | `destroy`、`focus-out`、`switch-im` |
| M06 `composition_lost` 不清空预编辑 | `lost` |
| M07 未处理的键被吞掉 | `enter`、`keys`、`lost`、`paging`、`unhandled` |
| M08 传输失败吞掉键 | `lost`、`timeout`、`unavailable`、`unknown-session` |
| M09 候选窗每页 4 个 | `backspace`、`click`、`composing`、`digit`、`enter`、`keys`、`log`、`lost`、`lost-composing`、`paging`、`partial`、`space-paged`、`unhandled`、`unknown-session` |
| M10 地址无效时回落到 `127.0.0.1:50051` | `invalid-address` |
| M11 日志打印候选文字 | 23 个场景(日志检查) |
| M12 截止时间改为一小时 | `timeout` |
| M13 Enter 不发给 Gateway | `enter`、`keys` |
| M14 `UNKNOWN_SESSION` 不清会话 id | `unknown-session` |
| M15 失焦/销毁时先关会话后 `PinyinReset` | `destroy`、`focus-out`、`switch-im` |
| M16 `composition_lost` 在新结果之后才清空 | `lost`、`lost-composing` |
| M17 任意长度预编辑写入日志 | 23 个场景(日志检查) |
| N18 无组合的 Enter 仍发 `PinyinKey` | `enter`、`keys` |
| N19 `UNKNOWN_SESSION` 后不再重开会话 | `focus-out`、`switch-im`、`transport`、`unknown-session` |
| N20 失焦只发 `CloseSession`,不发 `PinyinReset` | `focus-out`、`switch-im` |
| N21 切换输入法不关闭会话 | `focus-out`、`switch-im` |
| N22 日志打印上屏文字 | `click`、`digit`、`partial`、`space`、`space-paged` |
| N23 `composition_lost` 清预编辑但保留候选 | `lost` |
| N24 Esc 本地清空、不发 `PinyinKey` 0x1B | `escape`、`keys` |
| N25 `PinyinSelect` 不带快照 | `digit` |
| N26 只记录两个字母的预编辑(回归,见下) | 18 个场景(日志检查) |
| N27 部分上屏后预编辑不更新 | `enter`、`partial`、`space` |
| H28 假 Gateway 序号固定(测试自身) | `destroy`、`focus-out`、`switch-im` |
| H29 假 Gateway 序号倒序(测试自身) | `destroy`、`focus-out`、`switch-im` |
| P30 空格走 `PinyinSelect`(本轮修正的旧路由) | `partial`、`space`、`space-paged` |
| P31 记录一个字母的预编辑 | 23 个场景(日志检查) |
| P32 记录三个字母的预编辑 | `log`、`partial` |
| P33 Esc 发 `PinyinReset`(旧路由) | `escape`、`keys` |
| P34 单引号不发给 Gateway | `keys` |
| P35 减号不发给 Gateway | `keys`、`paging` |
| P36 Tab 不发给 Gateway | `keys`、`unhandled` |
| P37 小键盘数字不发给 Gateway | `keys` |
| P38 数字 1 到 5 以 `PinyinKey` 发送 | `digit` |

N26 是回归变异:旧的日志检查只查四个字母以上的预编辑,它会漏掉这个两字母的泄露;现在的检查没有长度门槛,必须检出它。P31 是单字母的泄露,同样必须检出。

## 与 taijie-ime 的差异(声明)

- **没有复制 `candidate-paging.h`。** 0003 的复制清单列了它,但翻页和高亮由 Gateway 决定,前端只显示 Gateway 给的一页。复制它会造成两处各自翻页。
- **数字选词用 1–5,不是 1–9。** 这是 Gateway 的规则(`gateway/src/frontend/pinyin.rs`,页大小 5)。`client.proto` 里 `PinyinSelectRequest.index_in_page` 的注释写的是 1–9,这里以 Gateway 的实际行为为准。
- **订阅 `PinyinEvents`,不订阅 `SessionEvents`。** 拼音和语音各用一条流。`composition_lost` 经 `PinyinEvents` 到达,也可能随下一次按键或选词的 `PinyinResult` 送达,前端据此清空组合;候选在后台整合后更新也走 `PinyinEvents`。
- **Enter 发给引擎。** 与台阶和 Gateway 一致,Enter 经 `PinyinKey` 送给 Gateway。
- **空格不走 `PinyinSelect`(对 Gateway 路由的修正)。** 早先的版本把空格发成 `PinyinSelect`,Gateway 把它当成数字键(`SelectKey::Digit`)。现在空格发 `PinyinKey(0x20)`,与 Gateway 的空格键路径一致。
- **PgUp/PgDn 与 `-`/`=` 按 Gateway 的键路径处理(对 Gateway 路由的修正)。** 翻页键发 `PinyinKey(0x21/0x22)`,不调用 `PinyinPage`(键路径会带回 `composition_lost`,`PinyinPage` 不会)。`-` 和 `=` 不是翻页键,发 `PinyinKey(0xBD/0xBB)`,交给 Gateway 决定。
- **Esc 由 Gateway 清空组合(对 Gateway 路由的修正)。** Esc 发 `PinyinKey(0x1B)`,不再发 `PinyinReset`,插件也不在本地清空。
- **组合中的标点、Tab、编辑键、小键盘数字转发给 Gateway(对 Gateway 路由的修正)。** Gateway 对组合中的其余键是"交给引擎",旧版把它们交还应用,是与 Gateway 不一致的地方。
- **表外的键不进 Gateway(声明的范围)。** F1–F12、Caps Lock、小键盘运算符没有虚拟键,交还应用,不发请求。
- **Shift+字母交还应用。** Gateway 把修饰键视为 `UNHANDLED`。所以用 Shift 打出的大写字母不进入拼音组合。
- **每次按键一次调用,没有退避。** Gateway 不可用时每个按键最多多停 300 毫秒,之后交还应用;不做后台重连。
- **`voice` 目标仍是 F2 的。** 按键映射里还没有右 Alt 热键。

## 给 F2(语音)的接入点

- `PinyinEngine::keyEvent` 是唯一的按键入口。语音的热键(右 Alt)应在这里分流。拼音组合和语音会话互斥,Gateway 用 `CLIENT_ERROR_CODE_PINYIN_COMPOSING` 和 `SPEECH_IN_PROGRESS` 拒绝对方。
- `pinyin-client.*` 只有拼音的调用。语音调用按同样的形式(同步、300 毫秒截止时间、错误映射到 `CallResult`)加在同一个类上。
- `pinyin-harness.cpp` 的 `FakeField`、`press` 可以直接用于语音场景。`fake-gateway.*` 的语音 RPC 目前没有脚本,F2 按需要加。
- 语音的 `voice` 目标在 `run-in-container.sh` 的 `case` 里替换退出码 3。

## 容器

镜像 `pinshuo-fcitx5-test` 由 `Containerfile` 构建,`run-in-container.sh` 每次都调用 `podman build`,靠层缓存加速。首次构建要下载 Fedora 包。
测试在 `--network=none` 下运行:只用 unix socket 和回环地址。

安装布局(容器内 `cmake --install` 到临时前缀检查过):`lib64/fcitx5/libpinshuo.so`、`lib64/fcitx5/libpinshuo_core.so`、`share/fcitx5/addon/pinshuo.conf`、`share/fcitx5/inputmethod/pinshuo.conf`。

## 本机安装和重启(KDE Wayland)

`scripts/pinshuo-fcitx5.sh` 把本机的安装和重启做成可重复的步骤:

| 子命令 | 作用 |
| --- | --- |
| `install [--force] [--no-restart]` | 在 Fedora 容器里构建三个库,备份到 `bak-YYYYmmdd-HHMMSS/`(保留最近 5 个),先写 `.new` 再改名替换,检查依赖(缺的 gRPC、protobuf 库从 `/usr/lib64` 补,补不上就回滚),补写 addon 配置,最后重启。库没有变化时什么都不做 |
| `restart` | 检查 Gateway 套接字,把 `PINSHUO_GATEWAY_ADDR` 写进 systemd 用户环境,`fcitx5-remote -e` 退出后由 DBus 激活重新启动,让 KWin 重新拉起 `fcitx5-wayland-launcher`,再检查两个插件和语音键;拼说从 `profile` 里丢了就还原 |
| `install-ui [--force] [--no-restart]` | 在容器里构建界面辅助进程 `pinshuo-ui`(沿用 `frontends/ui` 的镜像和 cargo 缓存),备份到 `~/.local/share/pinshuo/ui/pinshuo-ui.bak-YYYYmmdd-HHMMSS`(保留最近 3 个),替换 `~/.local/share/pinshuo/ui/pinshuo-ui`,把 `PINSHUO_UI_BIN` 写进 systemd 用户环境,重启辅助进程并确认套接字由这个二进制持有。构建结果每次字节不同,所以几乎总会替换并重启 |
| `restart-ui` | 只重启界面辅助进程。fcitx5 的客户端按需连接,下次有语音或候选事件时自动重连 |
| `rollback-ui [文件]` | 换回上一次 `install-ui` 前的二进制,然后重启辅助进程 |
| `status` | 只读:库的哈希、进程、环境、启动器、语音键、辅助进程的二进制和进程是否一致 |
| `rollback [目录]` | 换回上一次 `install` 前的库,然后重启 |

踩过的坑,脚本都已处理:

- 本机生效的是 `~/.local/share/pinshuo/fcitx5/`(`addon/*.conf` 里 `Library=` 是绝对路径),只装 RPM 不会让新代码生效。
- 手动 `fcitx5 -d`、`fcitx5 -r` 起的进程没有 `PINSHUO_GATEWAY_ADDR`,拼说插件加载失败,fcitx5 还会把拼说从 `profile` 里删掉。
- 杀掉 fcitx5 会让 `fcitx5-wayland-launcher` 退出,KWin 不会自己再拉起它。要改 `kwinrc` 的 `InputMethod` 并带通知(`kwriteconfig6 --notify`),否则 Wayland 应用里打不出字。
- 界面辅助进程由 fcitx5 按需拉起(`pinshuo-ui --listen $XDG_RUNTIME_DIR/pinshuo-ui.sock`),命令默认走 `PATH`,会找到 `/usr/bin` 里的 RPM 版。套接字被旧进程占着时,装了新二进制也不会生效。`install-ui` 用 `PINSHUO_UI_BIN` 指向本机二进制,并在重启后检查持有套接字的进程确实是它。
