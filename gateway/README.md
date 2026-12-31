# Gateway(`pinshuo-gateway`)

The Pinshuo gateway. G1 provides backend registration, capability discovery, health checks, timeouts and degradation; G2 adds the frontend gRPC service (`ClientService`) on top:
sessions, pinyin keys, paging, candidate selection, reset, capability queries, and capability status pushes over SessionEvents; G3 adds voice sessions (press, release, cancel),
merged commit of pinyin and voice, and voice events pushed over SessionEvents.

It is a library plus a binary: `src/lib.rs` is the library API, and `src/main.rs` is the command-line entry point.

## Build and test

```bash
cd repos/pinshuo
cargo test -p pinshuo-gateway --test backends      # G1 gate: config, capability discovery, routing, health (including changes while running), timeouts, disconnect and recovery, connection generation of handles
cargo test -p pinshuo-gateway --test client_pinyin  # G2 gate: frontend gRPC service, pinyin sessions, isolation, release on disconnect, reset and orphans, transport and listener errors, binary exit codes
cargo test -p pinshuo-gateway --test client_voice   # G3 gate: voice sessions, merged commit, engine-busy conflicts, degraded and unavailable, silent restart, timeouts, cancel and confirm call ordering
cargo build -p pinshuo-gateway --bins              # command-line binary
```

## Container

The build context is the repository root `repos/pinshuo`, using rootless podman:

```bash
cd repos/pinshuo
podman build -f gateway/Containerfile -t pinshuo-gateway:local .
podman run --rm pinshuo-gateway:local --help
```

- The build stage uses `rust:1-bookworm`, and the binary is built with `--profile container` (symbols stripped, LTO; see the root `Cargo.toml`). The runtime image starts from `scratch`: `dnf --installroot` from `fedora:45` installs only `glibc` and `libgcc`, and it runs as the non-root user `pinshuo` (uid 1000). The image is about 12 MB (previously about 210 MB). There is no shell in it, so `podman exec <container> sh` does not work. Both base images can be overridden with `--build-arg BUILDER_IMAGE=...` and `--build-arg RUNTIME_IMAGE=...`.
- The image contains `/etc/pinshuo/gateway.toml` (copied from `deploy/gateway.example.toml`) and uses `--config /etc/pinshuo/gateway.toml` by default. Mount your own config and the `/run/pinshuo` directory at runtime to override them.
- The container's `STOPSIGNAL` is `SIGINT`, matching the signal handling of the command-line entry point: on a normal stop, sessions are released before `gateway.sock` is deleted.
- For full orchestration, see `deploy/`.

The tests run against real in-process gRPC backends: most use the library API of `pinshuo-backend-fake` (a `dev-dependency`), and the minimal stubs in `tests/backends.rs` cover protocol version mismatches and slow calls. All waits have an upper bound.

## Configuration

Configuration is written in TOML. See `deploy/gateway.example.toml` for an example (every tuning option is written out, matching the defaults in the code).

```bash
target/debug/pinshuo-gateway --config deploy/gateway.example.toml
```

- `[gateway] listen`: the frontend listen address, `unix:/absolute/path` or `tcp:127.0.0.1:port` (the port cannot be 0). The gateway serves the frontend gRPC service here. `listen_any_interface = true` (default false) also allows a non-loopback TCP address such as `tcp:0.0.0.0:50151`; it is for a Gateway in a container whose port is published on the host's `127.0.0.1` only (decision 0055). The Gateway has no authentication.
- `[[backend]]`: one entry per backend: `id` (unique), `address` (`unix:/absolute/path` or `tcp:host:port`), and the tuning options `request_timeout_ms` (500), `connect_timeout_ms` (1000), `health_interval_ms` (1000),
  `retry_initial_ms` (200), `retry_max_ms` (5000).
