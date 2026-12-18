# Pinshuo Protocol

The five contracts of Pinshuo. They are independent of any language; implementations live in the component directories.

| Directory | Between | Status |
| --- | --- | --- |
| `client/` | Native frontend ↔ Gateway | Draft description |
| `engine/` | Gateway ↔ pinyin and voice backends | Draft description |
| `ui/` | IME frontend ↔ UI helper process | `ui.proto` v1 |
| `admin/` | Management tools such as the command line ↔ Gateway | `admin.proto` v1 (decision 0041; currently only the personal pinyin lexicon) |
| `ingest/` | Gateway → future Reducer | Reserved |

The transport is proposed to be gRPC, with contracts described in `.proto`; see [decision 0002](../docs/decisions/0002-grpc-transport.md). The `ingest/` contract is not yet fixed.

## Multi-engine speech (decision 0007)

- `client/client.proto`: the `SpeechChoose` RPC, and `SessionEvent`'s `speech_lanes` (status and text per lane) and `speech_choice` (choice card); they only appear when the Gateway is configured with more than one speech engine.
- `ui/ui.proto`: `VoicePanel.lanes` (one per lane, including the level) and `VoicePanel.choice` (choice card), and `HelperMessage.choice_picked` (mouse selection in the helper process).
- New fields are all optional, and field numbers are not reused; old frontends and helper processes that do not recognize them keep working.
