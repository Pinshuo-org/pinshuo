# Plan for decision 0066: voice translation

Decision: [0066](../decisions/0066-voice-translation.md) (Proposed). Updated 2026-12-20. A plan changes as work goes on; the decision does not. It shares step 1 and the contract with the plan for ADR 0065 (selection actions, `docs/decisions/0065-selection-actions.md`), which has no plan file yet. **Nothing below the first row is started.** The owner answered the decision's five questions on 2026-12-20 (a second more is fine, commit the source text on failure, the direction survives a restart, directions are a list from the start, the model is not in the installer); they are folded into the steps below. One small question remains in the decision (where the list is edited); step 1 does not depend on it. The owner wants no language besides Chinese and English for now (2026-12-20).

## Status

| Step | State |
| --- | --- |
| 0. Decision, measurement, licence check, evaluation scripts | Written 2026-12-20, not committed: `docs/decisions/0066-voice-translation.md`, `docs/research/voice-translation.md`, `docs/compliance/translation-models.md`, `tools/translate-eval/`. The measurement is one machine, 31 synthetic sentences, clean text |
| 1. Gateway chain outside the session lock (no translation, no behaviour change) | Done 2026-12-20, not committed: `gateway/src/frontend/finalize.rs` and the six sites; tests in `client_voice` and `client_multi_speech`. See the notes under step 1 |
| 2. Protocol and settings | Done 2026-12-20, committed with step 2: `protocol/postprocess/`, `SpeechPressRequest.translate`, `SpeechFinal.translation`, `crates/pinshuo-config/src/translate.rs` and the two settings. Three parts moved to later steps, see the notes under step 2 |
| 3. Gateway translation hook against a fake service | Not started |
| 4. Translation container | Not started |
| 5. Frontend: setting, toolbar button, panel hint | Not started |
| 6. Settings page | Not started |
| 7. Evaluation on recognition output; latency with the recognition containers busy; tune the deadline | Not started |
| 8. Documentation, model download, release | Not started |

## Steps

Each step is its own change with its own tests; a step does not change behaviour until the switch is on, and from step 3 the switch is off by default.

### 1. Run the Gateway chain outside the session lock (no behaviour change)

The risk of the whole feature is here, so it goes first and alone. `push_final` and `send_final` are synchronous and run with the session's `tokio` mutex held, at six sites (`speech.rs`, `speech_multi.rs`: `try_finish`, countdown auto-select, `choose`, `pick_lane`, `choose_reopened`, and the single-engine path). Waiting for a model there would stop the session from handling keys, cancels and focus changes. ADR 0065 (selection actions) needs the same thing, so this step is written for any model hook, not for translation.

- No change to `crates/pinshuo-chain`: `LlmHook` and `Chain::run` stay synchronous (decision item 5).
- `gateway/src/frontend/speech.rs`: split the emit path in three: under the lock, take the text, the direction and the lifecycle stage; release it and run `Chain::run` in `spawn_blocking`, bounded by a small semaphore shared by all sessions (full means the model hook is skipped); lock again, check the segment is still the current and live one, push. With no model hook in the chain the middle step is skipped and the code path is today's.
- Tests, for each of the six sites, with a test `Completer` that waits on a signal: a second press, a cancel (Esc), a focus loss and a closed session during the wait each end the utterance and send no stale `SpeechFinal`; the lifecycle outcome is the one the table gives (`Cancelled`, `Lost`, `Failed`). With no model hook, every existing test in `client_voice` and `client_multi_speech` passes unchanged.
- Done when: the six paths are covered, the existing suite is green, and the lock is shown (by a test) not to be held during the wait.

What was built, and where it differs from the text above:

