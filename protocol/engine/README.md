# Engine protocol

The contract between the Gateway and the backend engines. It decides whether a backend can be replaced, and is the key to the whole architecture. The contract body is [`engine.proto`](engine.proto) (`pinshuo.engine.v1.EngineService`, gRPC). For decisions, see [0002](../../docs/decisions/0002-grpc-transport.md) and [0003](../../docs/decisions/0003-language-backend-layout-and-source.md).

## Problems it solves

- Capability declaration (decision 0023): `GetCapabilities` returns the protocol version (a different `major` means incompatible; `minor` is only recorded), `engine_id`, `engine_version`, and Kubernetes-style
  `labels` and `annotations`. Pinyin, voice, whether the engine is exclusive, input level, vocabulary and candidate depth are all features in the annotations (`feature.pinshuo.dev/<name>`, the value is a revision number).
  Unknown keys are always ignored, and adding a capability only requires registering one key. The format and all registered features are in [`features.md`](features.md).
- Sessions and events: pinyin `PinyinKey`, `PinyinSelect`, `PinyinReset`; voice `SpeechPress`, `SpeechRelease`, `SpeechPoll`, `SpeechAck`, `SpeechCancel`.
- Timeouts and degradation: how the Gateway learns that a backend is slow or failing, and works around it.
- Health check: `GetHealth`, whether the backend container is available. A backend that declares the feature `resource-usage` also carries `resources` in the response (cumulative CPU time, memory, process count, data directory size, obtained by the backend reading its own cgroup). The Gateway converts it and passes it to the tray panel for display through the client protocol (decision 0026).
- Input level: `SpeechLevel`, the volume while recording; only backends that declare the feature `speech-level` need to implement it.
- Utterance id: `SpeechPressRequest.utterance_id` (optional, a GUID the Gateway makes for every press) is echoed in `SpeechPollResult.utterance_id` by backends that declare the feature `utterance-id`; a result that names another recognition is not used (decision 0070).
- Audio input: `SpeechAudio` (bidirectional stream, optional). The Gateway pushes centrally captured microphone audio to backends that declare the feature `audio-input`; a backend can ask in the reverse stream for a resend from a certain offset. The format, offset and buffer conventions are written in the "Audio input" section of `engine.proto`.
- Consumed length of candidates: `CandidateList.consumed_lens` (optional), the number of pinyin letters consumed when each candidate is selected; empty means the whole pre-edit.
  When several pinyin backends coexist, the Gateway uses it to judge whether candidates with the same text are equivalent (decision 0009).
- Vocabulary: `SetVocabulary`. The Gateway sends down the whole table of hotword and term correct forms (`phrases`; an empty table clears it), and the backend uses it to bias recognition. Only backends that declare the feature
  `vocabulary` need to implement it. Replacement of wrong forms is done locally in the Gateway and does not go through this contract (decision 0008).
- Candidate depth: `PinyinCandidates` (optional), read-only, fetches a few deeper pages of the current candidate snapshot; only backends that declare the feature `candidate-depth` need to implement it.
  Once declared, a backend's key result only needs to carry the first page of candidates; the Gateway fetches deeper pages from each lane after a key pause and merges them (decision 0018).
  Contract: it does not change composition state and does not invalidate the snapshot; the front part of the returned candidate table is exactly the same as previously returned, and only appends at the back.

## Constraints

- A backend does not know about other backends, nor about the frontend. It only talks to the Gateway.
- A new backend = a new container + registration in the Gateway configuration, with no change to Gateway code.
- Capabilities follow the backend's declaration; the Gateway does not infer them from names. Whether a declaration is valid is checked with [`tools/pinshuo-probe`](../../tools/pinshuo-probe/README.md).
- Audio does not go through this contract by default: the engine reads the microphone itself, and the Gateway only sends press and release, and receives text and levels. The exception is backends that declare the feature `audio-input` (decision 0045, proposed):
  the Gateway captures the microphone centrally and pushes the session audio to them over the `SpeechAudio` bidirectional stream (it also buffers audio since the key was pressed, which backends ask to get back with `replay` when retrying), and these backends no longer read the microphone themselves.

## Existing wrappers

- `backends/asr`: the recognition service of the Taijie family (`sensevoice`, `funasr`, `azure`, `qwen`). It only declares voice and is not exclusive, so it can recognize at the same time (decision 0007).
- `backends/wanxiang`: Wanxiang. It only declares pinyin and is not exclusive (librime plus the Wanxiang scheme, decision 0010); it can coexist with other pinyin backends via `pinyin_engines` (decision 0009).
- Other instances of `backends/wanxiang`: Rime Ice `rime-ice` and Frost `rime-frost`, using the same image with a different data directory and `--schema` (decision 0031).
- `backends/qingjian`: Qingjian (prototype). It only declares pinyin and is not exclusive; driven by `qingjian-core`, which links the GPL Qingjian Core, so it is a separate workspace and separate image (decision 0031).
- `backends/libime`: prototype of libime (fcitx5's pinyin library, via a C++ thin shell). It only declares pinyin and is not exclusive; it dynamically links the LGPL libime, separate workspace (decision 0031).
- `backends/fake`: for testing; delays and failures can be injected.
