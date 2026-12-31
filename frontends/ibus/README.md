# IBus frontend

The IBus engine process `ibus-engine-pinshuo` is **pure Rust** (decisions 0004 and 0020) and talks to the Gateway over `protocol/client/client.proto`.
The engine subclasses `IBusEngine` with glib-rs and hand-writes the FFI for libibus's C interface (`src/ffi.rs`). The framework-independent core is the Rust crate `../core` (`pinshuo-frontend-core`: sessions, the voice state machine, the pinyin state machine, the Gateway client), which is shared with the other frontends.
There is no C or C++ code any more, and no dependency on gRPC or the protobuf C++ library. CMake is only used for installing and packaging (see below); it compiles nothing. Everything is built and tested in podman containers.

## Layout

```
frontends/ibus/
├── Cargo.toml            package pinshuo-ibus: library pinshuo_ibus, binary ibus-engine-pinshuo, example ibus-harness (the "application" used by the tests)
├── CMakeLists.txt        install and packaging only (LANGUAGES NONE): calls cargo build, install() into three components, CPack for RPM and DEB
├── cmake/PinshuoPackaging.cmake   packaging function. Copied from ../common/cmake, with the core-library parameters removed (the core is statically linked into the engine)
├── Containerfile         test image (Fedora: rust, ibus-devel, rpm-build, cmake)
├── Containerfile.debian  DEB check image (Debian 13 + rustup)
├── icons/pinshuo.svg     icon (copied from ../common/icons)
├── src/
│   ├── main.rs           arguments, environment, connecting to the Gateway, startup checks, registering the two engines
│   ├── ffi.rs            libibus FFI declarations, measured layout numbers, layout check
│   ├── engine_base.rs    GObject subclassing wrapper for IBusEngine (virtual function slots, catch_unwind, safe methods for preedit, candidate list and buttons)
│   ├── engine.rs         PinshuoEngine: key dispatch, focus and session, the settings button
│   ├── host.rs           connects the core crate's UiHost/PinyinHost/VoiceHost to IBus (preedit, candidate list, commit, timers, handing work back to the main thread)
│   ├── keys.rs           hotkey name parsing, modifier masks
│   ├── pinshuo.xml.in    component file template (pinyin plus voice)
│   └── pinshuo-voice.xml.in  component file template (voice only)
└── tests/
    ├── run-in-container.sh   engine | unit | scenarios | package | package-deb
    ├── harness/              scenarios (a Rust example program that plays the application through the real libibus)
    ├── package-check.sh      RPM build, contents, dependencies, install steps
    ├── package-check-deb.sh, package-deb.sh   same, for DEB (Debian 13 container)
```

## Two engines, two component files

The IBus engine is an independent process started by `ibus-daemon`, and only one engine is current at a time. So pinyin and voice run in the same process and share one session.
One executable provides two engines, selected with `--engine pinshuo|pinshuo-voice` (plus `--ibus` when the daemon starts it). Each has its own component file, so they can be installed separately:

| Engine | Component file | Behavior |
| --- | --- | --- |
| `pinshuo` (拼说, Pinshuo) | `pinshuo.xml` (installs component `pinyin`) | pinyin plus voice |
| `pinshuo-voice` (拼说语音, Pinshuo Voice) | `pinshuo-voice.xml` (installs component `voice`) | voice only; all other keys pass through (returns FALSE), normal typing is unaffected |

Install components: `common` (`libexec/ibus-engine-pinshuo` and the icon), `pinyin`, `voice`. The last two packages depend on `common`. The core library is statically linked into the engine; there is no separate `.so`.
The `<exec>` and `<icon>` of both component files point at the installed paths (`<icon>` is `share/icons/hicolor/scalable/apps/pinshuo.svg`, owned by the `common` component).

**Release packages**: RPM `pinshuo-ibus-common`, `-pinyin`, `-voice`; DEB with the same names. `voice` and `pinyin` recommend (Suggests) `pinshuo-ui` (the UI helper process, a separate package; see `frontends/ui/README.md`). Shared-library dependencies (libibus, glib, etc.) are computed from the ELF files by rpmbuild or dpkg-shlibdeps.

