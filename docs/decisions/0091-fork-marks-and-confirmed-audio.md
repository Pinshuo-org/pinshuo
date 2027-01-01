# 0091 Record where a confirmed sentence differed, and keep confirmed audio longer

Status: Proposed (2026-12-31).

## Context

A sentence confirmed on the choice card, together with its audio, is material for learning how this person speaks. Two things were missing. The event carries only the whole sentence and each engine's text, so a reading the person picked at a fork looks the same as one they never looked at. And retained audio is deleted after 30 days (decision 0056), before enough of it has collected.

## Decision

1. The fork view (decision 0088) sends, with the sentence, one `ForkMark` per fork: `start`, `len` (Unicode characters of the sentence) and `by_hand`. It travels `ChoiceComposed`/`ChoicePicked`, then `SpeechChooseRequest.forks`, then `SpeechDecision.forks` and the collector's `forks` field. `by_hand` is true for a reading picked with the mouse or the keyboard, including one picked along with a homophone (decision 0088 item 10).
2. Marks only describe. The Gateway never changes the committed text by them, and drops all of them when one does not fit the sentence. They hold no text.
3. A decision without marks is a weak label: a whole item confirmed from the row list, by a number key, by Enter before any pick, or from an older frontend.
4. `[gateway] speech_audio_retain_confirmed_days` (1 to 3650, unset by default) keeps the audio of utterances a person confirmed on the card for that long instead of `speech_audio_retain_days`. The Gateway notes it with an empty `<id>.confirmed` beside the audio. The size limit (`speech_audio_retain_max_mb`) still holds and takes unconfirmed audio first. `deploy/gateway.toml`, which already turns retention on, sets 365.

## Consequences

- A year of confirmed audio is more of the person's voice on disk, unencrypted as before. `pinshuo voice-audio clear` removes the audio and its marker.
- Helper, frontend, Gateway and collector have to be updated to fill `forks`; any older one leaves it empty.
- A reopened card (decision 0030) records a correction, which has no marks; it keeps the audio like a first confirmation.
