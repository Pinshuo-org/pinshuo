# 界面协议

输入法前端与界面辅助进程之间的契约。契约正文是 [`ui.proto`](ui.proto)(包 `pinshuo.ui.v1`),决策见 [0005](../../docs/decisions/0005-ui-qt-quick-helper-process.md) 和 [0006](../../docs/decisions/0006-ui-helper-rust-and-ui-protocol.md)。

## 谁和谁说话

```
前端(fcitx5 / IBus / TSF 代理 / macOS)
   │  client.proto(gRPC)           ↕  ui.proto(gRPC 双向流,本机)
   ▼                                 ▼
Gateway                         界面辅助进程(Rust + Qt Quick)
```

- 辅助进程是服务端,前端是客户端。前端拉起辅助进程,经本机地址连接,只开一条双向流 `UiService.Session`。
- 辅助进程不连 Gateway,也不处理按键。它只显示前端发来的 `Scene`。
- 候选页(`CandidatePage`)、语音阶段(`SpeechPhase`)、能力状态(`CapabilityStatus`)直接复用 `client.proto` 的类型。

## 消息

| 方向 | 消息 | 作用 |
| --- | --- | --- |
| 前端 → 辅助进程 | `FrontendHello` | 流上第一条。协议版本、前端标识、平台 |
| | `Scene` | 界面此刻应有的完整状态:候选卡片、语音面板、状态提示。面板缺席就是隐藏 |
| | `Placement` | 光标矩形和屏幕。随光标高频更新 |
| | `Appearance` | 用户的外观设置,只传覆盖项,其余由辅助进程读系统 |
| | `Toolbar` | 悬浮工具栏的状态:输入法是否处于活动(`active`)、角标、忙碌文字。不受 `Scene` 的 `seq` 和 `SceneResult` 约束 |
| | `OpenSettings` | 请求打开设置面板,可带页面 id(`voice`、`pinyin`、`vocabulary`、`maintenance`、`toolbar`、`shortcuts`、`general`) |
| | `ServiceOverview` | 托盘显示的服务状态:前端与 Gateway 的连接(`gateway`)、各能力、各后端。全量,不受 `Scene` 约束 |
| 辅助进程 → 前端 | `HelperHello` | 协议版本、版本号、能力(覆盖层、跟随光标、鼠标点选、动画、`locates_system_popup`、`toolbar`、`settings_panel`、`tray`) |
| | `SceneResult` | 每个 `Scene` 一条:`SHOWN`、`HIDDEN` 或 `FAILED`(含原因) |
| | `CandidatePicked`、`PageRequested`、`CancelRequested` | 鼠标交互。前端转成 `client.proto` 的 `PinyinSelect`、`PinyinPage`、`SpeechCancel` |
| | `SegmentPicked` | 鼠标点了候选卡分段条的一段(流式分段输入,决策 0021)。前端把光标移到那一段 |

## 必须遵守的规则

1. **状态,不是命令。** 每次变化前端都发整份 `Scene`,`seq` 单调递增;辅助进程忽略不大于已处理 `seq` 的 `Scene`。
2. **辅助进程必须回话。** 每个 `Scene` 在 200 毫秒内得到一条 `SceneResult`。前端只有收到 `SHOWN` 才可以收起系统自带候选窗;没收到、收到 `FAILED`、或流断了,前端必须立刻显示系统自带候选窗。
3. **版本。** 双方 `Hello` 的主版本不同,前端关流并退回系统自带候选窗。
4. **坐标。** `Rect` 用全局逻辑像素(设备无关像素),原点在虚拟桌面左上角,y 向下,与 Qt 的 `QScreen::geometry` 同一坐标系;各平台前端自己换算。`Placement.output_name` 非空时,辅助进程以该屏幕为准摆放(layer-shell 的边距是相对屏幕的,必须知道屏幕);为空时按光标所在位置找屏幕。
5. **隐私。** `preedit`、`run_text`、`texts`、`draft`、`final_text` 是输入内容,不得写入日志。

6. **自己定位的辅助进程(`locates_system_popup`)。** Wayland 上前端拿不到全局光标坐标时,辅助进程可以自己找到系统候选窗的位置(KDE:KWin 脚本)。此时前端的 `Placement` 是 `caret_known=false`,**`SHOWN` 不是收起系统候选窗的理由**(定位要靠它),前端继续画系统界面;辅助进程在没有位置时回 `FAILED` 并带 `DISPLAY_FAILURE_CARET_UNKNOWN`。没有报告这个能力的辅助进程,Wayland 上不会收到卡片。
7. **悬浮工具栏与设置入口(`Toolbar`、`OpenSettings`,v1 内可选的新增)。** 它们不是 `Scene`:没有 `seq`,辅助进程不回 `SceneResult`,也没有 200 毫秒规则,没有它们输入照常。
   - 前端只在 Hello 里读到 `toolbar` / `settings_panel` 为真时才发对应消息;辅助进程不报告就不发。
   - `Toolbar.active` 表示"拼说是当前输入法"。前端每次连上辅助进程后都要重发当前状态(此刻没有处于活动的输入法就不发);断流后不假设辅助进程还记得。
   - 是否真的显示还看用户设置(设置面板里的"显示悬浮工具栏",工具栏上的关闭钮写同一项),这个设置属于辅助进程,前端不读也不改。
   - 多个输入上下文同时订阅时,只要有一个处于活动就算活动。fcitx5 在每次焦点切换时都会先停用再启用,所以辅助进程应当对 `active=false` 做短暂的去抖,避免工具栏在换焦点时闪一下,也避免用户点设置窗口时工具栏消失;IBus 用启用/停用,没有这个问题。
   - `OpenSettings` 是一次性请求:连着时立即发;没连着时前端先拉起辅助进程,连上后补发;连不上或辅助进程不支持就丢弃,不会过一会儿再冒出一个设置窗口。
   - 没有覆盖层(`overlay=false`)的辅助进程会被前端拒绝连接,所以这种辅助进程下没有工具栏也没有设置入口。