- `[gateway] speech_final_timeout_ms` (10000, G3): the upper limit on waiting for the final result after the voice key is released. On timeout, a `speech_error` is pushed
  (`CAPABILITY_UNAVAILABLE`, description "speech recognition timed out, no final result received"), then ENDED; the cancel reaches the engine first.
  Duration validation is the same as for the other duration options.
- `[gateway] speech_engines` (empty, decision 0007): multi-engine speech. Lists the speech backend ids to recognize at the same time; the order is the priority.
  With two or more, pressing to talk presses all these engines at once: if they agree, the result is committed; if they differ, a choice card appears. With one, only that engine is used. If omitted, the engine is chosen automatically from capability declarations.
  Each id must be a registered backend and must not be repeated; listed backends do not need pinyin.
- `[gateway] pinyin_engines` (empty, decision 0009): multiple pinyin backends. Lists the pinyin backend ids to use at the same time; the order is the priority.
  With two or more, every keystroke queries all of them at once, and candidates are fused by rank (RRF), with the first entry anchored by the first backend. With one, only that backend is used. If omitted, the backend is chosen automatically from capability declarations. Each id must be a registered backend and must not be repeated.
- `[gateway] pinyin_lane_wait_ms` (150): how long secondary backends are waited for among multiple pinyin backends, in milliseconds; must be between 1 and the upper limit.
  A lane that times out drops out of the current composition segment, and is reset and rejoined before the next segment starts; the first backend is not subject to this limit.
- `[gateway] speech_choice_wait_ms` (unset): the countdown of the choice card. When unset, it is 3 seconds plus 1.4·log2(number of differing characters), up to 10 seconds;
  0 disables the countdown; other values are a fixed number of milliseconds.
- `[gateway] speech_straggler_wait_ms` (4000): in multi-engine speech, how long to wait for the remaining engines after the first engine gives its final result.
  A lane that has no result by then is recorded as failed, and the rest are summarized as usual, so one stuck engine cannot hold the choice card until `speech_final_timeout_ms`;
  0 waits until all engines have results or the overall timeout.
- `[gateway] speech_history` (unset): the multi-engine choice record file, the data source for the UI's "选中率 近 90 天" (selection rate, last 90 days) bar. Each time the user confirms on the choice card (number key, Enter, click, or a composed sentence; automatic selection on countdown does not count), a line is appended with, for each engine that produced final text on the card, the number of places where the results differ and how many of them it read like the committed sentence (decision 0088). **It stores only counts, never recognized text.** The bar lists only engines that started successfully in that segment; engines that did not start are not listed. Reads count only the last 90 days; when the file exceeds 256 KiB, appending also prunes lines outside that window and lines that cannot be read.
  Default when unset: `$XDG_DATA_HOME/pinshuo/speech-history.jsonl` (falls back to `$HOME/.local/share/pinshuo/...`); set to `"off"` to disable.
  Missing files, corrupt lines and lines from other versions are always skipped; a write failure logs one line and does not affect speech. Results are put into every `SpeechLanes` and `SpeechChoice` as an `EngineRecord` (one entry per configured engine; empty when there are no records).

- `[gateway] vocabulary_dir` (unset, decision 0008): the vocabulary directory, containing `voice-terms/*.txt` (each line `correct form | misrecognized form`) and
  `hotwords/*.txt` (each line `word pinyin`). Default when unset: `$XDG_DATA_HOME/pinshuo/vocabulary` (falls back to `$HOME/.local/share/pinshuo/vocabulary`).
  If that does not exist but Taijie's `…/taijie-ime/vocabulary` does, Taijie's is read instead; `"off"` disables it. Changes to the files take effect from the next speech segment.
  The gateway uses it for two things: local replacement of recognition results (see `voice_correction`), and pushing the whole vocabulary to backends that declare the feature `feature.pinshuo.dev/vocabulary`
  (`SetVocabulary`; sent once on connect, and again when the content changes; after a failed send, retried after 10 seconds). Logs record only counts, never vocabulary content.
