# Client protocol

The contract between the native frontend and the Gateway.

## Problems it solves

- Pinyin: a key stream comes in, a candidate list goes back, and candidates are selected and committed.
- Voice: press and hold to start speaking, an audio stream comes in, and interim and final results go back.
- Mixed: pinyin and voice in the same session, which can be committed together.
- Multiple results: after aggregation the Gateway gives the frontend a single sorted result; when results differ noticeably, alternatives are attached for the user to choose from.
- Status: when the Gateway or a backend is unavailable, the frontend can know this and degrade, without interrupting input.

## Speech engine preference

`SpeechPressRequest.speech_engines` (field 2, new, optional) is the speech engine ids this press wants to use (that is, the ids of `speech_engines` in `gateway.toml`).
An empty list means no preference, and the Gateway uses all configured engines. It only takes effect with a multi-engine configuration: the intersection of configuration and preference is taken, keeping the configuration order; if the intersection is empty, the preference is ignored.
It is ignored with a single-engine configuration. For where the preference comes from and how it is written, see the supplementary section of `docs/decisions/0007-multi-engine-speech.md`.

## Voice in sensitive input fields (`SpeechPressRequest.field_kind`, decision 0037 addendum)

`SpeechPressRequest.field_kind` (field 3, new, optional, `InputFieldKind`) is the kind of the focused input field. Unspecified (0) means the frontend cannot tell, and the press proceeds as before.
With `SENSITIVE` (passwords and similar) the Gateway refuses the press with `CLIENT_ERROR_CODE_SPEECH_NOT_ALLOWED` (12, not retryable) before it captures, records or exports anything; the frontend should not even send it, hands the key back to the application, and tells the user that this input box does not support voice.
fcitx5 reports the field kind; IBus reports `SENSITIVE` for password and private fields and 0 otherwise; TSF sends 0.

## Continuous recording (`SpeechPressRequest.continuous`, `SessionEvent.dictation`, decision 0078)

`SpeechPressRequest.continuous` (field 5, new, a bool) starts a recording that `SpeechRelease` ends, not the key: the Gateway cuts it into sentences at pauses and sends one `SpeechFinal` for each, in spoken order, while it goes on recording. `SpeechPhase` is `LISTENING` once at the start and `ENDED` once after the last sentence; there is no `RECOGNIZING`, `no_speech`, `speech_error` or choice card in between. `SpeechRelease` finishes the sentence being spoken and then ends; `SpeechCancel` drops what has not been sent. Only engines that declare `audio-input` take part, and the press is refused without one. It is also refused while the session has a pinyin composition or another recording, so a frontend uses a session of its own for it.
`SessionEvent.dictation` (field 12, `SpeechDictation`) says whether somebody is being heard, how many sentences are still to be recognised, how many were lost, and whether it is stopping. A Gateway that does not know `continuous` records one ordinary push-to-talk segment.

## Audio recorded by the client (`SpeechPressRequest.client_audio`, `SpeechAudioUpload`, decision 0085)

`SpeechPressRequest.client_audio` (field 6, new, a bool) is for a frontend whose Gateway cannot reach the microphone (macOS). The Gateway captures nothing for this press, only engines that declare `audio-input` take part, and the press is refused with `speech_unavailable` without one. The client then streams 16 kHz, 16-bit little-endian, mono PCM through `SpeechAudioUpload`: each message has the `session_id` and a `pcm` chunk of even length, and the response reports `received_bytes`. Close the stream before `SpeechRelease`. A Gateway that does not know the field captures the audio itself and answers the upload with `UNIMPLEMENTED`.

## Translating a voice text (`SpeechPressRequest.translate`, `SpeechFinal.translation`, decision 0066)

`SpeechPressRequest.translate` (field 4, new, optional, a string) is the translation direction the person chose for this utterance: `<source>-<target>` language codes such as `zh-en` or `en-zh`. Empty means translation is off, and a Gateway that does not know the field behaves as if it were empty.
It is a string and not an enum because the list of directions is a setting (`voice-translate-directions`) and open; the codes a Gateway accepts are the ones in its language table, today only `zh` and `en`. An unknown or malformed direction is treated as off, and so is every direction when the Gateway has translation off (`[gateway] voice_translate = false`, the default). The Gateway keeps the direction with the utterance, so a reopened choice card uses the direction of its own utterance.