8. **托盘状态(`ServiceOverview`,v1 内可选的新增)。** 辅助进程不连 Gateway,托盘里的"Gateway 是否在线、各后端是否在跑"由前端从 Gateway 的 `WatchStatus` 流(`client.proto`)取得后整理发来。`ServiceOverview.export`(字段 5,决策 0049)原样转交 Gateway 的决策导出缓冲占用,没有就不带,托盘和面板在 Gateway 那一行显示。
   - 前端只在 Hello 里读到 `tray` 为真时才发;每次连上辅助进程后重发当前状态。没有 `Scene` 的 `seq`,不回话,没有 200 毫秒规则。
   - `gateway` 是三态:`CONNECTED`(流在读,`capabilities` 和 `backends` 新鲜)、`UNREACHABLE`(连不上或流中断,前端在重连;此时 `capabilities` 和 `backends` 必须当作未知,不显示旧数据)、`UNSPECIFIED`(前端还没试过)。
   - 前端流断开(前端退出或崩溃)时,辅助进程自己把托盘标成"前端未连接"(此时它也不知道 Gateway 的情况)。所以"Gateway 不在线"和"前端不在线"是两种不同的显示。
   - `tray` 为真只表示辅助进程实现了它;桌面没有系统托盘时辅助进程什么也不画,输入不受影响。

## 分段条(`CandidateCard.segments`,决策 0021)

流式分段输入时,前端在 `CandidateCard.segments`(字段 6,可选重复字段)里按输入顺序给出每一段:`text`(已有解析结果的段是选中的文字,否则是拼音字母)、`resolved`、`focused`(光标所在的段,至多一个;候选页是它的)。辅助进程在预编辑那一行画成一排可点的段。为空就是同步组合,卡片画法和点击穿透都与以前一样。

- 点一段发 `SegmentPicked{scene_seq, index}`,`index` 是 `segments` 的下标(辅助进程不截断,太长就横向滚动);点一个候选发 `CandidatePicked{scene_seq, index_in_page, snapshot}`。`scene_seq` 是画着它的那个 `Scene` 的 `seq`,`snapshot` 是该页 `CandidatePage.snapshot`。前端丢掉不是最新 `Scene` 的点选和快照对不上的候选点选。
- 窗口只在卡片带分段条时接收鼠标(`HelperFeatures.segment_pick`),并保持不接受键盘焦点,不会抢走应用的输入焦点。前端读到 `segment_pick` 为假(老的辅助进程)时分段条照样发,只是点不了,键盘不受影响。
- `text` 是输入内容,不得写入日志。

## 识别中点通道(`HelperMessage.lane_picked`,决策 0028)

多引擎语音在选择卡出现之前画的是通道视图(`VoicePanel.lanes`)。其中一路已有文字时,点它发 `LanePicked{scene_seq, index}`,`index` 与 `lanes` 同序;前端转成 `SpeechChoose`(`PICK_LANE`),立即选用这一路此刻的文字。

- 窗口在通道视图里至少有一路有文字时接收鼠标(仍不接受键盘焦点),全都没有文字时点击穿透。没有文字、失败或没有听到的通道行点不了。
- 前端只认画着通道视图的 `Scene` 的点击,过期的 `scene_seq` 丢掉;选择卡出现之后点击走 `ChoicePicked`。
- `mouse_pick` 为假的辅助进程不能点通道,前端行为不变。

## 选中率条(`VoicePanel.record`)

`VoicePanel.record`(字段 8,可选)是近 90 天每个引擎被人选中的次数,类型就是 `client.proto` 的 `EngineRecord`(`engine_id`、`picks`、`won`)。
前端把最近一次 `SpeechLanes.record` / `SpeechChoice.record` 原样放进通道视图和选择卡的 Scene(选择卡没带就沿用通道带来的);
为空(没有历史、单引擎、Gateway 关了记录)就不画这一条。`picks` 为 0 的引擎显示"无记录",不显示 0%。只有次数,没有文字。

## 已知缺口

- 音量(`VoicePanel.level`):来自 `client.proto` 的 `SessionEvent.speech_level`,后者来自引擎的 `SpeechLevel`。后端不声明特性 `feature.pinshuo.dev/speech-level` 时没有这类事件,`level` 恒为 0,面板的音量条停在最低。见决策 0006。
- 传输地址:Linux 与 macOS 用 Unix socket,Windows 用命名管道。具体路径和权限由各前端目录写明,这份契约不规定。