- The seam is `VoiceFinalizer` (`gateway/src/frontend/finalize.rs`): a synchronous `fn finalize(&self, text: String) -> String`, served with `FrontendListener::serve_with(gateway, Some(finalizer))`. `serve` passes `None`, and then every path is the one that ran before. Step 3 puts the `Chain` with the `LlmHook` behind it and widens the signature (the direction).
- The wait happens **before** the lifecycle enters `Finalizing`, not after. `Finalizing` means "`SpeechFinal` is out" and allows only `Failed`; entering it first would have made a cancel during the wait impossible. So a cancel, a focus loss, a closed session or a lost stream during the wait use the moves the table already has (`Cancelled`, `Lost`, `Failed`), and the lifecycle table did not change. The segment carries `emitting: true` during the wait; a second press, release, choose, tap or countdown is refused while it is set.
- The order is rules first, finalizer last: the rule hooks (`finalize_speech`) run under the lock before the wait, and the text the finalizer returns is pushed without the rules touching it again. (ADR 0066 declares the model `last`.)
- Six sites, one helper each: the single-engine path (`defer_final` with `After::Ack`), the four multi-engine sites through `emit_and_end` (`try_finish`, countdown, `choose`, `pick_lane`), and the reopened card (`defer_reopened`, which has no segment: its pending push is dropped by a new press, a cancel, a closed session or a different event stream).
- Bounds: two finalizers at once over all sessions (`finalize::SLOTS`; busy means the text goes out unchanged), at most 10 s of waiting (`finalize::MAX_WAIT`), a panic or a timeout gives back the source text.
- The engines stay held during the wait (the ack and the lane release come after the push). With about a second of wait that is acceptable for one person's dictation; if step 7 shows it is not, the ack can move before the wait.
- Tests: `client_voice` (single engine: off the lock, three ways out, panic) and `client_multi_speech` (all five multi-engine sites, each with the committed text, the refused actions, and cancel / close / dropped stream; the reopened card with a new press; panic). The lock test fails when the lock is held during the wait (checked by holding it on purpose). The lifecycle **outcome** of each way out is not visible at the Gateway's edge, so the tests check the observable result (no stale `SpeechFinal`, the engines freed, `ENDED` where a segment exists); a forbidden lifecycle move would be a `debug_assert` failure in these builds. The slot limit is not tested: with one fake engine held during the wait a second utterance cannot start.

### 2. Protocol and settings

- `protocol/postprocess/postprocess.proto` and a README: the general `Complete` service (decision item 3); the same contract is what ADR 0065 needs. The feature the container declares (ADR 0023) is registered in `protocol/engine/features.md`. Frozen-list test `crates/pinshuo-proto/tests/postprocess_contract.rs`, as `ingest_contract.rs`.
- `protocol/client/client.proto`: `SpeechPressRequest.translate = 4` (a string, the direction, empty for off), `SpeechFinal.translation = 3`, new `LifecycleHooksStatus` fields after 14 for the translation hook (configured, active, counters: translated, skipped, timed out, failed). All optional; update `client_contract.rs`. Numbers are checked against the file when the change is made.
- `crates/pinshuo-config`: settings `voice-translate-directions` (a list of `<source>-<target>` codes, default `zh-en,en-zh`) and `voice-translate` (`off` or one entry of the list; persistent), with a table of the languages a code may name and the full name for the instruction (only `zh` and `en`; read loose, write strict, ADR 0038), and the settings-table count; the panel's own table in `frontends/ui/src/settings_panel.rs` and its test `panel_choices_and_defaults_agree_with_the_shared_settings_table`; `skills/pinshuo/references/settings.md` regenerated with `pinshuo config list --json`.
- Done when: the contract tests, `cargo test -p pinshuo-config -p pinshuo-cli -p pinshuo-proto` pass and the generated reference matches.

What was built, and where it differs from the text above:

- `protocol/postprocess/postprocess.proto` (package `pinshuo.postprocess.v1`) and its README. `PostprocessService` has `GetCapabilities` and `GetHealth` (the engine messages, imported, not copied) and `Complete(instruction, text, deadline_ms)`, answered with `status` (`DONE`, `REFUSED`), `text`, `elapsed_ms`. Frozen list: `crates/pinshuo-proto/tests/postprocess_contract.rs`, which also checks that the declaration messages are the engine ones and that a container declaring only `translation` validates.
- The feature is `feature.pinshuo.dev/translation` (revision 1) with the label value `pinshuo.dev/kind: postprocess`, registered in `protocol/engine/features.md` and `feature::KNOWN`; `validate` now accepts "pinyin, voice or translation". **`ENGINE_PROTOCOL_MINOR` is not raised:** no engine rpc or message was added, which is the narrower trigger `features.md` gives, and ADR 0052 and the double-pinyin note already claim minor 5 for their own changes. If the other reading (every feature raises it) is wanted, it is one number and one line in `features.md`.
- `client.proto`: `SpeechPressRequest.translate = 4` (string), `SpeechFinal.translation = 3` and the enum `TranslationStatus` (`UNSPECIFIED`, `APPLIED`, `SKIPPED`, `TIMED_OUT`, `FAILED`); frozen in `client_contract.rs`, described in `protocol/client/README.md`. Every struct literal in the workspace got the new field (`translate: String::new()` in `frontends/core/src/client.rs` until step 5 wires the setting).
- **Not done here: the new `LifecycleHooksStatus` fields.** Nothing writes them until the Gateway has the hook (step 3), and a field no code fills is a field that can be wrong. Step 3 adds them (numbers after 14, checked against the file then), with the counters.
- Settings: `voice-translate` (`Kind::Direction`: `off` or one direction, default `off`) and `voice-translate-directions` (`Kind::Directions`, default `zh-en,en-zh`), the table of languages (`zh` Chinese, `en` English) and the parsing in `translate.rs`. Read loose, write strict. `Store::set` refuses a `voice-translate` that is not in the list; `Store::translate_direction()` is what readers use, and returns `None` (off) when the list was shortened after the choice was written.
- **Not done here: the settings panel table** (`frontends/ui/src/settings_panel.rs`). The panel has no entry for these keys until the settings page exists (step 6); its agreement test lists the keys it covers and passes unchanged. Step 6 adds the entries and extends the test.
- `skills/pinshuo/references/settings.md`: the two rows were added by hand in the generated format. The file as a whole has drifted from `pinshuo config list --json` already (`voice-position` shows other values); regenerating it is a separate change.

