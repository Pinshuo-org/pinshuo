# 0094 Voice on Windows: the proxy records, the DLL reports the voice key

Status: Proposed (2027-01-01). Tested on Linux and cross-compiled; not run on real Windows. Supplements ADR 0015, 0045 and 0085.

## Context

The Windows frontend had pinyin only. The DLL is loaded into every application, starts no threads and depends only on system libraries, and Store apps it runs in have no microphone. The proxy is an ordinary user process that already talks to the Gateway. The Gateway runs in a container and cannot reach the Windows microphone either, which is the situation ADR 0085 solved on macOS by uploading the audio.

## Decision

1. The proxy records (waveIn, 16 kHz, 16-bit, mono) and uploads with `SpeechPressRequest.client_audio` and `SpeechAudioUpload`.
2. The proxy runs the frontend core's `VoiceController`, the same one Linux and macOS use, so status, errors, multi-engine merging and the choice card behave alike. The voice session is separate from the pinyin session.
3. The DLL only reports voice key down, up and cancel, without waiting for a reply, and draws what the proxy pushes back: the status or choice preedit and the commit. The UI helper draws the voice panel when it is available.
4. The two sides announce voice support with an optional trailing field in `Hello` and `HelloAck`. An old DLL with a new proxy, and the reverse, keep typing pinyin.
5. The voice key is right Alt by default (`voice-key` in the settings directory). The key still goes to the application. The DLL sends an unassigned virtual key (`0xE8`) so that releasing Alt does not activate the menu bar. Ctrl+Alt, which is how AltGr arrives, is not the voice key. A lost release is found by asking `GetAsyncKeyState` from the timer that already polls the proxy.
6. Nothing is recorded in a password or PIN field, and no text is committed into one.
7. For tests, a WAV file can stand in for the microphone: the file `voice-test-wav` in the settings directory, or `PINSHUO_VOICE_TEST_WAV`. It is off by default and is fed at real speed through the same upload path.

## Alternatives

- Record in the DLL. It would need a thread in every host process and would not work in AppContainer.
- A low-level keyboard hook in the proxy for the voice key. It sees every key the user types. Kept as the fallback if TSF turns out not to deliver Alt in real applications.
- Windows' own speech recognition. It would be a second recognition path with different behaviour from the other platforms.

## Not done

- Nothing has run on real Windows: whether TSF delivers Alt to the key sink in every host, whether the mask key stops the menu bar, microphone capture and permission, the helper's voice panel, AppContainer.
- Continuous dictation (ADR 0078) and `voice-suffix-blacklist` (the proxy is not told the program name) are not supported.
- The proxy handles a press on its main loop. With a Gateway that hangs, a press can hold the loop for a few seconds and the next key may pass the DLL's 2500 ms limit; that key then goes to the application.
- `pinshuo-install.ps1 -Voice` does not mount the vocabulary directory.
