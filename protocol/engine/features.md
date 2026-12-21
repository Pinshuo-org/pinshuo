# Engine declaration: versions, labels, annotations and features

Backends use `GetCapabilities` to declare what they are and what they can do. The declaration format follows Kubernetes labels and annotations.
A new capability only needs a new key; there is no need to change `engine.proto`, and Gateway and all backends do not need to be upgraded together. See decision [0023](../../docs/decisions/0023-engine-declaration-annotations.md).

## Structure of the declaration

`GetCapabilitiesResponse`:

| Field | Meaning |
| --- | --- |
| `protocol` | `ProtocolVersion{major, minor}`, the protocol version the backend implements |
| `engine_id` | Engine identifier, used for configuration and logs (required) |
| `engine_version` | The backend's own version, free format, only for display and troubleshooting (recommended) |
| `labels` | Identity and classification; short and stable, e.g. `pinshuo.dev/kind: ime` |
| `annotations` | Features and parameters, e.g. `feature.pinshuo.dev/candidate-depth: "1"` |

The declaration stays unchanged for the whole life of a backend process. To change it, restart the backend; the Gateway rereads it after reconnecting.

## Versions

- `protocol.major`: increment only for incompatible changes (changing field numbers, changing semantics, removing an rpc). The Gateway only routes to backends whose `major` equals its own;
  otherwise the backend is recorded as incompatible, is not routed to, and is retried later (the backend may have been upgraded).
- `protocol.minor`: incremented when adding features or optional fields. It is for recording and troubleshooting only, and **does not take part in compatibility checks**.
- What a backend can actually do is given by the features in its annotations, not by `minor`. `minor` answers "which version of the document was this backend written against", while features answer "what can it do now".

Current: `major = 1`, `minor = 5` (1: health check reports resource usage, feature `resource-usage`; 2: batch keys, feature `key-batch`; 3: backend learns on its own, feature `self-learning`; 4: Gateway-wide microphone capture, feature `audio-input`, decision 0045; 5: one id per recognition, feature `utterance-id`, decision 0070).

## Key format

`[prefix/]name`, as in Kubernetes, but **keys must have a prefix**; a key without a prefix is invalid.

- Prefix: a lowercase domain (labels made of `[a-z0-9-]` joined by `.`, each segment at most 63 characters), total length at most 253.
- Name: lowercase letters, digits, `-` and `.`, starting and ending with a letter or digit, at most 63 characters.
- Value: a string, at most 256 bytes. The keys and values of the labels and annotations tables together must not exceed 16 KiB.
- `pinshuo.dev` and `*.pinshuo.dev` are reserved for the project. A backend's own extensions use its own domain as the prefix (for example `vendor.example.com/note`).

Division of reserved prefixes:

| Prefix | Placed in | Meaning |
| --- | --- | --- |
| `pinshuo.dev/` | labels | identity and classification |
| `feature.pinshuo.dev/` | annotations | feature. The value is a **revision number** (positive integer, decimal) |
| `param.pinshuo.dev/` | annotations | parameter of a feature; the value format is set by the corresponding feature |
| `software.pinshuo.dev/` | annotations | information about the IME software driven by the backend itself (version, data version); free text, recorded only |

## Rules for reading a declaration (Gateway and any program that reads declarations)

1. **Unknown keys are always ignored**: no error, and the backend is not rejected. This is the basis of forward compatibility: an old Gateway can connect to a new backend.
2. A feature is only used when its **revision number is the one the reader recognizes**. A different revision is treated as not declared.
3. A missing `protocol` is treated as `major = 0`, i.e. incompatible.
4. Capabilities must not be inferred from `engine_id`, container names or directory names.

## Rules for writing a declaration (backends)

1. Only declare features that are really implemented. Once declared, the corresponding rpc must be implemented and must not return `UNIMPLEMENTED`.
2. For optional features that are not declared, the corresponding rpc returns gRPC `UNIMPLEMENTED` (the Gateway will not call it).
3. Feature dependencies must be satisfied (see the "Requires" column of the table below).
4. Fill in `engine_id` and `engine_version`; the labels must include at least `pinshuo.dev/kind`.
5. In Rust, write the declaration with the builders from `pinshuo_proto`; do not assemble keys by hand:
   `GetCapabilitiesResponse::new(id).with_engine_version(..).with_label(label::KIND, "ime").with_capability(Capability::Pinyin).with_feature(feature::CANDIDATE_DEPTH)`.

## Registered features

Every revision is `1`. The full key name is `feature.pinshuo.dev/<name>`.

