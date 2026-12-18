# 0028 Multi-engine speech: pick a lane in the comparison panel while recognition is still running, and use its current text immediately

Status: Accepted (2026-12-10). Supplements ADR 0007: before the choice card appears, a lane in the comparison panel (the lane view) can also be clicked.

## Context

During multi-engine speech recognition, the UI draws a "lane view": each engine has one row showing its current draft or final text. This view was originally click-through (in overlay mode the window carries `WindowTransparentForInput`); the window only received the mouse after the choice card appeared.

If the user clicked the comparison panel directly during recognition, the click fell through to the application below, the application reset the input box, and the frontend, seeing "the application reset the input box", cancelled the speech, so the whole sentence was lost. What the user wanted was to pick this lane's result and have it take effect at once, without waiting for every engine to finish, for the choice card, and for the countdown.

## Decision

1. **New `SpeechChoose` action `PICK_LANE` (`client.proto`, `SpeechChooseRequest.engine_id` field 5).** Only `engine_id` is used; `choice_id` and `index` are ignored. The Gateway (`speech_multi::pick_lane`) accepts it while the segment is recording or waiting for results:
   - It takes this lane's text now: if the lane already has final text, that text is used as is (vocabulary replacement has already been applied); if it has only a draft, vocabulary replacement is applied once to the draft.
   - It pushes `SpeechFinal`, then goes through `end_segment`: the other lanes are cancelled per engine, recording stops, and `ENDED` is pushed.
   - If this lane has no text, has failed, or heard nothing: `INVALID_REQUEST`, and the segment continues. If there is no such lane: `INVALID_REQUEST`. If it is not recognising (no segment, a single engine, or the choice card has already appeared): `UNKNOWN_SESSION`.
2. **Not counted in the selection-rate records.** A draft is not final text, and it cannot be counted together with manual choices on the choice card as "the number of times this engine was selected" (ADR 0007 items 7 and 8).
3. **UI protocol: new `HelperMessage.lane_picked` (field 8, `LanePicked{scene_seq, index}`).** `index` uses the same order as `VoicePanel.lanes`. The frontend accepts clicks only on a `Scene` that draws the lane view (`lanes` has at least two entries and there is no choice card) (`lane_scenes` in `voice_view.rs`); clicks with an old or different `scene_seq` are ignored.
4. **Frontend core (`VoiceController::pick_lane`)** turns the click into `speech_pick_lane`. If this lane has no text, the choice card is already open, or a pick has already been sent and it is waiting for `SpeechFinal` (`lane_pending`), nothing happens. When the speech key is held and a pick was made, the key release is swallowed and no `SpeechRelease` is sent (the segment has already ended).
5. **Helper window:** when at least one lane in the comparison panel already has text (its status is not failed and it has not heard nothing), the window accepts the mouse (`lanePickable`) and does not take keyboard focus; when no lane has text, it stays click-through. A lane row with no text cannot be clicked. The meaning of `HelperFeatures.mouse_pick` is extended to cover this; no new feature bit is added.

## Consequences

- Clicking the comparison panel during recognition no longer passes through to the application below, so a click no longer loses the whole sentence.
- If the user picks while only drafts exist, the draft is committed: it may be shorter than the final text or contain typos. That is the cost of "take effect immediately"; what the panel shows is what gets committed.
- Once any lane in the lane view has text, the window accepts the mouse across the whole card window (including the transparent shadow margin around it), as the choice card does. Clicking empty space such as the title row does nothing and does not pass through.
- Verification: `gateway/tests/client_multi_speech.rs` (picking a draft; picking a ready lane without waiting for slower lanes; picking a lane with no text or a nonexistent lane is rejected and the segment continues; clicking a lane after the choice card has appeared is rejected; picking a lane with no text while the key is held is rejected); `lane_mouse_picks_that_engine_at_once` in `frontends/core/tests/voice_choice.rs`; `crates/pinshuo-proto/tests/ui_contract.rs` freezes `LanePicked` and its field number.
- **Not verified:** real mouse clicks on a real desktop (switching input pass-through at runtime on KDE Wayland's layer-shell without taking focus from the application); how it feels to click with the speech key held; the actual behaviour in the Windows and IBus frontends.