### 3. Gateway translation flow against a fake service

- `[gateway] voice_translate = false` and the service socket, in `config.rs`, `deploy/gateway.example.toml`, `gateway/README.md`.
- The real `Completer` (blocking client of the `Complete` contract, bounded by the request deadline) and the translation flows: per utterance, `Flow::translate("voice-translate", "English")` or `"Chinese"` by the direction kept with it, with the deadline and window of decision item 6 (`1.0 s + 40 ms per character`, at most 8 s, 2 to 175 characters) and a growth limit of about 8 for `zh-en`; declared `last` after the rule hooks. The `Completer` records why it failed in a cell the emit path reads after the chain (`LlmHook` turns every failure into `Skip` and keeps no reason). The reopened choice card uses the direction stored with its utterance (decide where it is stored when this step starts; the lane texts of a reopened card are already stored).
- A fake completion service for tests (a small server in the test code that can answer, stall, fail, refuse and answer with something very long). Tests: off, on with each direction, timeout, error, service missing, text outside the window, an answer over the growth limit (and that a correct `zh-en` answer of ratio 5.9 is kept), a sensitive field (not called), the deadline never longer than the remaining `speech_final_timeout_ms`, the log line has no text, the decision log and the corpus keep the source text (as ADR 0060).
- Done when: with the switch off every existing test is unchanged, and the new tests pass on all six paths.

### 4. Translation container

- `backends/translate/`: Rust adapter that speaks the `Complete` contract and talks to `llama-server` on `127.0.0.1` inside the container; instruction, blank line and text as one user message; greedy; output length limit; a request that exceeds its deadline stops the generation. `Containerfile`: `llama.cpp` at a pinned tag, CPU build, `LLAMA_OPENSSL=OFF`, runtime stage from `scratch` the way the Gateway image is built (AGENTS.md), `pinshuo-init` as the entry point, `pinshuo-healthcheck`. The model is mounted, not copied. MIT notices for `llama.cpp` in the image.
- `deploy/compose.yaml`: profile `translate`, `network_mode: none` (check that the Unix socket in the shared volume is all the container needs), the model directory variable (like `PINSHUO_SENSEVOICE_MODEL_DIR`), limits in `deploy/limits.env` (memory about 3 GB, CPU limit to be set from step 7), `deploy/pinshuo.sh` `build`, `up` and `status` know the service. `tools/pinshuo-probe` gets a profile for it.
- Tests: adapter against a fake `llama-server` (answers, stalls, returns garbage, returns nothing) in CI; the real model on the local machine only, not in CI (needs 1.3 GB and a CPU).
- Done when: `probe` passes against the running container, the image has no `libssl`, a stalled request is cut at its deadline, and the container started without network still answers.

### 5. Frontend: setting, toolbar button, panel hint

- Frontend core (`frontends/core`): reads `voice-translate`, sends it with each press, keeps the `translation` status from `SpeechFinal`, shows it in the voice panel once (`voice_view.rs`, `ui_client.rs`); a frontend that cannot show it ignores it.
- Toolbar (`frontends/ui/src/toolbar.rs`, QML): a button that cycles `off` and the directions of the list, labelled with the current direction, shown only when the Gateway reports the hook as configured. Unlike the suffix button this one writes the persistent setting `voice-translate`, not a temporary override (decision item 2, decided by the owner).
- Tests: the frontend core suite in `docs/testing/pinyin-input-requirements.md` gets new numbered requirements from C31 (the direction is sent on every press; a toolbar change affects only the next press; the hint is shown once; an unknown or missing status is ignored). UI tests run in the container only (AGENTS.md); `real-desktop.sh` only with the owner's consent.
- The fcitx5 and IBus shells use the shared core. The Windows (TSF) frontend has no voice in the first version, so it gets nothing here.
- Done when: `cargo test -p pinshuo-frontend-core` and the container UI test suite pass.

