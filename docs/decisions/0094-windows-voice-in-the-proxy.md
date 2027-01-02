# 0094 Voice on Windows: the proxy records, the DLL reports the voice key

Status: Proposed (2027-01-01). Tested on Linux and, with synthetic audio, on real Windows (the voice acceptance record in `frontends/tsf/README.md`). Supplements ADR 0015, 0045 and 0085.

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

8. Windows takes Alt+Esc and Ctrl+Esc before TSF or a thread hook sees them. While a modifier voice key is held, the DLL installs a low-level keyboard hook that swallows Esc and cancels; it is removed on release.
9. A letter the DLL already claimed in `OnTestKeyDown` and the backend then cannot take is committed by the proxy, so that a missing Gateway does not lose typing.

## Alternatives

- Record in the DLL. It would need a thread in every host process and would not work in AppContainer.
- A low-level keyboard hook in the proxy for the voice key. It sees every key the user types. TSF did not deliver Alt in Notepad, and a hook on the application's own thread was enough for that. The low-level hook is used only for Esc, only while the key is held.
- Windows' own speech recognition. It would be a second recognition path with different behaviour from the other platforms.

## Not done

- Applications other than Notepad and Edge, AppContainer among them.
- Continuous dictation (ADR 0078) and `voice-suffix-blacklist` (the proxy is not told the program name) are not supported.
- The proxy handles a press on its main loop. With a Gateway that hangs, a press can hold the loop for a few seconds and the next key may pass the DLL's 2500 ms limit; that key then goes to the application.
- `pinshuo-install.ps1 -Voice` does not mount the vocabulary directory.