- `[gateway] voice_correction` (true): after a recognition result arrives, replaces misrecognized forms with the correct forms from the vocabulary, and moves results containing terms higher on the choice card.
  Applies only to final text, not drafts; happens locally only and is not submitted to the engine; the automatic selection rules are unchanged. Setting `false` disables only this item; the vocabulary is still pushed to backends.
- `[gateway] voice_postprocess` (false, decision 0060): **off by default**. After vocabulary replacement, the final voice text passes through local rules before `SpeechFinal` is pushed, on every path that commits voice (single engine, agreement, countdown, choice card, pick a lane, reopened card). Three sub-switches, each on by default once the master is on:
  - `voice_postprocess_spacing`: one space between a Chinese character and an adjacent English letter (`用Pinshuo` → `用 Pinshuo`). Existing spaces are never removed, digits are not spaced, and Azure's output comes out unchanged.
  - `voice_postprocess_numbers`: `二零二六年` → `2026年` and `百分之五十` → `50%`. Only these forms; `一个`, `一年`, `三十年` and `百分之一二三` are left alone.
  - `voice_postprocess_fillers` (false even when `voice_postprocess` is on; turn it on separately): removes `嗯`, `呃`, `额` only at the start or end of an utterance and only when set off by punctuation or a space (`嗯，我想去` → `我想去`); `额度`, `数额` and mid-sentence fillers stay.
  The rules are pure and run in memory; the text is never logged (only status, rule counts and timing). Any failure, a text over 2000 characters, or a run over 50 ms returns the raw text. The choice card, the decision log (`export_listen`) and the evaluation corpus (`speech_corpus`) keep the text from before these rules, so the processed text is not recorded anywhere; it can be recomputed from the recorded text with the same rules.
- `[gateway] voice_translate` (false, decision 0066) and `voice_translate_provider` (`azure` or `google`, decision 0068): **off by default**, and **turning it on sends the text to that online service**. When on, a final voice text of an utterance that asked for a direction (`SpeechPressRequest.translate`, `zh-en` or `en-zh`) is translated by the named online service (Azure AI Translator with a key from `voice_translate_azure_key_file` or `PINSHUO_TRANSLATE_AZURE_KEY` and optionally `voice_translate_azure_region`; or the free, unofficial Google endpoint; `voice_translate_endpoint` replaces the built-in address) after the rules above and before `SpeechFinal` is pushed, on every path that commits voice. The wait happens **off the session lock**, so keys, cancel and focus changes are served meanwhile; a cancel, a focus loss or a closed session during the wait ends the utterance with nothing pushed.
  - Set on the settings page (decision 0069): the switch, the service, its address, the Azure region and the key are files in `settings_dir` (`voice-translate-enabled`, `-provider`, `-azure-endpoint`, `-google-endpoint`, `-azure-region`, `-azure-key`; each service has its own address) that win over `[gateway]` and are read on every utterance, so a change is used for the next one with no restart; an absent or invalid file defers to `gateway.toml`. The switch alone sends nothing: a service must be named, and the log says which service the text goes to, once and again whenever it changes. The key file is never logged.
  - Window and deadline: 2 to 175 source characters are sent (outside it the text goes out as spoken, status `SKIPPED`); the wait is 1.0 s plus 40 ms per character, at most 8 s and never more than `speech_final_timeout_ms` (a limit too small for a call skips it). At most two calls run at once; a third utterance goes out untranslated. A `zh-en` answer may be up to 8 times as long as its source (plus 32 characters), an `en-zh` answer 4 times; longer is thrown away as a runaway.
  - Fails open: nothing could be reached or there is no Azure key (`SKIPPED`: nothing was tried), the call is too slow (`TIMED_OUT`), the service refuses or breaks (HTTP 401, 403, 429, 5xx) or answers with nothing usable (`FAILED`): the source text is committed and `SpeechFinal.translation` says which. Nothing is contacted at start, so a missing key or network is never a failed start, and a key put in place later is used from the next utterance (it is read on every call). Counters of how utterances ended are in `LifecycleHooksStatus` (`voice_translated_total` and three more); a text is never in them.
  - The choice card, the decision log and the evaluation corpus keep the source text; a reopened card translates the confirmed text in the direction of its own utterance. A sensitive input field refuses voice before anything is captured, so nothing is translated there. Logs record the direction, a character count, the status, the time, the service and a reason (a fixed phrase or `http <code>`), never the text, the answer or the key.