```
cmake -S frontends/ibus -B build -G Ninja -DCMAKE_BUILD_TYPE=Release -DCMAKE_INSTALL_PREFIX=/usr
cmake --build build              # runs cargo build --release --locked (output directory = $CARGO_TARGET_DIR, default inside the build directory)
cmake --install build --component common|pinyin|voice
(cd build && cpack -G RPM)       # the package is unsigned; sign it before release
(cd build && cpack -G DEB)       # requires -DPINSHUO_PACKAGE_MAINTAINER="Name <email>" at configure time; without it cpack fails
```

The host needs cargo (rustc 1.92 or newer, required by glib-rs 0.22) and the libibus and glib development packages. Checks:

```
bash frontends/ibus/tests/run-in-container.sh package        # RPM (Fedora container)
bash frontends/ibus/tests/run-in-container.sh package-deb    # DEB (Debian 13 container)
```

Both install in the order "voice only, add pinyin, remove pinyin, remove all, pinyin only". At each step a real `ibus-daemon` starts, the daemon starts the installed engine process from the installed component files, and the scenarios run. The checks also cover what each package contains and depends on (the engine depends on no gRPC, protobuf or libstdc++).

## Voice is not global on IBus

This is a limit of IBus, not a gap in the implementation (decision 0004, item 5, verified by running it): the daemon sends keys only to the current engine of the current input context, and an engine cannot register its own global hotkey.
So voice is only available while Pinshuo or Pinshuo Voice is the current engine. With another IBus input method, voice has no entry point. Users who need global voice should use fcitx5.

Another observation, backed by the source code: `SetEngine` (which sets the engine for a single input context) is rejected by the daemon when `use-global-engine` is enabled (`_ic_set_engine` in `bus/inputcontext.c`). The global engine is the default mode, so the tests use `SetGlobalEngine`. Users who turn off the global engine use a per-context engine; that path is not tested.

## Behavior

- Hotkey: the default is right Alt. `PINSHUO_VOICE_KEY` or the config file `~/.config/pinshuo/voice-key` overrides it (the "快捷键" (Shortcuts) page of the settings panel writes that file). The environment variable takes precedence and uses IBus key names, such as `Shift_R`. The engine reads it once at startup, then re-checks at most once per second on each key press, so changing the key in the settings panel needs no restart (an environment variable change does need an engine restart). Pressing sends `SpeechPress`, releasing sends `SpeechRelease`, and the result is committed through `SessionEvents`. A short tap (150 ms) does not flash the UI, errors show a brief hint, and Esc cancels. This matches fcitx5, since both use the same core crate's `VoiceController`.
- Pinyin: letters start a composition; space and digits 1 to 5 select a candidate; other keys that have a virtual key go to the Gateway. The candidate list shows only the one page the Gateway returns. Keys with Shift, Ctrl, Alt or Super go back to the application. During pinyin composition, the voice key goes back to the application.
- Double-tapping the voice key does not record; it reopens the previous chooser card (decision 0030, logic in the shared frontend core).
- Multi-engine chooser card: while the card is open, the keyboard goes to voice (digits, arrows, Tab, Enter; with the fork view showing, the arrows move among forks and readings and a digit goes to a fork, decision 0088); modifier keys go back to the application; other keys are handled on press and swallowed on release. IBus's chooser has no candidate list, so mouse selection only works when the helper process draws the chooser card.
- Session: one session per engine instance. On focus-out or disable, pinyin sends `PinyinReset` before releasing, and voice stops the event stream and releases. The last release sends `CloseSession`.
- Threads: `PinyinKey` is a synchronous call that blocks on the GLib main thread, with a 700 ms deadline (voice `SpeechPress/Release` has 1.5 s). The `SessionEvents` stream receives events on the core's tokio thread and hands them back to the main thread via `glib::idle_add_once`. While the main thread is blocked, events queue and are processed after it returns, so none are lost and there is no deadlock (verified by the `pinyin-during-voice-stream` scenario).
- Address: `PINSHUO_GATEWAY_ADDR` only accepts `unix:/absolute/path` and `127.0.0.1:port`; if it is missing or invalid, the engine does not start. The daemon passes its own environment to the engine when it starts it, so set this variable in the environment that starts `ibus-daemon`.
- UI helper process: the voice panel is drawn inside the helper when the helper can overlay the display; otherwise it is drawn in the preedit. The engine process is started by `ibus-daemon` and inherits the daemon's environment. Starting the helper needs the graphical session variables (`WAYLAND_DISPLAY`, `DISPLAY`) in the daemon's environment; without them it falls back to the preedit.
- Settings: the engine registers a "设置…" (Settings…) button in IBus's property panel. Clicking it opens the settings panel (the pinyin engine opens the pinyin page, the voice engine opens the voice page).
- Logging: uses glib's `g_message`/`g_warning` with domain `pinshuo`. Only method names, error codes and states are logged, never recognized text or pinyin.

