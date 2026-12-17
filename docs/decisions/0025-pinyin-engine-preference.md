# 0025 拼音后端的偏好:设置面板里动态启用、禁用,照搬语音

状态:已接受(2026-12-10)。补充 0009(多拼音后端),与 0007 的"语音引擎偏好"对应,不推翻它们。

## 背景

语音引擎早就能在设置面板里开关:前端每次按住语音键重读 `speech-engines`(或 `PINSHUO_SPEECH_ENGINES`),经 `SpeechPressRequest.speech_engines` 告诉 Gateway,Gateway 取它与配置里 `speech_engines` 的交集。拼音没有对应的东西:`pinyin_engines` 只在启动时读一次,哪个后端参与是配置文件说了算,想关掉一个要改配置并重启 Gateway。

## 决定

1. **完全照搬语音。** 偏好只是"这一次想用哪些",配置仍是上限;改偏好不重启任何进程。
2. **契约:`PinyinKeyRequest.pinyin_engines`(字段 4)、`PinyinResolveRequest.pinyin_engines`(字段 6),都是新增、可选的 `repeated string`。** 前端每个按键都带当前偏好;同步组合里 Gateway 只在一段组合的第一个按键上采纳它(`SessionState.pinyin_prefer`),组合中途换偏好不改这一段,下一段组合才生效。分段输入(决策 0021)的每个解析请求各自带偏好、各自生效。
3. **Gateway 的选取规则(`pinyin_multi::choose_lanes`),在语音的 `speech_multi::select` 上加一条:**
   - 偏好为空:配置里全部连得上的拼音后端。
   - 取配置与偏好的交集,保持配置顺序(即优先级,锚定仍是交集里第一个连得上的)。未知 id 不报错,只是不参与。
   - 交集为空时忽略偏好(与语音相同)。
   - **与语音不同:** 交集里的后端一个都连不上、而别的后端连得上时,也忽略偏好。语音是"按一下说一段",打不出来可以再说;拼音挡住就是打不了字,所以宁可用被关掉的后端,也不让输入中断。
   - 被关掉的后端不进候选页的 `lanes`(2026-12-16 修订:原先记为"未参与",和已退出的一路画得一样,卡片上 11 路里只有 3 路可用时,8 个灰色占位挤占列和芯片,看起来像只有两路在工作)。`lanes` 只含偏好选出的后端,加上偏好被忽略时实际参与的;选中的后端连不上或中途退出,仍在 `lanes` 里记为已退出。语音的通道本来就只含选出的引擎,两边一致。不动 `sources`。
4. **配置仍是上限,也仍是多后端的前提。** `pinyin_engines` 没写两个以上时(单后端路径,决策 0009 第 9 条),偏好被忽略;偏好里没在 `pinyin_engines` 里的 id 不会让后端参与。这和语音的"没配置的引擎打开了也不会出现"一致。
5. **前端核心:`frontends/core/src/pinyin_engines.rs`。** 来源 `PINSHUO_PINYIN_ENGINES`(非空优先),否则 `~/.config/pinshuo/pinyin-engines`;写法同 `speech-engines`(`,`、`+`、空白分隔),没有旧名字要改。fcitx5、IBus 共用;Windows 的 TSF 代理这一期不读它(没有配置目录约定),偏好为空,行为与以前相同。
6. **设置面板:拼音输入页新增"拼音引擎"组。** 开关来自前端发给辅助进程的 `ServiceOverview` 里声明了拼音能力的后端(按 Gateway 的顺序,与语音开关同一机制,`apply_overview`);Gateway 断开保留最后一次的列表,一次也没收到过就用固定的四个(`doubao`、`sogou`、`wanxiang`、`xunfei`)。至少留一个;环境变量设着时开关只显示它,不写文件。开关写 `pinyin-engines`,按面板显示的顺序,不在面板上的 id 保留在后面。

## 后果

- 放弃了:运行中热重载 `gateway.toml`(增删后端、改 `pinyin_engines`)。这一期的"动态"指在配置已登记的后端范围内,开关随时生效。
- 要付出:每个按键多读一次很小的偏好文件(语音是每次按下读一次)。
- 关掉的后端不再被问,也就不再计入慢路淘汰(决策 0021 第 10 条)和读深;它的会话状态在组合开始前不会被重置,但它也没有加入过组合,不会残留。
- 验证:`gateway/tests/client_multi_pinyin.rs`(偏好排除一个后端、未知偏好被忽略)、`pinyin_multi.rs` 的 `prefer_tests`(选取规则)、`frontends/core/src/pinyin_engines.rs` 和设置面板的单元测试。没有用真实的多个拼音引擎测过。
