# 0054 Reporting picked segments from the frontend, timeouts, and speech timing

Status: Accepted (2026-12-18). Closes three items of the "Not done" lists of ADR 0049 and ADR 0053. The bodies of both are not changed.

## Context

ADR 0053 listed what the records still could not answer:

- Segmented (panel) pinyin input was not recorded at all. Segmentation, the cursor, selection and commit live in the frontend core (ADR 0021, 0046, 0047); the Gateway only answers `PinyinResolve`, so it never learns which segment a person picked. Long-sentence input was missing from every pinyin statistic.
- A lane that did not answer in time was marked `FAILED`, so an engine that is slow looked the same as one that is broken.
- The events said nothing about how long the key was held, how long a person waited, or how fast each engine was.

## Decision

1. **A new client RPC, `PinyinReportSelections`** (`client.proto`; only added). When a segmented composition ends by commit, the frontend core sends the segments that were committed: `letters`, the chosen `text`, `consumed`, the `rank` in the list that was shown, and up to 10 of the candidates shown (`shown`). The request is fire-and-forget: one attempt, no retry, and a failure never delays or blocks input (it is counted in the core, nothing else). The Gateway answers `Empty`, or `INVALID_REQUEST` for the whole request when a limit is broken (at most 64 segments, letters 1 to 64 of a-z, text 1 to 256 bytes, at most 10 shown). A closed session is an error as well.
2. **One decision per committed segment, not one per sentence.** A segment is one choice among candidates, the same unit as a candidate-list selection, so it fits `PinyinDecision` and every existing statistic. A sentence-level event would hide which of its parts were weak.
3. **Every committed segment is reported, picked or not.** The first version reported only segments the person picked or confirmed. The first real data showed why that is wrong: 5 reported segments and none at rank 0, because a segment left at its top candidate was never reported, so the sample leaned away from the default and could not give a hit rate. A segment committed with its top candidate is now reported at rank 0 (committing the sentence is accepting it). Segments without text, Esc and raw-letter commits report nothing. A split-left segment (a pick that consumed only part of the letters) is reported with the rank and list of the original pick.
4. **`PinyinDecision.from_segments = 9`** marks such decisions. They have no sources, no backend count and no lexicon flag (the Gateway never saw the candidates), and cannot be undone. The records therefore count them **only** in `by_input.segments` (the "By input path" table), whose first-choice column is the share of segments kept at the default; they are in no other rate, rank bucket, MRR, length, lexicon, source or backend table. Events written before item 3 was completed hold only the picks that moved away from the default, so a window that reaches back to them is biased. The Gateway records them only when export is on and the session is not `no_learn`, with the same privacy rule as every decision: the text goes into the event only, never into a log and never into the API.
5. **`EngineMissReason.TIMEOUT = 5`.** A lane that was still running when the countdown ended is `TIMEOUT`; `FAILED` is kept for engines that answered with an error. The records show them in separate columns. Events written before this change have timeouts under `failed`.
6. **Timing.** `SpeechDecision` and `SpeechMiss` carry `hold_ms` (key press to release) and `wait_ms` (release until the person went on, or cancelled); `SpeechLane.answered_ms` is how long each engine took after the release. All are optional: zero means not recorded. The records report the median and 90th percentile (nearest rank, zeros dropped) in `hold`, `wait` and per engine `answered`. Only durations are recorded, no audio and no text.

## Not done

- **No application identifier.** ADR 0049 item 5 excludes it on purpose. Adding it is a privacy decision for the person, not a technical gap.
- **Cancelled pinyin compositions** are still not recorded: every Esc and every focus change would be one, and Reset has no cancel reason.
- **No panel hit rate.** A real first-choice rate for panel input would need the segments that kept the top candidate to be reported too (one event per committed segment). That changes what counts as a decision (item 3) and was not done.
- **The API still names no words.** ADR 0050 item 5.
- **Frontends other than the core.** Panel input in the fcitx5 and TSF frontends reports through the shared core; a frontend that does not use the core must call the RPC itself. The TSF and fake-gateway implementations answer `Unimplemented`.
- **Old frontends against a new Gateway, and the reverse.** A frontend that does not know the RPC reports nothing (the records stay as before); a new frontend against an old Gateway gets `Unimplemented`, which the core counts and ignores.

## Verification

- `cargo test -p pinshuo-proto`: frozen lists for the new fields, messages and RPC.
- `cargo test -p pinshuo-gateway --test client_multi_pinyin export_rpc`: reported segments become `from_segments` decisions, a request that breaks a limit is rejected whole, nothing is recorded in a `no_learn` session.
- `cargo test -p pinshuo-gateway --test client_multi_speech export_rpc`: key and engine timing, a timeout told from a failure, wait time after a cancel.
- `cargo test -p pinshuo-frontend-core`: every committed segment is reported (picked ones with their rank, the others at rank 0), Esc reports nothing, split picks.
- `cargo test -p pinshuo-collector`, `cargo test -p pinshuo-records`: the JSON of the new fields, the by-input table, timing summaries, events from before the fields.
- `records/web`: `pnpm test` and `pnpm build`.