`SpeechFinal.translation` (field 3, new, optional, `TranslationStatus`) says what became of the translation, for display only: `APPLIED` means `SpeechFinal.text` is the translation; `SKIPPED`, `TIMED_OUT` and `FAILED` mean `text` is the source text (the Gateway fails open, decision 0066 item 6) and the voice panel can say so once. `UNSPECIFIED` means translation was off for this utterance. The status is the only thing that travels: never the reason as text, never the source text next to the translation.

`LifecycleHooksStatus` (fields 15 to 20) reports the translation step to the status panel: `voice_translate_configured` (the switch is on and an online service is named, decision 0068), `voice_translate_active` (this Gateway has the step wired) and four totals of how utterances that asked for a translation ended (`voice_translated_total`, `voice_translate_skipped_total`, `voice_translate_timed_out_total`, `voice_translate_failed_total`), since the Gateway started, in memory, never text.

The text arrives later when translation is on: the Gateway waits for the online translation service (a fraction of a second to a few seconds, at most the deadline of decision 0066 item 6) before it pushes `SpeechFinal` and before `ENDED`. The frontend needs no change for that; it already waits for the final text.

## Pinyin backend preference

`PinyinKeyRequest.pinyin_engines` (field 4), new and optional, is the pinyin backend ids this composition wants to use (that is, the ids of `pinyin_engines` in `gateway.toml`).
The rules are the same as the speech preference above: an empty list means no preference; it only takes effect with multiple pinyin backends configured, the intersection of configuration and preference is taken and the configuration order is kept; if the intersection is empty, the preference is ignored.
There is one more rule: if all the backends in the intersection fail to connect while others can, the preference is also ignored, so that input is never interrupted by a preference. Synchronous composition only adopts the preference on the first key of a composition; the next composition uses the new one. See `docs/decisions/0025-pinyin-engine-preference.md`.

## Source information for multiple pinyin backends (`CandidatePage.sources`, `lanes`, `preferred`)

When two or more pinyin backends are configured (`pinyin_engines`, decision 0009), each candidate page carries sources, so the interface can show "which engine gave which candidate, who is taking part, and why the preferred one is preferred" (decision 0014).
All are new optional fields; with a single backend they are all empty, and the page is the same as before.

- `sources` (field 8): same length as `texts`; each item's `engine_ids` is the engine ids that gave that candidate, ordered by engine priority. A length mismatch is always treated as absent.
- `lanes` (field 9): one item per configured pinyin backend, in configuration order. `ACTIVE` means it is taking part in this composition; `DROPPED` means it has dropped out (too slow, inconsistent results, disconnected, unavailable; retried before the next composition starts). Dropped ones are also in the list.
- `preferred` (field 10): the reason for the first item. `ANCHOR` means the anchor engine's own first item; `CONSENSUS` means most engines agreed to overturn it; with only one lane it is `UNSPECIFIED`. Only meaningful on the first page.
- Only engine ids are included, with no pinyin or content other than candidates; do not print candidate text in logs.

## Personal lexicon (`PinyinResetRequest.retract_last_commit`, sensitive input fields, supplemented candidates, decision 0037)

With multiple pinyin backends (two or more `pinyin_engines`), the Gateway can learn words the user explicitly chose (`lexicon = true`, off by default), rerank candidates, and possibly add a learned word that no engine gave. The protocol has three points related to the frontend:

