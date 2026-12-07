# Pinshuo Protocol

拼说的四份契约。它们独立于任何一种语言,实现放在各组件目录里。

| 目录 | 双方 | 状态 |
| --- | --- | --- |
| `client/` | 原生前端 ↔ Gateway | 草稿说明 |
| `engine/` | Gateway ↔ 拼音、语音后端 | 草稿说明 |
| `ui/` | 输入法前端 ↔ 界面辅助进程 | `ui.proto` v1 |
| `ingest/` | Gateway → 以后的 Reducer | 预留 |

传输方式提议用 gRPC,契约用 `.proto` 描述,见 [决策 0002](../docs/decisions/0002-grpc-transport.md)。`ingest/` 暂不定。
