# 0085 Voice on macOS: the input method records and sends the audio to the Gateway

Status: Proposed (2026-12-29). Supplements ADR 0045 (audio pushed by the Gateway) and ADR 0074 (macOS frontend), which left voice out until host-side capture had a decision.

## Context

On Linux the Gateway container reads the host's PulseAudio or PipeWire socket. On a Mac the containers run in a virtual machine that has no access to the microphone, so the Gateway cannot capture anything. macOS also grants microphone access to an application bundle, after asking the person.

## Decision

1. **The input method process records.** It opens the default input device with an AudioQueue (16 kHz, 16-bit, mono) only while the voice key is held.
2. **The audio goes to the Gateway over the client protocol.** `SpeechPressRequest.client_audio` says the client brings the audio, and the new client-streaming RPC `SpeechAudioUpload` carries it. The Gateway captures nothing for that press and feeds the engines from the same buffer that dictation uses. Only engines that declare `audio-input` take part. The engine protocol does not change.
3. **Recording starts before the press,** so speech during engine start-up is kept. On release the client stops the microphone, finishes the upload (waiting at most 1.5 s) and then sends `SpeechRelease`.
4. **The voice key is read from `flagsChanged` events.** The default is right Option, and the `voice-key` setting changes it. A key typed while it is held cancels the recording and goes to the application.
5. **Listening and recognizing states are drawn by the voice panel** of the UI helper when it is installed, and as marked text otherwise.
6. **The engine is local SenseVoice** in a container. The image is built on the Mac because no arm64 image is published.

## Alternatives

- A helper program on the Mac that serves a PulseAudio socket to the virtual machine: one more program to install and keep running, and the permission prompt would name it instead of Pinshuo.
- Running the Gateway natively on macOS: the Gateway uses Linux-only calls, and this would change how the Mac is deployed (ADR 0074).

## Consequences

- A Gateway without this change ignores `client_audio` and rejects the upload as unimplemented, so voice on macOS needs a matching Gateway.
- Audio passes through loopback TCP and the runtime's port forwarder. Nothing new is written to disk, and audio retention follows the existing setting.
- One microphone path more to maintain. The microphone setting of ADR 0083 does not apply: macOS uses the system default input.
- With one local engine there is nothing to compare on macOS; the choice card has not been tried there.
- Not verified yet: the permission prompt for an input method and recording with a real microphone.