- `PinyinResetRequest.retract_last_commit` (field 2), new and optional. When the next key right after a commit is Backspace and there is no composition, the frontend sends one reset carrying it, then hands the Backspace back to the application as usual; the Gateway uses this to undo the entry it just learned. This is a heuristic: the first Backspace after a commit is taken as the user rejecting the word. The Gateway only undoes it if it is still the most recent learning in this session and less than 5 seconds have passed; it is ignored when there is a composition. With the lexicon off, or the field absent or false, behavior is exactly as before.
- Sensitive input fields (passwords, etc.): on the first key of the composition the frontend sends `InputContext{field_kind: SENSITIVE}`, **with only the type**, without `app_id` and `before_cursor`, whether or not context is collected. When the Gateway sees it, the whole composition is not learned (also honored when `context_rerank = false`). Decision 0022's original "send nothing for sensitive input fields" was changed on this basis to "send only the type".
- Supplemented candidates: in `CandidatePage.sources`, their `engine_ids` is empty (no engine gave them). The frontend must not assume every candidate has a source when drawing sources; selecting one works like any other candidate with `PinyinSelect` or a number key, and the Gateway commits it itself and has each engine align to the remaining pinyin.

## Removed: streaming segmented input

`PinyinResolve`, `PinyinResolveCancel`, `PinyinReportSelections` and `PinyinEvents.segment_resolved` (decisions 0021, 0046, 0047, 0054) were removed on 2026-12-20 together with the frontend's panel input. Their messages are gone; the field number 5 of `PinyinEvent` and its name are reserved. `PinyinDecision.from_segments` in `protocol/ingest/` stays, because stored decision events carry it.

## Selection rate records (`EngineRecord`)

With a multi-engine configuration, `SpeechLanes.record` (field 2) and `SpeechChoice.record` (field 8) carry, for each engine, how often its text was picked by a person on the choice card over the last 90 days,
for the interface to draw "pick rate" bars: one item per started engine (`engine_id`, `picks`, `won`), in the same order as `speech_engines` in the configuration; engines that did not connect, were unavailable, or failed to press during this segment are not listed.

- Only manual choices count: staying on the choice card and confirming with `CONFIRM` in `SpeechChoose` to commit. Auto-selection after the countdown does not count, and cancellation does not count.
- `picks` is the number of times this engine had a final text and appeared on a choice card that a person answered; `won` is the number of those times its text was selected (in a merged item every engine counts). `picks` of 0 means there is no record yet; the interface shows "no record", not 0%. When there are no records at all, `record` is entirely empty.
- Only counts, no recognized text. The data is recorded by the Gateway in the file specified by `gateway.speech_history` (see `gateway/README.md`); the frontend does not record or change it.
- It is read once when a voice segment starts; the `SpeechLanes` and `SpeechChoice` of this segment both carry the same copy; the next segment reflects the choices of this one.

## Reporting how a committed utterance ended (`SpeechOutcome`, decision 0064 step 8)

After the frontend has inserted a voice text it knows two things the Gateway cannot see: whether the person started deleting it right away (`SPEECH_OUTCOME_KIND_UNDONE`: the first key after the commit was Backspace) and whether it stayed (`SPEECH_OUTCOME_KIND_SETTLED`: the five-second window passed, or another key, a caret move, focus leaving or a newer commit came first, or nothing could have been undone). It reports one of the two, once per committed utterance, with `SpeechOutcome`.

- **A count, nothing else.** The request is `session_id`, `kind` and `decision_seq`; there is no text and no utterance id. `decision_seq` is the number `SpeechFinal.decision_seq` carried, handed back unchanged (0 when it had none). `session_id` is informational: a report whose session has just been closed (the usual case for a text that settled because focus left) is still counted. `SPEECH_OUTCOME_KIND_UNSPECIFIED` and kinds a newer frontend knows are ignored and are not an error.
- **Fire and forget.** The frontend sends it from its own thread and never waits; a failure, or `UNIMPLEMENTED` from an older Gateway, is ignored. It changes nothing in the session.
- **What the Gateway does with it.** It hands an `Edge::Settled` or `Edge::Undone` to its taps. The outcome-statistics tap adds one to a counter in memory; the totals come back in `LifecycleHooksStatus` (`voice_settled_total`, `voice_undone_total`, since the Gateway started), and `outcome_stats_enabled` says whether the tap is on. It is on by default and the `tap-outcome-stats` override file turns it off.
- **`UNDONE` is exported, `SETTLED` is not (step 9).** `SpeechFinal.decision_seq` is the `seq` the Gateway recorded the utterance's decision under in the decision export (ADR 0049), or 0 when it recorded none (export off, the decision-log tap off, a reopened choice card). A frontend keeps it with the commit and sends it back in `SpeechOutcome`; with `UNDONE` the Gateway then records a `Correction` of kind `UNDONE_BY_BACKSPACE` pointing at that decision. It does so only when the number is one of a speech decision it still holds; any other number (0, one never given out, one from an earlier run) is ignored without an error and the report is still counted. A frontend that ignores the field loses nothing but the export of an undo.