Rules: a missing required option, a malformed address, an out-of-range value, a duplicate backend id, no backends, or an unknown field all produce a clear error.
Tuning options that are omitted use the defaults above.

Exit codes: `0` normal exit (Ctrl-C; all sessions are released first); `1` startup failure (frontend address in use or socket path already exists, backend declaration conflict, service error); `2` invalid command line or configuration; did not start.

## Backend registration and capability discovery

On startup, `GetCapabilities` is called on each backend to build a "capability → backend" routing table:

- A backend may declare several capabilities (for example, both pinyin and voice); both are routed to it.
- Each capability is routed to exactly one backend. If two backends declare the same capability, `Gateway::start` returns `GatewayError::Conflict` instead of silently picking one.
- If a backend comes online after startup and declares a capability that is already taken, neither backend is routed for that capability, and its status is conflict (reason `Conflict`).
- If the protocol version is incompatible with the gateway (`ENGINE_PROTOCOL_MAJOR` is 1; only the major version is compared), the backend is marked unavailable with reason `ProtocolMismatch`, and its description states its version.
  The gateway still starts, and discovery is retried later with backoff.
- A backend's declaration (`engine_id`, `engine_version`, protocol version, labels, annotations; kept as-is in `BackendStatus`, including keys the gateway does not recognize) is stored in the registry and kept after disconnect.
  Only registered features are used; unknown keys and revision numbers are ignored, and the backend is not rejected (the gateway is lenient about declarations; strict checking is the job of `tools/pinshuo-probe`).
- Each time a backend connects, one log line is written: backend id, engine, version, protocol, labels and features. If a declaration is non-conforming or suspicious (unprefixed keys, misspelled keys under a reserved domain, unmet feature dependencies), one more line is written for each such problem.
  Logs contain only identifiers, versions and keys, never recognized text or input. The declaration rules are in `protocol/engine/features.md`.

## Health and degradation

- One background task per backend. After connecting, `GetHealth` is called periodically (interval `health_interval_ms`).
- Healthy (ready): capability available. Degraded: capability degraded but still usable (`usable()` is true), with the reason coming from the backend. Unavailable: capability unavailable.
- Connect, `GetCapabilities`, `GetHealth` and session requests all have timeouts. A timeout counts as a failure (reason `Timeout`); the gateway never waits indefinitely.
- When the transport is interrupted or the backend is unreachable, the capability is marked unavailable (reason `Unreachable`). The background task reconnects with backoff, then rediscovers capabilities and returns to available.
- If the backend is offline at startup, the gateway still starts, the backend's capabilities show as unavailable, and they recover automatically once the backend comes online.
- None of these failures causes the gateway to exit or hang.

State values match `ServiceState` in `protocol/client/client.proto` (available, degraded, unavailable).
`Capability` is also reported separately per capability. `CapabilityStatus::to_client_proto()` converts directly into the client protocol message.

## Library API

```rust
use pinshuo_gateway::{Capability, CallError, Gateway, GatewayConfig};

let config = GatewayConfig::load(path)?;                 // read and validate the config
let gateway = Gateway::start(config).await?;             // register backends; wait until each has completed its first attempt

let snapshot = gateway.snapshot();                       // all current state
let pinyin = snapshot.capability(Capability::Pinyin);    // state, reason, description, route
let mut updates = gateway.subscribe();                   // tokio watch; changed() waits for changes

let handle = gateway.backend_for(Capability::Pinyin)?;   // returns Err if unavailable
let mut client = handle.client();                        // generated gRPC client (a copy)
let reply = handle.call(client.pinyin_key(request)).await; // call with timeout; a timeout or disconnect marks the capability unavailable
```