| Name | Meaning | Requires | Gated rpcs |
| --- | --- | --- | --- |
| `pinyin` | Pinyin input | | `PinyinKey`, `PinyinSelect`, `PinyinReset` |
| `speech` | Voice input (push to talk) | | `SpeechPress`, `SpeechRelease`, `SpeechPoll`, `SpeechAck`, `SpeechCancel` |
| `exclusive` | Pinyin and voice share one engine; only one session occupies it at a time; a conflict returns `ENGINE_HELD_BY_*` | `pinyin` and `speech` | |
| `speech-level` | Reports the input level while recording | `speech` | `SpeechLevel` |
| `audio-input` | Receives audio that the Gateway captures centrally and pushes via `SpeechAudio` (16 kHz s16le mono), instead of reading the microphone itself; when the backend's own recognition connection fails and is retried, it can use `replay` on the reverse stream to ask for the audio since the key was pressed (decision 0045). Backends that do not declare it keep reading the microphone themselves | `speech` | `SpeechAudio` |
| `utterance-id` | Keeps `SpeechPressRequest.utterance_id` (a GUID the Gateway makes for every press) for the whole segment and echoes it in every `SpeechPollResult.utterance_id`. The Gateway drops a result whose echoed id is not empty and differs from the one it sent, and treats that lane as failed (decision 0070) | `speech` | No new rpc; reads `SpeechPressRequest.utterance_id`, writes `SpeechPollResult.utterance_id` |
| `vocabulary` | Accepts the vocabulary sent down by the Gateway (decision 0008) | `speech` | `SetVocabulary` |
| `candidate-depth` | Accepts candidate depth (decision 0018) | `pinyin` | `PinyinCandidates` |
| `key-batch` | Accepts batch keys: `PinyinKeyRequest.more_keys` (decision 0033) | `pinyin` | No new rpc; reads `PinyinKeyRequest.more_keys` |
| `self-learning` | The backend learns from the user's choices on its own: the Gateway's personal lexicon (decision 0037) does not add scores to candidates it gives on its own, so the same choice is not learned twice by both sides. If not declared, the backend is treated as not learning. The `lexicon_self_learning` list in the Gateway configuration has the same effect | `pinyin` | No new rpc |
| `resource-usage` | Includes `resources` (CPU, memory, process count, data directory size) in the response of `GetHealth`, for display in the tray panel (decision 0026) | | No new rpc; fills `GetHealthResponse.resources` |

| `translation` | A postprocess container (`protocol/postprocess/`, decision 0066) serves the translation instruction of `Complete`. Declared by the container of kind `postprocess`, never by an engine | | No engine rpc; `PostprocessService.Complete` |

At least one of `pinyin`, `speech` or `translation` must be declared.

## Registered parameters

A parameter is a `param.pinshuo.dev/<name>` annotation. It belongs to a feature, and its value format is set by the parameter itself. A reader that does not recognize it, or whose value is malformed, ignores it; the backend is not rejected.

| Name | Belongs to | Value | Meaning |
| --- | --- | --- | --- |
| `pinyin-priority` | `pinyin` | Integer from 0 to 10000; lower means higher priority | When the Gateway auto-registers a backend (`gateway.discover`, decision 0029), it is used to order `pinyin_engines`; the smallest becomes the anchored preferred one. If not written, 100 is used; ties are broken by the alphabetical order of the backend id |
| `speech-priority` | `speech` | Same as above | Same as above, used to order `speech_engines`; the smallest is the preferred one automatically selected when the countdown expires |

Priority only takes effect when the Gateway has no `pinyin_engines` or `speech_engines` written; if a list is written in the configuration, the order of the list is the priority.

## Registered software information

Software information is a `software.pinshuo.dev/<name>` annotation that reports the version of the **IME software driven by the backend**. It differs from `engine_version`: `engine_version` is the version of the adapter program (the backend itself), usually the crate version; the version of the IME software is only read by the backend at startup from the installed program, the package database or the scheme file, and neither the Gateway nor the evaluation programs can know it from outside. The value is free text, **recorded and used for troubleshooting only, and does not take part in compatibility checks**; a reader that does not recognize it or finds it absent ignores it. If the backend cannot obtain it, do not write it; do not write guessed values.

| Name | Value | Meaning |
| --- | --- | --- |
| `version` | Free text, at most 256 bytes | Version of the IME software: the file version of a Windows program (`14.8.0.0`), deb package version, distribution package version (`1.1.18-1.fc45`) |
| `data-version` | Same as above | Version or fingerprint of the data used by the IME: the `version` of a Rime scheme, or the sha256 prefix of a dictionary file |
| `source` | Same as above | How the version was obtained, e.g. `pe-version-info`, `dpkg`, `build-time`, `schema-yaml`, `file-sha256` |

## Registered labels

| Key | Values | Meaning |
| --- | --- | --- |
| `pinshuo.dev/kind` | `ime`, `asr`, `fake`, `postprocess` | IME backend, speech recognition adapter backend, for testing, completion container (`protocol/postprocess/`, decision 0066) |

## How to add a new feature

1. Register the name, meaning, requirements and gated rpcs here. If a new rpc or new message is needed, first change `engine.proto` (only additions, no changes), and increment `protocol.minor` by one.
2. In the `feature` module of `crates/pinshuo-proto/src/declaration.rs`, add the constant and put it in the `KNOWN` table; if needed, add the dependency rule in `validate`.
3. A backend that declares it implements the rpc; the Gateway uses `feature_enabled` to decide whether to call it; `pinshuo-probe` adds a behavior check in `tools/pinshuo-probe/src/checks.rs`.
4. When a feature's usage changes incompatibly, **do not change the meaning of an old revision number**: add a new revision number. Until the Gateway recognizes the new revision, it ignores it, and old backends keep working.

## Validation

`tools/pinshuo-probe` validates a backend against this document; see its [README](../../tools/pinshuo-probe/README.md).
`GetCapabilitiesResponse::validate()` (in `pinshuo-proto`) checks the declaration itself: key and value format, revision numbers, feature dependencies, and spelling under reserved domains.
