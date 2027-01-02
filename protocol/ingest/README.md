# Export protocol (`pinshuo.ingest.v1`)

The contract by which the collection service pulls "decision events" from the Gateway. The contract body is `ingest.proto`; the decision is in `docs/decisions/0049-ingest-pull-export.md`.

## Key points

- **Pull, not push.** The Gateway only provides `ExportService.Pull`; it never actively connects to any downstream. Events first enter a bounded ring buffer in the Gateway's memory (bounded by both count and bytes; when full, the oldest is overwritten), and the collection service keeps its own cursor to fetch them. If downstream is slow or offline, candidate return is unaffected and the Gateway does not need to retry.
- **Granularity is one decision.** `PinyinDecision` (word selection), `SpeechDecision` (speech selection, with the selection method), `Correction` (a correction to an earlier decision; the event itself is not changed; for undo, or changing the selection after reopening the choice card), `SpeechMiss` (decision 0053: speech that gave no text, or in which some engines gave none; engine ids and reasons only). There are no per-key events.
- **Decision 0054 additions** (fields only added): `PinyinDecision.from_segments` (reported by the frontend after a segmented composition, so `sources`, `backends_total` and `from_personal_lexicon` are unknown), `SpeechDecision`/`SpeechMiss` `hold_ms` and `wait_ms`, `SpeechLane.answered_ms` (0 means not recorded), and `EngineMissReason.TIMEOUT` (a lane that had not answered when the wait ended; `FAILED` is an error answer).
- **Off by default.** If there is no `export_listen` in the Gateway configuration, nothing is bound and no events are recorded. If it is written, the user is taken to have consented to collecting everything in the events. Pinyin compositions in sensitive input fields (password boxes, etc.) produce no events.
- **The unique key is `(boot_id, seq)`.** `boot_id` is randomly generated each time the Gateway starts, and `seq` increases monotonically from 1 within it. The collection service deduplicates by it (at-least-once is enough); if `boot_id` changes, the Gateway has restarted, and the oldest entry in the buffer is given again.
- **Loss is visible.** `PullResult` contains `oldest_seq`, `next_seq`, the cumulative `dropped_total`, and the `gap` missed by this request.
- **Transport.** A separate listener: a Unix socket (0600) or loopback TCP, not shared with the frontend or the management service. In this phase the collection service is on the same machine as the Gateway and uses `unix:/run/pinshuo/export.sock` in the shared directory. There is no authentication.

## Configuration (`[gateway]`)

| Item | Default | Description |
| --- | --- | --- |
| `export_listen` | Not written (off) | `unix:/absolute/path` or `tcp:127.0.0.1:port`; cannot be the same as `listen` |
| `export_buffer_events` | 5000 | Maximum number of entries in the buffer, 100 to 1000000 |
| `export_buffer_bytes` | 16 MiB | Maximum number of bytes in the buffer (counted by encoded event length), 1 MiB to 1 GiB |

- **Decision 0056 addition** (field only added): `SpeechDecision.utterance_id` (8) and `SpeechMiss.utterance_id` (5), the id of the retained audio file `<yyyy-mm-dd>/<id>.opus` in the Gateway's audio store. Empty when audio retention is off or the Gateway did not capture the utterance; non-empty means retention was attempted, not that the file still exists. Audio itself is still never in an event.
- **Decision 0091 addition** (field only added): `SpeechDecision.forks` (9), for a person's confirmation from the fork view: where the results differed in `text`, and whether each reading was picked by hand. Positions only, no text.
- **Decision 0095 addition** (field only added): `ForkMark.flags` (4), how each fork was offered and left, as bits (see `ingest.proto`). 0 from a sender that does not measure.
- **Decision 0092 addition** (fields only added): `SpeechDecision.voiceprint_ms` (10) and `voiceprint_timeout` (11): how long the voiceprint vote of the card took, and whether it was too late to show or did not come. `voiceprint_forks` (12): per fork, each reading's place in an engine's text, how many confirmed cuts the service had of it and how close this utterance was, for replaying the vote. No text.

## Status panel

When export is on, the Gateway's `WatchStatus` (`protocol/client`) also carries an optional `export` (`ExportStatus`): buffer usage, cumulative count, cumulative drop count, and whether the collection service is pulling. The data comes from the buffer itself and contains no event content; see the "Status panel" section of decision 0049.

## Content not in events

Input context (application id, text before the cursor), audio (only the `utterance_id` that names a separately retained file, decision 0056), personal lexicon content, and session ids.

## Collection service and content not in this repository

The smallest reference collection service is in `tools/pinshuo-collector/` (writes JSON Lines by day, keeps a cursor; see the "Collection service" section of decision 0049). The processing pipeline (Reducer) and the page are implemented in another container, not in this repository, and no `reducer/` directory is created.

## Tests

Frozen list: `cargo test -p pinshuo-proto --test ingest_contract`. Buffer and pull behavior: `cargo test -p pinshuo-gateway --lib export`;
integration: `cargo test -p pinshuo-gateway --test client_multi_pinyin export_rpc`, `--test client_multi_speech export_rpc`.
