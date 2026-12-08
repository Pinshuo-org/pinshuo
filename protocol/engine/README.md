# 引擎协议

Gateway 与后端引擎之间的契约。它决定后端能不能替换,是整个架构的关键。契约正文是 [`engine.proto`](engine.proto)(`pinshuo.engine.v1.EngineService`,gRPC),决策见 [0002](../../docs/decisions/0002-grpc-transport.md)、[0003](../../docs/decisions/0003-language-backend-layout-and-source.md)。

## 要解决的事

- 能力声明:一个后端是拼音还是语音,是否独占引擎(`engine_exclusive`),能否报告输入电平(`speech_level`)。
- 会话与事件:拼音 `PinyinKey`、`PinyinSelect`、`PinyinReset`;语音 `SpeechPress`、`SpeechRelease`、`SpeechPoll`、`SpeechAck`、`SpeechCancel`。
- 超时与降级:后端慢或失败时,Gateway 如何得知并绕开。
- 健康检查:`GetHealth`,后端容器是否可用。
- 输入电平:`SpeechLevel`,录音中的音量,只有声明了 `speech_level` 的后端才需要实现。

## 约束

- 后端不知道别的后端,也不知道前端。它只和 Gateway 说话。
- 新增后端 = 一个新容器 + 在 Gateway 配置里登记,不改 Gateway 代码。
- 能力以后端的声明为准,Gateway 不按名字推断。
- 音频不经过这份契约:引擎自己读麦克风,Gateway 只发按下、松开,收文字和电平。

## 已有的封装

- `backends/doubao`:豆包。一个后端同时声明拼音和语音,引擎互斥。
- `backends/asr`:台阶一族的识别服务(`local`、`funasr`、`azure`、`xunfei`、`qwen`),只声明语音,不声明独占,可以同时识别(决策 0007)。
- `backends/fake`:测试用,可注入延迟与失败。
