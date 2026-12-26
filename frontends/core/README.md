# Frontend core (Rust, framework-independent)

The core shared by the fcitx5 and IBus frontends (decisions 0004, 0020). It replaces the original C++ `frontends/common`, which has been deleted. It does not reference any input method framework; framework-specific work (timers, returning to the main thread, preedit, candidate window, commit) is injected by the adapter layers through the traits in `host`.

- fcitx5: `frontends/fcitx5/core` wraps it as a C ABI cdylib; the C++ thin shell (`frontends/fcitx5/src`) only translates between fcitx5 objects and the ABI.
- IBus: `frontends/ibus` depends on this crate directly; its engine is pure Rust.
- The Windows Rust proxy (`frontends/tsf`, a separate workspace) still has its own pinyin state machine and has not been merged here.

Controllers and views are used only on the framework's main thread (`Rc`/`RefCell`, not `Send`). gRPC calls are synchronous calls with a deadline: `block_on(timeout(..))`, so the main thread waits at most one timeout (the limit is passed in by the adapter layer). Background tasks (event streams, timers) return to the main thread through `host::MainPoster`. The process has only one tokio multi-threaded runtime.

Logs record only method names and status codes, never pinyin, candidates or recognized text.

## Modules

| Module | Role |
| --- | --- |
| `host` | Three things the adapter layer provides to the core: timers, returning to the main thread, logging (`UiHost`) |
| `address`, `connection` | Parsing of `PINSHUO_GATEWAY_ADDR` (accepts only `unix:/absolute/path` and `127.0.0.1:port`), and the single connection to the Gateway |
| `client` | Synchronous gRPC calls with deadlines, and event streams (`SessionEventStream`, `PinyinEventStream`) |
| `session` | The session of one input context, usage leases (`SessionLease`), the flags that let pinyin and voice see each other, and the `SessionTable` shared per input context |
| `pinyin` | Pinyin key routing and composition state (`PinyinController`); framework-specific work is injected through `PinyinHost`; `map_key_sym` maps key symbols to virtual key codes |
| `voice`, `voice_view` | Voice state machine (`VoiceController`: hold, tap, Esc, mutual exclusion with pinyin, keyboard handling for multi-engine lanes and the choice card) and where the voice panel is drawn |
| `ui_client`, `card_view`, `candidate_ui` | Client for the UI helper process (`pinshuo-ui`), candidate card, candidate window style (`custom`/`system`); contract `protocol/ui/ui.proto` |
| `status_watcher` | Subscribes to Gateway status |
| `config_files`, `speech_engines`, `pinyin_engines`, `voice_key` | Preference files in `~/.config/pinshuo/`: `speech-engines`, `pinyin-engines`, `voice-key`, `candidate-ui`, etc. |
| `types` | Value types shared across modules |

## Configuration (environment variables take precedence over files)

- `PINSHUO_GATEWAY_ADDR`: Gateway address. If it is missing or invalid, the frontend refuses to load and names the variable in the log.
- `PINSHUO_VOICE_KEY`: hold-to-speak key (X11 key name, default `Alt_R`); otherwise the `voice-key` file is read; an invalid key name falls back to `Alt_R`.
- `PINSHUO_PINYIN_ENGINES`: pinyin backend preference (same syntax as above); otherwise the `pinyin-engines` file is read. It is re-read on every pinyin key press and sent to the Gateway as `PinyinKeyRequest.pinyin_engines` and `PinyinResolveRequest.pinyin_engines`; the Gateway adopts it on the first key press of a composition (decision 0025). With no preference, all pinyin backends configured in the Gateway are used.
- `PINSHUO_SPEECH_ENGINES`: recognition engine preference (ids separated by `,`, `+` or whitespace); otherwise the `speech-engines` file is read. It is re-read on every voice key press and sent to the Gateway in `SpeechPress`. With no preference, all engines configured in the Gateway are used. Continuous recording reads `PINSHUO_SPEECH_ENGINES_CONTINUOUS` or the file `speech-engines-continuous` first and falls back to the preference above (decision 0080).
- UI helper process: `PINSHUO_UI=off` disables it; `PINSHUO_UI_SOCKET` (default `$XDG_RUNTIME_DIR/pinshuo-ui.sock`); `PINSHUO_UI_BIN` (default `pinshuo-ui`; set it to empty to only connect to an existing helper and not launch one); `PINSHUO_UI_PREVIEW=1` (still send Scenes when the helper cannot overlay, to see the effect; the system UI stays as it is). When the helper has no overlay capability, it is not used by default.

## Multi-engine voice (decision 0007)

When the Gateway is configured with more than one voice engine, the frontend receives `SpeechLanes` (the state and text of each lane) and `SpeechChoice` (the results disagree, so the user chooses). Lanes and the choice card are drawn in the helper process; without a helper they are drawn in preedit. While the choice card is open, the voice controller takes over the keyboard: digits 1 to 9 confirm, arrow keys and Tab move, Enter confirms the highlighted item, and Esc cancels; modifier keys pass through, and other keys are swallowed. Stale choices (a smaller `choice_id`, or pushes after confirmation) are ignored.

## Tests

```
cargo test -p pinshuo-frontend-core
```

The tests include a fake Gateway with real gRPC and a fake UI helper process (`tests/common/`, with scriptable responses, stream breaks, late replies and timeouts), about 245 tests in all. They cover the original C++ pinyin scenarios, the voice core, candidate cards, the multi-engine choice card, status watching and the UI helper protocol. Each adapter has its own integration tests: `frontends/fcitx5/tests/run-in-container.sh` and `frontends/ibus/tests/run-in-container.sh`.
