# Decision records

One decision per file, named `NNNN-short-name.md`, numbered in increasing order. Once written, a file is not edited. To overturn a decision, write a new record and mark the top of the old file as "Superseded by ADR NNNN".

Each record contains: context, decision, and consequences (including what was given up).

| No. | Title |
| --- | --- |
| [0001](0001-native-frontend-gateway-containers.md) | Native Frontends, Gateway, and Container Backends |
| [0002](0002-grpc-transport.md) | Transport: gRPC |
| [0003](0003-language-backend-layout-and-source.md) | Language, Backend Layout, and Source of Code |
| [0004](0004-frontend-split-voice-pinyin-fcitx5-ibus.md) | Frontend Split: Voice and Pinyin Installable Separately; Both fcitx5 and IBus Supported |
| [0005](0005-ui-qt-quick-helper-process.md) | Candidate Window and Voice Panel UI: Qt Quick Helper Process |
| [0006](0006-ui-helper-rust-and-ui-protocol.md) | UI Helper Process: Implemented in Rust; Contract Is protocol/ui |
| [0007](0007-multi-engine-speech.md) | Multi-Engine Speech: Recognize Simultaneously, Merge When They Agree, Let the User Choose When They Differ |
| [0008](0008-vocabulary-and-voice-correction.md) | Vocabulary: Hotwords and Voice Corrections Are Engine-Independent; the Gateway Replaces Locally, Then Pushes to Backends That Can Use Them |
| [0009](0009-multi-pinyin-provider-aggregation.md) | Multiple Pinyin Backends: Query Simultaneously, Fuse by Rank, Anchor the First Place |
| [0010](0010-wanxiang-pinyin-provider.md) | Wanxiang Pinyin Backend: librime Driving the Wanxiang Scheme, Running in a Container |
| [0011](0011-system-tray-status.md) | System Tray Shows the Status of the Gateway and Backends |
| [0014](0014-multi-pinyin-visible-participation.md) | Frontend Presentation of Multiple Pinyin Backends: Who Gave the Candidate, Who Is Participating, and Why the Preferred Item Is Preferred |
| [0015](0015-windows-tsf-thin-dll-and-proxy.md) | Windows Frontend: Thin TSF DLL Plus a Proxy Process |
| [0016](0016-windows-frontend-in-rust.md) | Windows Frontend Switched to Rust; Its C++ Implementation Retired |
| [0017](0017-wanxiang-ffi-in-rust.md) | Wanxiang Backend Drops the C Shim; Rust Calls librime's Function Table Directly |
| [0018](0018-multi-pinyin-coverage-first-and-progressive-pages.md) | Multi-Pinyin Backend Ranking: Coverage First, Majority Agreement, Progressive Asynchronous Merging Page by Page |
| [0020](0020-remaining-cpp-plan.md) | Remaining C++: The Plan for Converting fcitx5 and IBus to Rust |
| [0021](0021-segmented-streaming-composition.md) | Segmented Streaming Input: Keystrokes Do Not Wait for Replies; Pending Segments Can Be Revised by Jumping Back to Any Position |
| [0022](0022-input-context-rerank.md) | Input Context: The Frontend Reports the Program and the Text Before the Cursor; the Gateway Reranks Candidates Locally |
| [0023](0023-engine-declaration-annotations.md) | Engine Declarations Changed to Version Plus Labels and Annotations |
| [0024](0024-windows-installer-nsis-not-msix.md) | Windows Release Uses an NSIS Installer, Not MSIX |
| [0025](0025-pinyin-engine-preference.md) | Pinyin Backend Preference: Enable and Disable Dynamically in the Settings Panel, Mirroring Voice |
| [0026](0026-backend-resource-usage.md) | Backends self-report resource usage, shown in the tray panel |
| [0027](0027-speech-majority-default.md) | Multi-engine speech: default to the majority when it agrees, and fold the choice card into one line |
| [0029](0029-backend-auto-discovery.md) | Automatic backend registration: scan the socket directory and generate the engine lists from declarations and priorities |
| [0028](0028-pick-lane-while-recognizing.md) | Multi-engine speech: pick a lane in the comparison panel while recognition is still running, and use its current text immediately |
| [0030](0030-reopen-last-choice.md) | Multi-engine speech: double-tap the record key to reopen the last comparison panel and choose again |
| [0031](0031-open-source-pinyin-samples.md) | Open-source pinyin input method samples: rime-ice (雾凇) and rime-frost (白霜) as Rime scheme variants, qingjian (青简, prototype), libime (prototype) |
| [0032](0032-speech-slot-voting.md) | Multi-engine speech: merge homophones, align by slot and vote, and set the countdown by uncertainty |
| [0033](0033-key-batch.md) | Batch keys: `more_keys`, for evaluation and stress testing |
| [0034](0034-backend-call-traffic.md) | The Gateway measures each backend's call statistics (throughput, latency, failures), shown in the tray panel |
| [0035](0035-backend-periodic-rescan.md) | Periodic backend rescan: registration only grows, and the engine lists are generated from registrations |
| [0036](0036-fuzzy-hotword-correction.md) | Pronunciation-based fuzzy hotword matching: locally in the Gateway, turn fragments that sound like a hotword back into the hotword; LLM correction is not done for now |
| [0037](0037-pinyin-personal-lexicon.md) | Personal pinyin lexicon: the Gateway learns words the user explicitly chose, and uses them to re-rank candidates and inject words for multi-pinyin backends |
| [0038](0038-cli-file-channel.md) | Command line `pinshuo`: edit the settings, voice hotword, voice term, and personal pinyin lexicon files, with no new management protocol; engine start/stop is not done for now |
| [0039](0039-pinyin-engine-profiles.md) | Pinyin engine profiles: switch to a whole group of engines in one click from the settings panel |
| [0040](0040-repeated-diff-shown-once.md) | Choice card: a repeated difference is shown only once |
| [0041](0041-admin-service.md) | Management service: the command line changes the running personal pinyin lexicon through the Gateway's `AdminService`, and edits the file only if it cannot connect |
| [0042](0042-lexicon-on-by-default.md) | The personal pinyin lexicon is on by default: with two or more pinyin backends it learns and generates the lexicon file automatically |
| [0043](0043-settings-vocabulary-page.md) | A "Vocabulary" page in the settings panel: reads and writes the vocabulary files directly, and the UI helper process depends on `pinshuo-config` |
| [0044](0044-lexicon-sentence-correction.md) | Whole-sentence correction from the personal lexicon: substitute the lexicon's spelling into the voted sentence, as a candidate right after it |
| [0045](0045-gateway-owns-microphone.md) | The Gateway captures the microphone itself and pushes the audio to backends through `SpeechAudio` |
| [0046](0046-panel-input-auto-chunk.md) | Panel input: automatic chunking by character, and clicking one character changes only that chunk (withdrawn 2026-12-20, with the frontend engine: only in-place input remains) |
| [0047](0047-prefix-candidate-batches.md) | Panel input: choosing a candidate that consumes only a prefix splits the segment by letters consumed, and the rest is confirmed batch by batch |
| [0048](0048-gateway-mounts-audio-socket-by-default.md) | The Gateway mounts the host's audio socket by default, and warns when the settings disagree |
| [0049](0049-ingest-pull-export.md) | Decision event export: an in-memory buffer in the Gateway plus a pull service; the collector in another container fetches from it |
| [0050](0050-records-center.md) | Records centre: reads the collector's event files, counts input and output by day, and serves an API and a statistics page |
| [0051](0051-scheduled-engine-restart.md) | Scheduled engine restart: a supervisor in the container runs as PID 1, and the Gateway sends restart commands at fixed times set by the user |
| [0052](0052-backend-login-state.md) | Backend login state: a backend reports "login required" through the health check; logging in itself stays outside the protocol |
| [0053](0053-quality-and-engine-comparison.md) | Quality and engine comparison in the records centre, and recording speech that produced no text |
| [0054](0054-segment-reports-and-timing.md) | Pinyin panel selections reported by the frontend, timeouts told from failures, and key/wait/engine timing in speech events |
| [0055](0055-windows-one-click-install.md) | Windows one-click install: Gateway and the Wanxiang backend stay in containers, and the installer sets them up |
| [0056](0056-speech-audio-retention.md) | Speech audio retention: the Gateway keeps each released utterance as a small Opus file on this machine, tied to its decision event by an `utterance_id` |
| [0057](0057-voice-audio-tools.md) | Voice history tools: `pinshuo voice-audio` manages the store, `tools/pinshuo-voice-analysis` reads it and the events and writes a review |
| [0058](0058-utterances-page.md) | Utterances page: the records center lists retained utterances with their text and plays the audio |
| [0060](0060-voice-postprocess.md) | Voice post-processing: one finalize step in the Gateway, rules first, default off (Proposed) |
| [0061](0061-lexicon-sync.md) | Lexicon sync between devices: per-device counters and tombstones, merge in pinshuo-config, opt-in (Proposed) |
| [0062](0062-commit-ledger-and-undo.md) | Commit ledger and undo: a per-context ledger in the frontend core, insert-only first, deletion on fcitx5 only and off by default (Proposed; the local model is replaced by online services in 0068) |
| [0063](0063-double-pinyin-path.md) | Double pinyin as its own input path and provider kind (Proposed) |
| [0064](0064-utterance-lifecycle-and-hooks.md) | Utterance lifecycle and hooks: one named lifecycle per voice input, inline hooks that change the text, tap hooks that only watch (Accepted) |
| [0066](0066-voice-translation.md) | Voice translation: the `LlmHook` translation flow at `Finalizing`, direction chosen on the toolbar, a local CPU model (Hy-MT3-1.8B) in its own container behind a general completion contract, off by default (Proposed; the local model is replaced by online services in 0068) |
| [0067](0067-image-candidates.md) | Image candidates: pictures from the gallery on this machine appear as candidates (prefix and number, or keyword), choosing one puts it on the clipboard and asks the application to paste; off by default; paste by `forwardKey` was measured to fail in Chrome and Firefox, so the notice fallback comes first (Proposed) |
| [0068](0068-voice-translation-online-services.md) | Voice translation through online services: Azure AI Translator and the free Google endpoint, called by the Gateway; the local model container of 0066 is removed, the text now leaves the machine (Accepted) |
| [0069](0069-translation-settings-on-the-page.md) | Voice translation is set on the settings page: the switch, the service, its address, region and key are files the Gateway reads on every utterance, `gateway.toml` is the fallback; the key is a password field that can show it (Accepted) |
| [0070](0070-utterance-id.md) | One id per recognition: the Gateway sends a GUID with every press, backends echo it in poll results, a result with another id is not used (Accepted) |
| [0071](0071-pinyin-lifecycle.md) | Pinyin lifecycle: one lifecycle per commit attempt (`Composing`, `Committed`, five outcomes), kept by the frontend core; pinyin decisions and outcome counts hang on the same tap edges as voice; a caret event does not end the window (Accepted) |
| [0072](0072-pinyin-fusion-and-shaping-stage.md) | Pinyin candidate pipeline: the fusion strategy is chosen from a built-in list, the shaping steps after it (personal lexicon, context rerank, sentence correction) keep a fixed order and each gets a switch; one first-place rule spans them all (Accepted) |
| [0073](0073-configurable-themes.md) | Colour themes are data: the five built-in themes are JSON files compiled in, custom themes are `<id>.json` files in the config directory's `themes` folder, rescanned while running by the card, the settings panel and the command line (Accepted) |
| [0074](0074-macos-frontend.md) | macOS frontend: one InputMethodKit process in Rust linking the frontend core, pinyin first with the system candidate window, Gateway and Wanxiang in containers over loopback TCP as on Windows, arm64 images, signed `.pkg` (Proposed) |
| [0075](0075-theme-library-from-the-theme-site.md) | A theme library: the theme site publishes `/pinshuo/themes.json` (each theme inline), and `pinshuo theme search/install/remove` and the settings panel's 主题库 search it and install themes as custom theme files, downloading only when asked (Accepted) |
| [0076](0076-host-services-minimal-edition.md) | Host services: a container-free minimal edition on Linux, Gateway and Wanxiang as systemd user services in one `pinshuo-services` package, the mode chosen by `pinshuo-install.sh --mode host\|container`; pinyin only, Windows and macOS stay on containers (Accepted) |
| [0077](0077-azure-live-transcribe-engine.md) | A second Azure speech engine, `azurelive`: `gpt-live-transcribe` over the realtime WebSocket, with its own configuration, one reused connection and the vocabulary as keywords (Accepted) |
| [0078](0078-release-key-continuous-recording.md) | Release-key continuous recording: tap the voice key to start and again to end; the Gateway splits sentences at pauses and each one is committed at once into the focused field; Ctrl with the voice key, or the setting `voice-key-mode = toggle`; hold to speak stays the default (Accepted) |
| [0079](0079-continuous-recording-silence-timeout.md) | Continuous recording ends after a silence timeout (`voice-idle-timeout`, default 30 s), shown as a countdown ring in the voice panel |
| [0080](0080-continuous-recording-own-engines.md) | Continuous recording can use its own speech engines (`speech-engines-continuous`); unset, it follows `speech-engines` (Accepted) |
| [0081](0081-continuous-recording-stop-keys.md) | More keys end a continuous recording (`voice-stop-keys`, default Return, at most ten counting the voice key); a stop key is kept from the application (Accepted) |
| [0082](0082-recording-marker.md) | The audio retention store holds an empty `.recording` file while something is being recorded, so a reader can react before the audio is written (Accepted) |
| [0083](0083-choose-microphone.md) | The microphone for voice input is a setting, `default` or one capture device, applied by the Gateway from the next recording (Accepted) |
| [0084](0084-tinyasr-experimental-backend.md) | tinyasr as an optional, unpublished speech engine: the GPL recognizer runs as its own process, the Gateway's vocabulary is its hotword list (Proposed) |
| [0085](0085-macos-voice.md) | Voice on macOS: the input method records and streams the audio to the Gateway (Proposed) |
| [0086](0086-lan-gateway.md) | A Gateway on another machine of the home network, over plain TCP to a private address (Proposed) |
| [0087](0087-opentelemetry-metrics.md) | The Gateway can export backend call metrics with OpenTelemetry (OTLP over HTTP); off by default, ids, outcomes and durations only (Proposed) |
| [0088](0088-voice-choice-fork-view.md) | The voice choice card shows the shared sentence with its forks, and a sentence picked fork by fork can be committed (Proposed) |
| [0089](0089-no-pinyin-fork-view.md) | Pinyin gets no fork view: composing across engines rescued 1% to 2% of test sentences beyond the candidate list (Accepted) |
| [0090](0090-commit-options-after-button.md) | Suffix and translation can be switched for one sentence after the commit button of the fork view (Proposed) |
| [0091](0091-fork-marks-and-confirmed-audio.md) | A confirmed sentence records where the results differed and what was picked by hand, and its audio can be kept longer (Proposed) |
| [0092](0092-voiceprint-vote.md) | An optional local service votes at the forks from the sound of the person's voice, and the recommended route weighs engines by how often they are picked (Proposed) |
| [0093](0093-macos-apple-speech.md) | A frontend can recognise a lane of its own; on macOS Apple's recognizer joins the other engines on the choice card (Proposed) |
| [0094](0094-windows-voice-in-the-proxy.md) | Voice on Windows: the proxy records and runs the frontend core's voice controller, the DLL only reports the voice key; right Alt by default (Proposed) |