### 6. Settings page

The hook appears in the lifecycle page with its stage, deadline rule, "sends data out: no", switch and the four counters (ADR 0064 item 4, steps 6 and 8). The `voice-translate` and `voice-translate-directions` settings are shown and edited with the same page; with only `zh-en` and `en-zh` possible, the list can be reordered or cut to one direction. Tests as for the other hooks (`frontends/ui` settings tests; the two tests that already failed before ADR 0064 step 8 stay as they are and are reported, not hidden).

### 7. Evaluation on recognition output, latency under load, tuning

- Real recognition output was not measured. Use `tools/vocab-corpus` (synthetic text, synthesized speech, local recognition): run the corpus through the engines, then through the translation container, and compare with the reference translation of the source sentence. Record the results in `docs/research/voice-translation.md`. No real user speech, no real history.
- Measure latency with the recognition containers running a request at the same time, in a CPU-limited container, at 4 and at 2 threads. Set the container's CPU limit and the deadline rule from the result; change decision item 6 if the numbers do not hold.
- A decision on `Q8_0` against `Q4_K_M` is only reopened if the evaluation on recognition output shows a gap that matters.
- Done when: the research note has the results and the deadline rule in the decision matches them.

### 8. Documentation, model download, release

- The download command (decided: the model is not in the installer): a `pinshuo` CLI subcommand (for example `pinshuo translate-model fetch`) that fetches the pinned file into the model directory the compose profile mounts, checks SHA-256, writes the model's `LICENSE.txt` and a notice beside it (`docs/compliance/translation-models.md`), and refuses to overwrite a different file. `deploy/pinshuo-install.sh` and the Windows script do not fetch it. Test without network, with a local file standing in for the download, like `install-dry-run.sh`.
- `Pinshuo.Docs`: a page on translation (what it does, that it is local, what it costs, how to turn it on and off, how to read the hint). `AGENTS.md`, `README.md`, `protocol/` READMEs, `skills/pinshuo/SKILL.md`.
- The architecture diagram in `docs/architecture/` and its copy in `Pinshuo.Docs`.
- `.release/images.conf` and the release workflow get the image only after a decision to publish it.

## Risks

| Risk | Where it shows | Handling |
| --- | --- | --- |
| The session lock is held while the model runs, or a stale `SpeechFinal` is pushed after a cancel | Step 1 | Step 1 alone, tests for every path and every way out of the wait; blocking threads bounded by a semaphore |
| Translation is slower than the measurement: slower CPU, recognition running at the same time, a cold start from disk | Steps 4, 7 | Measured in step 7 under load; CPU and memory limits set from it; the deadline falls back to the source text; the status is shown |
| `LlmHook` throws away a correct `zh-en` translation as a runaway (default growth limit 4, measured ratios up to 5.9) | Step 3 | Growth limit about 8 for `zh-en`, and a test with a ratio of 5.9 |
| The model does badly on unpunctuated, homophone-wrong recognition output | Step 7 | Not known. If it is bad: a punctuation and cleanup rule step before it (ADR 0060), or a larger model, or the feature stays off by default for engines that do not punctuate |
| Memory: 1.9 GB resident beside the recognition containers | Step 4 | Memory limit; the container is a compose profile, not part of the default stack |
| The person forgets the direction is on and dictates into the wrong language | Step 5 | The direction survives a restart (decided), so the toolbar button always shows it |
| A text with instructions makes the model produce other text | Step 3, 4 | Output limited in length and never interpreted (decision item 10); three probes only, so the evaluation in step 7 includes more |
| The source text is committed when translation fails, in the wrong language | Step 3, 5 | Accepted by the owner; one-time hint in the panel |
| `llama.cpp` changes quickly; the pinned tag stops being buildable or the model format changes | Step 4 | Pin a tag and the model by SHA-256; rebuild and re-measure at each upgrade |
| Licence of the weights changes in a later revision | Step 8 | Pin the revision; read the card again at each update (`docs/compliance/translation-models.md`) |
