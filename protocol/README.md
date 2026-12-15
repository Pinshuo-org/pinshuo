# Pinshuo Protocol

拼说的五份契约。它们独立于任何一种语言,实现放在各组件目录里。

| 目录 | 双方 | 状态 |
| --- | --- | --- |
| `client/` | 原生前端 ↔ Gateway | 草稿说明 |
| `engine/` | Gateway ↔ 拼音、语音后端 | 草稿说明 |
| `ui/` | 输入法前端 ↔ 界面辅助进程 | `ui.proto` v1 |
| `admin/` | 命令行等管理工具 ↔ Gateway | `admin.proto` v1(决策 0041;目前只有个人拼音词库) |
| `ingest/` | Gateway → 以后的 Reducer | 预留 |

传输方式提议用 gRPC,契约用 `.proto` 描述,见 [决策 0002](../docs/decisions/0002-grpc-transport.md)。`ingest/` 暂不定。

## 多引擎语音(决策 0007)

- `client/client.proto`:`SpeechChoose` RPC,`SessionEvent` 的 `speech_lanes`(各路状态与文字)和 `speech_choice`(选择卡);只在 Gateway 配置了多个语音引擎时出现。
- `ui/ui.proto`:`VoicePanel.lanes`(每路一条,含电平)和 `VoicePanel.choice`(选择卡),`HelperMessage.choice_picked`(辅助进程里用鼠标点选)。
- 新增字段都是可选的,没有复用字段号;旧的前端和辅助进程不认识它们也照常工作。