- Dropping the `Gateway` stops all background tasks.
- `BackendHandle::call` reports transport-level failures (unavailable, connection broken, timeout) to the gateway, which marks the state and reconnects.
  Business errors (for example `ENGINE_UNAVAILABLE` returned by the engine) are in the response and are interpreted by the caller.
- A handle belongs only to the connection it was obtained on. After a backend reconnects, failures on an old handle affect only its own connection generation and do not mark the new connection unavailable.

## Frontend service (G2)

`FrontendListener::bind` binds the `listen` address (loopback TCP or Unix socket), and `serve(Arc<Gateway>)` starts serving `pinshuo.client.v1.ClientService`. `FrontendServer::shutdown()` first releases all sessions (pinyin compositions are reset on the backend), then stops the service with a 2-second grace period, and finally deletes the socket file.

- **Sessions**: `OpenSession` allocates a 32-character hexadecimal session id (read from `/dev/urandom`), which is also used as the backend's session id.
  A session is bound to the connection that opened it: when that connection drops, all sessions on it are released. `CloseSession` takes the same release path.
- **Pinyin**: `PinyinKey`, `PinyinPage`, `PinyinSelect`, `PinyinReset`. Five candidates per page (`PAGE_SIZE`), decided and echoed by the gateway.
  - The highlight does not wrap: moving up or down past a page edge turns the page, and the highlight lands on the first item of the new page. PgDn on the last page has no effect.
  - Digits 1 to 5 select the corresponding row on the current page; if that row is empty, the digit is swallowed and the composition is unchanged. Digits 0 and 6 to 9 are not passed to the engine; they are returned to the application.
  - Shift, Ctrl, Alt and Meta key combinations are returned to the application and do not change the composition. When there is no composition, only letters start one.
  - Candidate snapshots correspond one-to-one with the composition: a mismatched snapshot returns `STALE_CANDIDATES`, and an out-of-range in-page index returns `INVALID_CANDIDATE`.
- **Failures**: business errors go in the error branch of the response (`ClientError`) and are not turned into gRPC status. Transport failures, timeouts and backend unavailability return
  `CAPABILITY_UNAVAILABLE` and discard that session's composition. Before the next pinyin call, the backend is reset (`needs_reset`);
  a session whose reset fails goes into orphans and is retried before any pinyin backend call.
- **Capability query**: `GetCapabilities` returns all current capability states of the gateway.
- **SessionEvents**: when the stream opens, the full state of both capabilities is pushed; after that only changes are pushed. Sequence numbers start at 1 and are contiguous within one stream.
  The stream ends when the session is released. For an unknown or closed session, the stream pushes a single `speech_error` (`UNKNOWN_SESSION`) and then ends
  (the protocol has no generic error branch; this is a convention that master accepted).
