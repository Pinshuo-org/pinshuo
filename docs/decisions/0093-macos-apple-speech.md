# 0093 Apple's recognizer on macOS as one more speech engine

Status: Proposed (2027-01-01, a trial). Supplements ADR 0007 (several engines), 0045 and 0085.

## Context

Apple ships an on-device recognizer in macOS 26 that needs no model in the package. The Gateway runs elsewhere and cannot call it, but the Mac already records the audio (ADR 0085). The user wants to compare it with the other engines and pick, not to replace them.

Measured on 888 synthetic mixed Chinese and English clips (`tools/vocab-corpus`, one Mac): `SpeechTranscriber` had a 11.2% character error rate, `DictationTranscriber` with the hotword list 16.9%, and TinyASR with hotwords 6.7%.

## Decision

1. A frontend may recognise lanes of its own: `SpeechPressRequest.client_engines` declares them (only with `client_audio`), and `SpeechClientResult` delivers each one's text after `SpeechRelease`.
2. The Gateway adds them after the configured engines, so a configured engine wins a tie. It presses and polls nothing for them. Their text goes through exact vocabulary correction, fuzzy correction with the other lanes as peers, and the choice card like any other. The straggler wait and the final timeout apply. The lane has its own cell in the selection-rate bar, and its history weighs its vote as for any engine.
3. The Gateway must be running several speech engines (`speech_engines`); with a single engine the lane is ignored. At least one configured engine must start; the lane cannot carry an utterance alone.
4. On macOS the setting `mac-voice-engine` (a file in the settings directory) set to `apple` adds the lane `apple`. It is read on every press.
5. The input method keeps the audio in memory and pipes it to `pinshuo-apple-speech`, a small Swift program inside the bundle, which prints the text. It uses `SpeechTranscriber` with `zh-CN`. Nothing of the audio or the text is written or logged by the Mac side.

## Alternatives

- Replace the Gateway path with Apple on the Mac. Built first and dropped: the user wants to choose between results.
- Serve Apple's recognizer to the Gateway as an engine backend: the Mac would have to listen on the network.

## Not done

- No live draft from Apple while speaking.
- No command line switch. The settings panel has one on macOS only (engine group, `苹果识别（本机）`), which writes `apple` or `off` to the file.

## Not verified

- A real microphone through the installed input method, against a Gateway with this change.
- The first download of Apple's language model on a Mac that does not have it.