## Three layers of FFI protection

IBus has no Rust bindings, so the struct layouts and function declarations in `src/ffi.rs` are hand-written. When the engine subclasses `IBusEngine`, an `IBusEngineClass` virtual function slot that is off by one means the daemon calls a different function. So there are three layers:

1. **Runtime check**: `ffi::verify_layout()` runs at engine startup. It uses `g_type_query` to get the instance size and class size of `IBusObject`, `IBusService` and `IBusEngine` in the running libibus, and compares them with `size_of` for the Rust structs. On a mismatch it **refuses to start** (exit code 1; the log states which type and the two numbers), rather than running with a misaligned vtable. It catches structs that grew or shrank in an ibus upgrade.
2. **Layout unit tests** (`cargo test --lib`, 12 tests): use `offset_of!` to check the offset of every field and virtual function slot, the size of every struct, the bit masks and the key-value constants. The numbers come from "Measured numbers" below. They catch same-size reordering (swapped slots), which the runtime check cannot see. Two more tests run against the real libibus: one checks `g_type_query`, and one checks key name resolution (`ibus_keyval_from_name`).
3. **End-to-end tests against a real ibus-daemon**: every FFI function (preedit, candidate list, commit, properties, key events, focus) is called by the real daemon in the scenarios.

Function prototypes (parameter count and types) cannot be checked at runtime. They rely on comparison with the header, the real calls in the unit tests, and the end-to-end tests.

### Measured numbers, and re-measuring after an ibus upgrade

The numbers come from a temporary C program run against ibus 1.5.35 (Fedora 45, x86_64), which takes `sizeof` and `offsetof` of the `<ibus.h>` types. The program is not checked in (no C files are kept in the repo).

| Type | sizeof |
| --- | --- |
| `IBusObject` | 40 |
| `IBusObjectClass` | 200 |
| `IBusService` | 48 |
| `IBusServiceClass` | 264 |
| `IBusEngine` | 88 |
| `IBusEngineClass` | 456 |
| `IBusRectangle` | 16 |

Key offsets: `IBusObject.flags` 24, `priv` 32; `IBusService.priv` 40; `IBusEngine.priv` 48, `enabled` 56, `has_focus` 60, `cursor_area` 64, `client_capabilities` 80;
`IBusObjectClass.destroy` 136, `pdummy` 144; `IBusServiceClass` 200, 208, 216, 224, 232; the virtual function slots of `IBusEngineClass`:
`process_key_event` 264, `focus_in` 272, `focus_out` 280, `reset` 288, `enable` 296, `disable` 304, `set_cursor_location` 312, `set_capabilities` 320, `page_up` 328, `page_down` 336, `cursor_up` 344, `cursor_down` 352, `property_activate` 360, `property_show` 368, `property_hide` 376, `candidate_clicked` 384, `set_surrounding_text` 392, `process_hand_writing_event` 400, `cancel_hand_writing` 408, `set_content_type` 416, `focus_in_id` 424, `focus_out_id` 432, `pdummy` 440.
Constants: `SHIFT` 1, `LOCK` 2, `CONTROL` 4, `MOD1` 8, `SUPER` 67108864, `HYPER` 134217728, `META` 268435456, `RELEASE` 1073741824; `CAP_PREEDIT` 1, `CAP_LOOKUP` 4, `CAP_FOCUS` 8; `VoidSymbol` 16777215.

