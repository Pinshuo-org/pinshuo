# 0081 More keys end a continuous recording; Return is one of them

Status: Accepted (2026-12-26). From the owner's request. Changes item 8 of ADR 0078; the rest of 0078 stands.

## Context

A continuous recording ends by a tap of the voice key, the panel's close button or the silence timeout (0079). People often press Return when they finish a message.

## Decision

1. **The voice key always stops.** The setting `voice-stop-keys` lists the further keys as X11 key names, default `Return`. It holds at most nine, so there are ten stop keys counting the voice key. `none` leaves only the voice key. `Return` includes the keypad's Enter.
2. **A stop key is kept from the application.** Return in a chat window would otherwise send the message before the last sentence has arrived.
3. **An ordinary key stops when pressed**; its repeats and release are kept too. A modifier (e.g. `Shift_R`) stops on a tap, like the voice key.
4. **A stop key is left alone** when another modifier is held (Shift+Return, Ctrl+Return), when the focused field is sensitive (the recording is paused there, and Return submits the password), while Pinshuo is composing pinyin, and when no recording is on. While the last sentences are being finished, the key is the application's again.
5. **The setting is read on each key press**, so a change needs no restart. The settings panel switches keys on and off under 语音输入 · 采集; `pinshuo config set voice-stop-keys` takes any key name. A name the framework does not know is ignored.
6. **Hold to speak is unchanged.** Linux frontends only, as 0078.

## Consequences

- With the default, Return during a continuous recording no longer reaches the application; a second Return does.
- A composition of another input method is not visible to the frontend: with fcitx5 and another input method active, a stop key is taken even while that one is composing.

## Alternatives

- **End the recording and pass the key on.** The application would act before the text is in.
- **Hold the key and replay it after the last sentence**, so one Return both ends and sends. It needs key forwarding that survives a focus change; not asked for.
