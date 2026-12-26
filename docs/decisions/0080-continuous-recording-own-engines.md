# 0080 Continuous recording can use its own speech engines

Status: Accepted (2026-12-26). From the owner's request to pick different providers for the two voice modes. Extends ADR 0078.

## Context

`speech-engines` chooses the engines for voice input, and both hold to speak and continuous recording read it. The two are used differently: one press gives one result and may show a choice card, while continuous recording sends every sentence to every selected engine and picks a result by itself.

## Decision

1. **A second list, `speech-engines-continuous`** (environment variable `PINSHUO_SPEECH_ENGINES_CONTINUOUS`), same format as `speech-engines`. It applies to continuous recording only, however it was started (`voice-key-mode = toggle` or Ctrl with the voice key).
2. **Unset means follow.** Without it, continuous recording uses the `speech-engines` preference, as before. When set, it wins over `speech-engines` and `PINSHUO_SPEECH_ENGINES`.
3. **The frontend picks the list** and sends it in `SpeechPress`. The Gateway and the contract are unchanged.
4. **The settings panel** has a second group of engine switches, 短按录音引擎. Its first switch gives continuous recording its own list or removes it.

## Consequences

- The Gateway's existing rules apply: continuous recording takes only engines that declare `audio-input`, and a list with none of them falls back to all of those.
- A Gateway with a single speech engine ignores both lists.

## Alternatives

- **One setting per mode, neither inheriting.** Rejected: an existing `speech-engines` preference would stop applying to continuous recording.
