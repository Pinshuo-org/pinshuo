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
| 辅助进程 → 前端 | `HelperHello` | 协议版本、版本号、能力(覆盖层、跟随光标、鼠标点选、动画、`locates_system_popup`) |
| | `SceneResult` | 每个 `Scene` 一条:`SHOWN`、`HIDDEN` 或 `FAILED`(含原因) |
| | `CandidatePicked`、`PageRequested`、`CancelRequested` | 鼠标交互。前端转成 `client.proto` 的 `PinyinSelect`、`PinyinPage`、`SpeechCancel` |

## 必须遵守的规则

1. **状态,不是命令。** 每次变化前端都发整份 `Scene`,`seq` 单调递增;辅助进程忽略不大于已处理 `seq` 的 `Scene`。
2. **辅助进程必须回话。** 每个 `Scene` 在 200 毫秒内得到一条 `SceneResult`。前端只有收到 `SHOWN` 才可以收起系统自带候选窗;没收到、收到 `FAILED`、或流断了,前端必须立刻显示系统自带候选窗。
3. **版本。** 双方 `Hello` 的主版本不同,前端关流并退回系统自带候选窗。
4. **坐标。** `Rect` 用全局逻辑像素(设备无关像素),原点在虚拟桌面左上角,y 向下,与 Qt 的 `QScreen::geometry` 同一坐标系;各平台前端自己换算。`Placement.output_name` 非空时,辅助进程以该屏幕为准摆放(layer-shell 的边距是相对屏幕的,必须知道屏幕);为空时按光标所在位置找屏幕。
5. **隐私。** `preedit`、`run_text`、`texts`、`draft`、`final_text` 是输入内容,不得写入日志。

6. **自己定位的辅助进程(`locates_system_popup`)。** Wayland 上前端拿不到全局光标坐标时,辅助进程可以自己找到系统候选窗的位置(KDE:KWin 脚本)。此时前端的 `Placement` 是 `caret_known=false`,**`SHOWN` 不是收起系统候选窗的理由**(定位要靠它),前端继续画系统界面;辅助进程在没有位置时回 `FAILED` 并带 `DISPLAY_FAILURE_CARET_UNKNOWN`。没有报告这个能力的辅助进程,Wayland 上不会收到卡片。

## 已知缺口

- 音量(`VoicePanel.level`):来自 `client.proto` 的 `SessionEvent.speech_level`,后者来自引擎的 `SpeechLevel`。后端不声明 `speech_level` 时没有这类事件,`level` 恒为 0,面板的音量条停在最低。见决策 0006。
- 传输地址:Linux 与 macOS 用 Unix socket,Windows 用命名管道。具体路径和权限由各前端目录写明,这份契约不规定。