- **Voice (G3)**: `SpeechPress`, `SpeechRelease` and `SpeechCancel` are unary RPCs that only return whether the request is accepted. Drafts, final results,
  no-speech, phases (`LISTENING`, `RECOGNIZING`, `ENDED`) and voice errors are all pushed over SessionEvents, with sequence numbers contiguous with the other events.
  - **Press**: if the same session is already in speech, returns `SPEECH_IN_PROGRESS`; if a pinyin composition is non-empty, returns `PINYIN_COMPOSING` and the composition is kept;
    no event stream returns `INVALID_REQUEST`; an engine that is busy returns `ENGINE_BUSY`. On failure, neither side's state changes.
  - **Release**: if no speech is in progress, returns `NOT_IN_SPEECH`. Before releasing, a probe is made once via GetHealth, so that a connection that was silently restarted is rebuilt first.
    If the connection has changed, returns `CAPABILITY_UNAVAILABLE` ("Voice session was lost, please press and hold again"), and the segment ends with ENDED.
  - **Recognition**: after release, the backend is polled in the background. Drafts are de-duplicated before being pushed. The final result is pushed only once, then acknowledged via SpeechAck, and then ENDED is pushed after the wrap-up (see below).
    No speech pushes `no_speech`, then ENDED after the wrap-up (the backend has already ended the session, so the wrap-up's cancel gets a session-not-found reply, which is treated as released).
    For the timeout, see `speech_final_timeout_ms` above. If a poll reply is empty (no result), the segment ends with an `INTERNAL` error "backend returned no result", also via the wrap-up.
  - **Cancel**: idempotent. Succeeds immediately when there is no speech; an in-progress segment ends with ENDED and the engine is released.
  - **Reopen the previous choice card** (`SpeechReopenChoice`, decision 0030): the gateway keeps the raw results of each engine from the most recent choice (`Core::last_choice`; across sessions; one entry per lane, not merged; kept even when all lanes agree). It is cleared when only one lane has a result. Reopening first ends any in-progress segment (pushing ENDED), then pushes a new `SpeechChoice` (no countdown; `SessionState::reopened`; does not touch the engines). Confirming pushes only `SpeechFinal` and ENDED, and does not write a selection-rate record. If there is nothing to reopen, returns `NO_PREVIOUS_CHOICE`.
  - **Pinyin and voice are mutually exclusive (merged commit)**: while a voice segment is in progress, pinyin keys, paging and selection return `SPEECH_IN_PROGRESS`; reset is allowed and does not end the speech.
    Pinyin resumes after the segment ends (ENDED). Within the same session, pinyin and voice can alternate, and voice does not discard the composition.
  - **Release**: on CloseSession or frontend disconnect, the voice segment is released along with it (the cancel reaches the engine). CloseSession and the wrap-up share the same backend step.
  - **Frontend drops the event stream** (connection and session still alive): a segment with no receiver cannot complete, so when the event stream drops, the segment ends and is cancelled (via the wrap-up);
    the event stream must be reopened before pressing again (pressing without an event stream returns `INVALID_REQUEST`).
  - **Connection lost** (backend disconnects, restarts, or changes generation): the voice segment is lost; `speech_error` (`CAPABILITY_UNAVAILABLE`) is pushed, then ENDED.
    This is the same mechanism as losing a pinyin composition: the event stream checks when the capability snapshot changes, and does not depend on the frontend's next call.
- **Multiple pinyin backends (`pinyin_engines` with two or more)**: `frontend/pinyin_multi.rs` and `frontend/pinyin_merge.rs`; the single-backend path is unaffected.
  - Letters, Backspace and Esc are sent concurrently to every lane in the composition; space, digits, paging and up/down keys are handled only in the gateway, with the same rules as the single-backend case.
  - Fusion is weighted RRF plus first-place anchoring (the rules are in the header of `pinyin_merge.rs` and in decision 0009); the snapshot number the frontend sees is assigned by the gateway.
  - Selection is executed on the source backend. Backends that do not have that candidate are reset and the remaining pinyin is replayed. When a lane disconnects, times out or is inconsistent, it drops out and the others continue; the composition is discarded (`CAPABILITY_UNAVAILABLE`) only when no lanes remain.
  - Backends may write the preedit differently (with or without apostrophes): comparison looks only at letters, `consumed_lens` is converted to letter counts, and replay sends only letters.
    The preedit shown to the frontend is in the anchor backend's own form.
  - The event stream does not check the connections of multiple pinyin backends; composition loss is detected on the next call.
- **Multi-engine speech (`speech_engines` with two or more)**: `frontend/speech_multi.rs`; the single-engine path is unaffected.
  - Press sends SpeechPress to every engine at once; a lane that fails is marked `FAILED`, and the others continue as usual (an error is returned only if all fail).
    Release sends SpeechRelease at once. Each lane has its own polling task, which reads drafts while recording and reads the final result after release.
  - `SessionEvents` gains `speech_lanes` (a full snapshot of each lane's state and text; pushed only when it changes) and `speech_choice`.
  - After all channels have ended: if there is no text, `no_speech` is pushed (or a voice error if all failed); if after merging there is only one text, `final_result` is pushed directly
    (merge rules in `frontend/speech_merge.rs` and decision 0007); with two or more, `speech_choice` is pushed (including highlight, countdown, and number of differing positions).
  - `SpeechChoose` RPC: `MOVE` moves the highlight and stops the countdown (the gateway pushes `speech_choice` back); `CONFIRM` confirms an item and pushes `final_result`;
    an out-of-range `index` returns `INVALID_REQUEST`; if there is no such choice or `choice_id` has expired, returns `UNKNOWN_SESSION`.
    If the countdown expires with no action, the gateway automatically selects `auto_index` (the item from the highest-priority engine). Esc uses `SpeechCancel`.
  - The wrap-up cancels each lane once; a lane whose cancel fails is recorded in the pending-cancel list and cancelled again before the next call.
  - Capability state: `AVAILABLE` if all listed engines are available, `DEGRADED` if some are, `UNAVAILABLE` if none are.
  - Per-press engine preference (`SpeechPressRequest.speech_engines`): the intersection of the configuration and the preference, keeping the configured order; only these engines are used for this segment.
    If the intersection is empty, the preference is ignored and all configured engines are used (one warning line on stderr); with a single configured engine, the preference is ignored. See the supplementary section of decision 0007.
  - Tests: `cargo test -p pinshuo-gateway --test client_multi_speech` (merging, choosing, MOVE, countdown, a failed lane, cancel, preference narrowing, a single engine, empty-intersection fallback, no preference, automatic selection).
- **Wrap-up and ENDED semantics (G3 tuning 1)**:
  - Every path that ends a voice segment goes through the same function, `speech::end_segment`: normal end, timeout, cancel, no speech, connection change (capability snapshot, or the probe on release), empty poll reply, frontend dropping the event stream, and release by CloseSession (which shares `release_on_engine`).
  - Before pushing ENDED, the wrap-up cancels on the engine, obtaining a handle on the current connection (via `backend_for`). The upper limit for the backend to become reachable is 1 second
    (covering reconnection during a silent restart). Within that 1 second, if a call does not reach the backend (for example, the connection just dropped and the gateway still holds the old handle), it is retried; if the backend explicitly rejects it, it is not retried. The cancel call itself is subject to the backend's request timeout.
  - A successful cancel, or the backend explicitly reporting that the session does not exist (`UNKNOWN_SESSION`), both count as released. On a normal end, the cancel after confirmation is the latter case.
  - **Meaning of ENDED: when the backend is reachable, the engine has been released once ENDED is sent.** A client that receives ENDED may press again in another session.
  - If the cancel fails or times out (for example, the backend is truly unavailable), it is recorded as pending cancel; the segment still ends, and the frontend is not stuck in the voice state.
    **When the backend is unavailable, ENDED may be sent before the engine is released; the cancel is then completed before the next call.** "The next call" includes voice press, cancel and release, and any pinyin call (pinyin completes it via `live`, without waiting for the backend to reconnect).
  - When a pinyin RPC enters `live`, a GetHealth probe is sent once to the pinyin backend (to confirm the transport connection; same as G2). A pinyin key during speech still sends this GetHealth, but the key, paging and selection themselves are not forwarded to the engine (they return `SPEECH_IN_PROGRESS`). This is accepted by master; the test `pinyin_key_during_speech_is_rejected_before_the_engine_is_asked` checks that the key does not reach the engine.
  - **Engine conflict**: `ENGINE_HELD_BY_PINYIN` and `ENGINE_HELD_BY_SPEECH` both become `ENGINE_BUSY`; the composition and segment of the side that conflicts stay unchanged, and the composition and segment of the other session are also unaffected.
- **G3 declared choices** (listed here; master may change them):
  - Starting voice requires the event stream to be open (results are delivered only via SessionEvents). Without a stream, returns `INVALID_REQUEST`.
  - Cancel succeeds immediately if the local segment has already ended, even if the backend rejects the cancel. A failed cancel is recorded as pending and completed before the next voice, cancel, release or pinyin call.
  - A normal end also cancels once before ENDED (the cancel after confirmation gets a session-not-found reply and is treated as released). This makes every end path go through the same wrap-up;
    the cost is one extra local RPC. The first G3 version did not cancel on normal end; tuning 1 changed it to the current behavior.
  - When the backend is unavailable, ENDED may be sent before the engine is released; the cancel is completed before the next call (see "Wrap-up and ENDED semantics").
  - If the probe on release finds the connection has changed, the RPC returns `CAPABILITY_UNAVAILABLE`, ENDED follows, and no separate `speech_error` is pushed (the RPC has already reported it).
  - If the connection is lost during recognition, the event stream's description may be "Voice session was lost…" or "speech capability unavailable…", depending on whether recognition polling or the capability snapshot notices the change first.
    The error code is always `CAPABILITY_UNAVAILABLE`, and the segment always ends with ENDED.
  - Pinyin keys, paging and selection return `SPEECH_IN_PROGRESS` during speech (the client protocol's comment for that code says the pinyin request is rejected), not `UNHANDLED`.
  - Reset is allowed during speech.
  - Voice error descriptions are all fixed text and contain no recognized text. Description text returned by the backend is not forwarded; it is mapped only to the error codes above.
- **One protocol extension**: `CandidatePage.highlight_in_page` (field 7, the index of the highlighted item within the current page).
  This is an optional field added in G2 with master's approval; it is registered in the contract test `FROZEN_FIELDS`.

## Privacy

Logs and error messages contain only states, addresses, capability names, error codes and backend ids; they never contain recognized text or pinyin content.
The text of gRPC messages returned by backends is not logged; only the status code is kept. Recognized speech text is passed and pushed only in memory and is not written to logs.
Voice error descriptions are all fixed text.

## Directory layout

- `src/config.rs`: TOML configuration, defaults and validation.
- `src/status.rs`: the external status model (capabilities, state, reason, snapshot) and conversion to the client protocol.
- `src/route.rs`: route and capability state computation (pure functions; rules are in the header comment).
- `src/backend.rs`: connection, capability discovery, health checks and backoff reconnection for a single backend.
- `src/gateway.rs`: the `Gateway` handle, the registry, `BackendHandle`.
- `src/error.rs`: error types.
- `src/frontend/`: the frontend gRPC service. `transport.rs` binds and accepts connections, `service.rs` implements `ClientService`,
  `session.rs` holds the session table and release, `pinyin.rs` handles pinyin composition and paging, `speech.rs` handles voice segments (press, release, recognition, cancel, connection loss),
  `events.rs` the SessionEvents stream, `error.rs` business errors.
- `src/main.rs`: command-line entry point.
- `tests/backends.rs`: G1 gate tests.
- `tests/client_pinyin.rs`: G2 gate tests, including two stub-engine tests (needs_reset, orphans) and three binary tests.
  G3 changed one G2 test: `speech_rpcs_are_unimplemented_until_g3`, which asserted that voice RPCs return UNIMPLEMENTED, was replaced by
  `speech_rpcs_reject_unknown_sessions_with_client_errors`, which asserts that unknown sessions return business errors (`UNKNOWN_SESSION`), that an empty session id returns
  `INVALID_REQUEST`, and that neither is a gRPC error.
- `tests/client_voice.rs`: G3 gate tests. The full flow against a fake backend (event order, engine release, no speech), merged commit, pinyin and voice alternating, two sessions competing, missing voice backend and degradation, silent restart while listening and while recognizing; call records of the voice stub (confirmation before ENDED, idempotent cancel, release on close, cancel before the next press after a timeout, completion after a rejected cancel, lost connection reported on release when the connection changed). All waits have an upper bound.
