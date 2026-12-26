# 0078 Release-key continuous recording: tap to start, pauses split sentences, each one is committed at once, tap to end

Status: Accepted (2026-12-26). Item 4 is superseded by ADR 0079 (a silence timeout also ends it). From the owner's request to dictate without holding a key. Extends ADR 0004 and 0045; hold to speak stays the default and is unchanged. Linux frontends only (fcitx5 and IBus).

## Context

Voice input so far is push to talk: the recording is exactly as long as the key is held, and one press gives one result, with a choice card when engines disagree. Long dictation needs the key held for minutes, and the result arrives only at the end.

## Decision

1. **Two ways to record.** The setting `voice-key-mode` is `hold` (default) or `toggle`. Ctrl with the voice key starts continuous recording in either mode. A tap is a press and release with no other key in between, so a voice key that is also a modifier does not fire inside a chord. While recording, any tap of the voice key ends it, with or without Ctrl.
2. **The Gateway splits sentences.** `SpeechPressRequest.continuous` keeps one capture open until `SpeechRelease`. An energy detector (`gateway/src/vad.rs`) cuts it at pauses (`speech_dictation_pause_ms`, default 900) and at 30 s. Silence reaches no engine. Sentences are recognised one at a time, in spoken order, while capture goes on. Only engines that declare `audio-input` take part, because the others read the microphone themselves and cannot be given a buffered sentence.
3. **No choice card.** Each sentence takes the item the choice card would have highlighted (most votes, then the 90-day pick rate, then engine order).
4. **Only the user ends it.** Pauses never do. The Gateway ends it when capture or the connection fails, and the frontend then switches itself off and says so.
5. **The frontend owns one dictation per process** (`frontends/core/src/dictation.rs`), with its own Gateway session, so pinyin typing in any field is unaffected. Each sentence goes into whichever field has focus when it arrives. In a password or other sensitive field the recording stops and nothing is committed, and both resume when another field gets focus. While pinyin is composing, sentences wait.
6. **The voice suffix is appended once, when the dictation ends.** After every sentence it would be noise.
7. **The panel stays up** and shows standing by, hearing, finishing or paused (`VoicePanel.dictation`).
8. **Keys.** Esc and typing go to the application. Double tap (reopen the last choice card) does not exist in toggle mode.
9. **IBus now reports password and private fields** (`set_content_type`), so hold to speak is refused there too, as ADR 0037 intends.

## Consequences

- The microphone stays open for as long as the dictation lasts, and every sentence is sent to every selected engine, including online ones. The panel is the only sign that it is still on.
- With `deploy/pinshuo.sh`, the local speech containers, Doubao included, take pushed audio only when `PINSHUO_AUDIO_INPUT=1` is set; without it they stay out of continuous recording.
- Sentences cut at a pause are recognised without the previous sentence as context.
- A noisy room can hold the detector open until the 30 s limit.
- If focus moves to something that is not a text field, recognised sentences are held. After the dictation ends they are dropped if no field takes them within 30 s. The voice key only works where the input method receives keys, so ending from elsewhere takes the panel's close button.
- In IBus, switching to another input method ends the dictation.

## Alternatives

- **Silence ends the recording.** Rejected by the owner: it goes on until the key is tapped again.
- **Stage the text and confirm with Enter at the end.** Rejected by the owner in favour of committing each sentence as it comes.
- **Sentence splitting in the frontend or in each engine.** The Gateway already captures the audio (ADR 0045), so one detector serves every engine and frontend.