### Pinyin outcomes (decision 0071)

The same call carries a pinyin commit's outcome. `SPEECH_OUTCOME_KIND_PINYIN_SETTLED` (3) says a pinyin commit stayed: the five-second window passed, or another key, an application reset or focus leaving came first. Only this kind is sent for pinyin: a pinyin `Undone` (Backspace as the first key after the commit) already reaches the Gateway as the `retract_last_commit` flag of `PinyinReset`, which also undoes the lexicon count, so the Gateway counts it there and the frontend sends nothing more. `decision_seq` is 0. A commit in a sensitive field and a picture commit are never reported. The totals come back as `LifecycleHooksStatus.pinyin_settled_total` and `pinyin_undone_total` (21, 22), counted by the same outcome-statistics tap and its `tap-outcome-stats` override file. A Gateway that does not know the kind counts nothing for it.

## Reopening the previous choice card (`SpeechReopenChoice`, decision 0030)

When the frontend receives a **double-click** on the record key, it does not record; instead it asks the Gateway to push the previous comparison again, so the user can choose again from it.

- The Gateway keeps the most recent choice that appeared (across sessions, in memory only) (the raw results of each engine, one item per lane, not merged, saved even if at the time no choice card was shown because all lanes agreed; plus "N places differ", the selection rate record, and the lane that was used at the time). It is cleared only when just one lane has a result; no speech, failure and cancellation leave it untouched. It is gone when the Gateway restarts.
- On success the result is pushed via `SessionEvents` and is still a `SpeechChoice`: `choice_id` is larger than all before, `highlight` is on the item used last time, and `countdown_ms` and `countdown_total_ms` are 0. If there is an ongoing voice segment (started by the first click of the double-click), the Gateway first ends it and pushes `ENDED`, so `ENDED` always comes before this `SpeechChoice`.
- Afterwards it works like the choice card: `MOVE` and `CONFIRM` in `SpeechChoose` carry the new `choice_id`; `CONFIRM` pushes `SpeechFinal` and then `ENDED`; Esc uses `SpeechCancel`. The frontend only commits the selected text, and **does not delete** text that the previous choice already committed.
- Not counted in the selection rate record (the first choice of the same voice segment may already have been recorded).
- When the last confirmation was a sentence put together from several items (decision 0088), `SpeechChoice.composed` carries it; Enter commits it unless the highlight is moved.
- Errors: `NO_PREVIOUS_CHOICE` (nothing to open; the frontend treats it as a normal press); `PINYIN_COMPOSING`; `INVALID_REQUEST` (no event stream open); `UNKNOWN_SESSION`. On error, the ongoing voice segment is unaffected.

## Backend status and status watch (`BackendStatus`, `WatchStatus`)

Capability status (`CapabilityStatus`) only says "whether pinyin and voice can be used", not which backend is running. Status displays such as the tray need the latter:

