# 0053 Quality and engine comparison in the records centre, and recording speech that produced no text

Status: Accepted (2026-12-18). Supplements ADR 0049 (the "Not done" item about cancelled, unheard and failed speech) and ADR 0050 (the records centre). The bodies of both are not changed.

## Context

The records centre (ADR 0050) shows how much was typed each day. The events carry much more than that: where in the candidate list each chosen word was, which backend gave it, whether the personal lexicon added it, whether it was undone, what each speech engine heard, and how the person decided. None of it was used.

Two things stood in the way of an honest speech comparison:

- A `SpeechDecision` lists only the engines that gave text. An engine that heard nothing, failed, or did not answer in time looks the same as an engine that was never asked, so its failure rate cannot be told.
- An utterance that nobody could transcribe, or that the user gave up waiting for, produced no event at all (ADR 0049, "Not done").

## Decision

1. **Three read-only reports in the records centre, computed on the fly from the same files, counts only.** `GET /api/stats/quality`, `/api/stats/speech` and `/api/stats/hourly`, with the same `days` and `tz_offset_minutes` parameters as the other statistics. Fields and definitions are at the top of `records/src/quality.rs` and `records/src/speech_report.rs`. Responses never carry text: engine texts are compared inside the process only (`lanes` are read into memory, nothing else), and a test checks the three responses for user-typed text.
   - **Pinyin quality**: rank distribution (1st, 2nd to 3rd, 4th to 5th, 6th to 10th, beyond), first-choice rate, mean reciprocal rank, undo rate, each split by personal-lexicon against other candidates, by source backend (with the backend's exclusive contribution, `sole`), by number of fused backends, and by length of the consumed letters.
   - **Speech comparison**: how often the engines agreed (so no choice was needed), how often they disagreed, how often a person overrode the majority, and per engine: its share of the choices a person made by hand, its agreement with the majority, its failures and silences. A default engine is recommended only from engines with at least 20 hand-decided cards.
   - **Hour of the day**: decisions and output characters for each local hour, summed over the window.
2. **Only hand-made decisions carry a label.** `human_confirm` and re-chosen decisions count as a person's judgement (ADR 0007 item 7). Automatic choices (agreement, countdown, one engine) say nothing about which engine was right and never enter "pick rate". The majority is the one text that more engines gave than any other, and at least two; with a tie or no agreement there is none. Texts are compared after dropping everything that is not a letter or digit and lower-casing, so punctuation is not a disagreement.
3. **A new event, `SpeechMiss`** (`ingest.proto`, `DecisionEvent` field 13; only added, nothing renumbered). It lists the engines that gave no text and why (`NO_SPEECH`, `FAILED`, `EMPTY`, `PENDING`), and the kind of miss:
   - `NO_SPEECH`: no engine produced text and at least one heard nothing. `ALL_FAILED`: no text and nobody reported "heard nothing".
   - `PARTIAL`: some engines gave text and some did not; the utterance also has its `SpeechDecision`.
   - `CANCELLED`: the user cancelled after releasing the key, while recognition was running; the engines that had not answered are `PENDING`. Cancelling while the key is still held, or on the choice card, records nothing: those are a change of mind, not a failure.
   - **Where.** Multi-engine speech: once, when every lane is finished and before the choice card (`speech_multi::try_finish`). A single speech engine: when it reports no speech or an error (`speech::recognize`). Cancel: `speech::cancel`. Each only calls `decision_log::speech_miss`, so with export off nothing is built (ADR 0049 convention). Only categories and engine ids are recorded, no text and no audio.
   - **Blame.** An engine is blamed for "heard nothing" only in a `PARTIAL` miss, because when nobody heard anything the engine is not at fault. Failures and blank answers always count. An engine's attempts are `lanes + no_speech + failed + blank`; a lane is in a decision (it gave text) or in a miss (it did not), never both.
   - The collector writes it as `type: "speech_miss"` with `kind` and `engines`. The frozen-list test `crates/pinshuo-proto/tests/ingest_contract.rs` lists the new messages and enums.
4. **Hours need no new data.** The events already carry `time_unix_ms`; the day boundary logic of ADR 0050 is reused for the hour.

## Not done

- **Segmented pinyin selection in panel input** is still not recorded (ADR 0049, "Not done"). It is the largest hole: long-sentence input is missing from every pinyin statistic here. It cannot be fixed in the Gateway, because segmentation, the cursor and commit are held by the frontend. The way out is one new client-protocol RPC through which the frontend reports a finished segment (`letters`, chosen candidate `rank`, `consumed`, `text`), which the Gateway turns into the existing `PinyinDecision`. That touches the seven `ClientService` implementations (including TSF, which is compiled on Windows) and needs a decision on whether a segment or the whole committed sentence is one decision. It needs its own project. **Done in ADR 0054.**
- **No application identifier.** ADR 0049 item 5 excludes it on purpose; breaking it down by application stays out.
- **No per-key events, no typing speed.** (Speech key/wait/engine timing: done in ADR 0054.) Latency and the real-time factor remain live readings in the status panel (ADR 0034) and are not in the events.
- **Cancelled pinyin compositions** are not recorded: every Esc and every focus change would be one, and no question here needs them.
- **Timeouts are not told from errors.** A lane that did not answer in time is marked failed by the Gateway, so both are `FAILED`. **Done in ADR 0054 (`TIMEOUT`).**
- **The quality page names no words.** A list of the most-undone words would need the API to return text; ADR 0050 item 5 says it must not.

## Verification

- `cargo test -p pinshuo-records`: `quality` (ranks, MRR, undo, lexicon, sole source, length buckets, local hours across the offset), `speech_report` (agreement, human labels, majority and ties, empty lanes, re-chosen, misses and blame, window), `model` (lanes and miss rows), `dataset` and `tests/api.rs` (the three routes, offsets, parameter checks, no user text in the responses).
- `cargo test -p pinshuo-proto --test ingest_contract` and `cargo test -p pinshuo-collector`: the frozen list and the JSON of the new event.
- `cargo test -p pinshuo-gateway --test client_multi_speech export_rpc`: a partial miss next to the decision, an utterance nobody heard, a cancel after release, no event for a cancel before release, and a single engine that heard nothing.
- `records/web`: `pnpm test` (the three pages, the recommendation rule, the hints) and `pnpm build`.