**Re-measuring after an ibus upgrade** (when the `ibus-devel` version changes, or when `verify_layout` makes the engine refuse to start):

1. In a container with the new `ibus-devel`, write a temporary C file (outside the repo) that does `#include <ibus.h>`. For each type in the table above, print `printf("%zu", sizeof(T))`; for each field and slot, print `printf("%zu", offsetof(T, field))`; then print the constant macros above.
   Compile with: `gcc measure.c $(pkg-config --cflags --libs ibus-1.0) -o measure`.
2. Compare item by item with `mod measured` in `src/ffi.rs` and the offset assertions in `mod tests`. If anything changed, first check what the new header changed (new slots usually appear before `pdummy` and shift the offsets after them). Then update the struct definitions in `ffi.rs`, the `measured` constants and the test numbers, all three together.
3. `bash frontends/ibus/tests/run-in-container.sh`: all 12 unit tests and 17 scenarios must pass.
4. If the signature of a slot in the new `IBusEngineClass` changes (parameter count or types), the unit tests cannot see it; rely on the scenarios, and after the change confirm that the scenario covering each slot still runs.

## Testing

```
bash frontends/ibus/tests/run-in-container.sh            # unit tests plus all scenarios (default)
bash frontends/ibus/tests/run-in-container.sh unit       # unit tests only
bash frontends/ibus/tests/run-in-container.sh scenarios  # scenarios only (use it when checking a deliberately broken change, to expose problems at the scenario layer)
```

The container first builds with network access (crates are cached in a volume, the source is mounted read-only), then runs the scenarios with `--network=none`: gRPC uses only the unix socket. The environment variable `PINSHUO_TEST_PREFIX` (default `pinshuo-ibus`) is the name prefix for the image, containers and cache volumes. Change it while another session is running.

Each scenario starts a temporary `ibus-daemon` (`dbus-run-session` provides the session bus) and a fake Gateway. The daemon starts the engine process from the component files. The host desktop session is not touched.
`tests/harness` (the cargo example program `ibus-harness`) plays the application. Through the real libibus it creates an input context, sets the global engine and sends key presses, records the commit, preedit and candidate-list signals the engine emits, and asserts that they match the requests the Gateway received.
The fake Gateway and fake UI helper process are in-process Rust implementations, shared with the core crate's tests (pulled in with `#[path]` from `frontends/core/tests/common/`).

17 scenarios: `voice-hold-release`, `voice-pass-through` (passes other keys through without touching the Gateway, with a control check that the engine is online), `voice-tap`, `voice-cancel`, `pinyin-compose`, `pinyin-blocks-voice`, `focus-out` (`PinyinReset` before `CloseSession`), `shared-session` (voice then pinyin calls `OpenSession` only once), `pinyin-during-voice-stream` (a synchronous `PinyinKey` answered slowly after 300 ms while the event stream keeps producing events), `voice-ui-panel`, `voice-choice-keys`, `voice-choice-esc`, `voice-choice-ui`, `toolbar-engine`, `toolbar-voice-engine`, `toolbar-disable`, `toolbar-unsupported` (the settings button and toolbar state).

Exit codes: 0 if all pass, 1 if any fail (all scenarios run before returning). A container or build failure returns the corresponding non-zero code.

Not verified: continuous typing in real applications, interaction with IBus's switch key and panel, focus under Wayland, and the mode with the global engine turned off.