- `BackendStatus`: one entry per backend in the Gateway registry (`backend_id`, `engine_id`, `capabilities`, `connected`, `state`, `reason`, `detail`, `hosting`, `location`).
  It is for display only; the frontend does not route based on it. `resources` (field 10, `BackendResources`, decision 0026) is the resource usage the backend reports about itself; the Gateway has converted and rounded it, and it only updates every 5 seconds; each item carries `has_*`, and a value that was not read must not be taken as 0. `traffic` (field 11, `BackendTraffic`, decision 0034) is the call statistics that the Gateway measures itself (throughput over the last 30 seconds, median and P95 latency, errors, timeouts, abandonments, in-flight count, and the cumulative call count); it only updates every 5 seconds; it is absent until the backend has been called; when no call has succeeded for latency, `has_latency` is false, and it must not be taken as 0. The same message also carries pinyin's average time per key (`has_per_key`, `per_key_micros`) and the speech real-time factor (`speech_segments`, `has_realtime_factor`, `realtime_factor_milli` is one thousand times the real-time factor, and `final_wait_p50_ms` is the median wait from release to the final text); this speech group of statistics covers the voice segments of the last 10 minutes, and when `speech_segments` is 0 the last two items are invalid. `hosting` (field 8, container or process) and `location` (field 9, local or remote) are new optional fields that only come from the declarations in the Gateway configuration:
  The hosting method cannot be inferred from the address (a container sharing a mounted directory with the Gateway also uses a unix address), so if not declared it is `UNSPECIFIED`, shown as "unknown", and not guessed;
  if the location is not declared, unix addresses and loopback addresses are inferred as local, and others are also `UNSPECIFIED`. An old Gateway does not carry these two fields and they are treated as `UNSPECIFIED`.
  `GetCapabilitiesResponse.backends` (field 3, new, optional) carries it; an old Gateway does not, and the frontend treats it as "no backend information".
- `WatchStatus`: a server stream that **does not need a session**. On open it first pushes one complete `StatusOverview` (all capabilities plus all backends); afterwards, each time something changes, it pushes a complete one again, not deltas.
  `SessionEvents` is only open when there is an input session, so status is not visible when idle; `WatchStatus` lets the frontend keep one stream open all the time.
  `StatusOverview.export` (field 4, `ExportStatus`, decision 0049, new optional field) is only carried when the Gateway has decision-event export on: buffer usage, cumulative count, cumulative drop count, and whether the collection service is pulling; it only updates every 5 seconds, byte counts are rounded to 1 KiB, and it contains no event content. Without export, and for an old Gateway, it is absent, and the frontend treats it as "no such item".
  `StatusOverview.lifecycle_hooks` (field 5, `LifecycleHooksStatus`, decision 0064, new optional field) reports whether `settings_dir`, `export_listen`, `speech_audio_retain_dir`, and `speech_corpus` are configured in `gateway.toml` and whether each Gateway-side inline/tap hook is currently enabled (after merging any override files in `settings_dir`). It contains no text, audio, or file paths; an old Gateway leaves it absent.
- Whether the Gateway is online is shown by the stream itself: if it cannot be connected or the stream breaks, it is offline, and the frontend reconnects by itself. The Gateway never "reports that it is offline".
- Logs only record counts and states; `detail` contains no recognized text or pinyin content.

## To be decided

- The transport is proposed to be gRPC (see decision 0002); the `.proto` is still to be written.
- The semantics of sessions, cancellation and timeouts.
- How much native capability the frontend needs, for example the pre-edit area and candidate window position.

This is only a scope description; the contract body will be filled in once the `.proto` is written.

## Translation switched on the choice card (decision 0090)

`SpeechChoice.translate` is the direction the utterance will be committed with and `can_translate` whether a confirmed text can be translated at all. `SpeechChooseRequest.translate` overrides the direction for one CONFIRM (empty for none).

## Where the confirmed sentence differed (decision 0091)

`SpeechChooseRequest.forks` (field 8) goes with a CONFIRM that carries `text`: for each place the results differed, `start` and `len` in Unicode characters of `text`, `by_hand`, and `flags` (how the fork was offered, decision 0095). The Gateway only records it (`SpeechDecision.forks`), and drops the whole list when a mark does not fit.

`SpeechChoice.voice_votes` (field 12, decision 0092): what the voiceprint service says, each naming an item and a stretch of its text counted in letters and digits. The card is pushed without it first and again, with the same `choice_id`, when the answer arrives; a frontend keeps what the user has picked.

`SpeechChoice.fork_model` (field 13, decision 0095): the weights of the Gateway's model of which reading of a fork gets confirmed. Numbers only; absent without a fitted model.
