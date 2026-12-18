# 0020 Remaining C++: The Plan for Converting fcitx5 and IBus to Rust

Status: **Accepted** (2026-12-08). The maintainer's decision: fcitx5 keeps a thin C++ shell; everything else that can be converted to Rust is converted. The evidence comes from two feasibility checks, whose code lives in the session's scratch directory and is not in the repository. For progress, see "Progress" at the end.

## Context

ADR 0016 moved the Windows frontend to Rust, and ADRs 0017 and 0019 removed the C shim of the Wanxiang backend and the C++ adapter layer of the Sogou backend. The C/C++ that remains:

| Location | Lines | Status |
| --- | --- | --- |
| `frontends/common` | about 7100 (source about 4400, the rest tests) | The core shared by fcitx5 and IBus, linking gRPC C++ |
| `frontends/fcitx5` | about 3000 (source about 660, the rest tests) | The fcitx5 plugin |
| `frontends/ibus` | about 1370 (engine about 490) | The libibus engine process; `experiment/` still has two early C files |
| `frontends/ui/cpp` | about 320 | The overlay window, C++ classes of layer-shell-qt and Qt windows |

## Verification results (2026-12-08; all in containers; the repository was not changed)

**The IBus engine can be pure Rust** (with conditions):
- glib-rs subclasses `IBusEngine`, and the libibus FFI is hand-written (about 200 lines); the engine source totals 473 lines.
- A real `ibus-daemon` starts it according to the component XML; 20 end-to-end checks pass; with a control engine that does nothing, 10 checks fail.
- A tokio thread updating the candidate table on the GLib main thread through `MainContext::invoke` works; a round trip of tonic within the process works.
- Dependencies: 90 crates, with no GPL or LGPL; dynamically links libibus and glib.

**The fcitx5 plugin can be shrunk to a thin shell with the logic in Rust** (with conditions):
- One Rust cdylib (1.32 MB, depending only on libgcc_s, libm, and libc), plus two C++ shells (pinyin 143 lines, voice 146 lines, each including a 92-line shared header). Loaded in-process in a real fcitx5 5.1.23, the pinyin, voice, reset-before-CloseSession on focus loss, and the shared core instance across both plugins (the session opens only once) all pass; when the shell does not forward, the assertions fail.
- Four scenarios each repeated 10 times: 40/40 pass, and threads return to zero after unloading.
- Size: the Rust core plus the two shells is about 1.45 MB; in the current install directory, `libpinshuo_core.so` plus the six gRPC and protobuf libraries total about 13.7 MB.
- **This item cannot get to zero C++ for fcitx5**: the plugin must be a C++ object that inherits from fcitx5's C++ classes. The practical floor is a shell of about 240 lines.

**Cannot be retired: `frontends/ui/cpp/overlay.cpp`**. It calls the C++ classes of layer-shell-qt, which have no C interface; removing it would mean changing the UI approach. The judgment of ADR 0016 stands.

## Suggested plan

1. **Create a Rust frontend core crate**, replacing `frontends/common`: the Gateway connection, the session table, the pinyin state machine, the voice state machine (including the hotkey, tap-without-flicker, and Esc), `speech-engines`, and configuration file reading; externally, it is a callback interface (rendering, commit, timers, posting to the main thread). The Windows proxy already has a pinyin state machine; when porting, merge the two into one, to avoid keeping two behaviors that must be kept in line. Tests are ported one by one from `voice-core-harness.cpp` and the like, and the fake Gateway is rewritten in Rust.
2. **The UI helper client and its state** (`ui-client`, `card-view`, `voice-view`, `status-watcher`, about 1150 lines) also move into the core crate. The verification did not cover this part, and it is the largest unknown.
3. **The IBus engine** uses the core crate and is written as a Rust process; `experiment/` is deleted.
4. **fcitx5**: each of the two plugins gets a C++ shell (about 240 lines), linking the Rust cdylib (unique within the process, which keeps satisfying item 6 of ADR 0004).
5. Once everything is complete, delete the C++ and CMake of `frontends/common`, and the dead Windows porting code recorded in ADR 0016.

When this is complete, the only C++ left in the repository is the fcitx5 shell of about 240 lines (required) and `frontends/ui/cpp/overlay.cpp`, about 255 lines (cannot be removed before the UI approach is changed).

## Decision

1. **End state**: fcitx5 keeps a C++ shell of about 240 lines (required); `frontends/ui/cpp/overlay.cpp` stays (cannot be removed before the UI approach is changed); all other C++ is ported to Rust. The maintainer has confirmed this.
2. **IBus's hand-written libibus layout**: accepted, protected by end-to-end tests and offset tests (the same trade-off as ADR 0017).
3. **Order** (set by the executor): first the Rust frontend core crate (`frontends/core`), then the IBus engine and the fcitx5 Rust cdylib with shells.
4. **No coexistence** (set by the executor): once each part's Rust version passes the ported tests, the corresponding C++ version is deleted; the C++ remains in git history, and two implementations are not kept for fallback. There is no fallback at the switch point, so before deletion the Rust version's tests must cover all the scenarios of the C++ version (scenarios not ported are listed in the progress with their reasons).

## Not covered by the verification

- The status panel, the card interface, `speech-engines`, and the voice hotkey configuration; key mapping was only partly checked.
- Integration with a real Gateway, and input on a real desktop (Wayland, X11) and candidate window rendering; only tried in a Fedora 45 container, not on Debian or Ubuntu.
- The effect of IBus's synchronous `PinyinKey` calls on the main thread, coexistence of long `SessionEvents` streams with the GLib main loop, and per-context `SetEngine`; the race of discarding stale replies (in tests the key interval was 250 ms, and it did not trigger).
- The hand-written layout was not measured against the header with C's `offsetof`.
- No TSAN or stress tests.
- The fcitx5 verification found that when `accuracy` in `addTimeEvent` is passed as 0, an 80 ms timer actually fired after 200 ms. The existing C++ `pinyin-engine.cpp` and `voice-addon.cpp` both pass 0, so the 150 ms threshold for "tap without flicker" may be stretched on real machines. This is a pre-existing problem and is unrelated to whether the code is changed to Rust; it was not changed this time.

## Progress

- 2026-12-08: the skeleton of `frontends/core` was set up (`host.rs`, `types.rs`), and the following were ported in parallel: the foundation and pinyin (`address`, `connection`, `client`, `session`, `pinyin`, `config_files`, `speech_engines`, `voice_key`), plus the UI client, candidate card, and status monitoring (`ui_client`, `card_view`, `candidate_ui`, `status_watcher`). Voice (`voice`, `voice_view`), the IBus engine, and the fcitx5 shell had not been started.
- 2026-12-08 (complete):
  - `frontends/core` (Rust) is complete: the foundation, pinyin, UI client, candidate card, status monitoring, and voice, with about 245 tests (`cargo test -p pinshuo-frontend-core`); the fake Gateway and the fake UI helper are Rust tonic servers.
  - IBus: pure Rust (`frontends/ibus`; glib-rs subclasses `IBusEngine`, the libibus FFI is hand-written, and `verify_layout()` checks the class size at startup; the offsets were measured with C's `offsetof` and have unit tests). In a container with a real `ibus-daemon`, 17 scenarios (118 assertions) pass; the RPM and DEB packaging checks pass. The old `engine.cpp`, `experiment/`, and the C++ harness were deleted.
  - fcitx5: a Rust cdylib (`frontends/fcitx5/core`, with a hand-written C ABI header) plus a 242-line C++ shell (`frontends/fcitx5/src`); in a container with a real fcitx5, the load, pinyin, voice, and shell scenarios pass, and the RPM packaging check passes. The shell changed the timer precision to 1 µs (originally passing 0 made an 80 ms timer stretch to 200 ms; the last item in "not covered" above is fixed).
  - `frontends/common` (C++ core, tests, CMake, Containerfile.debian) and the dead Windows porting code recorded in ADR 0016 were deleted; the icons of `frontends/ui` now use their own copy.
  - The C++ remaining in the repository is now only the fcitx5 shell (242 lines) and `frontends/ui/cpp/overlay.cpp` (C++ classes of layer-shell-qt).
  - Not covered or with differences: the DEB of the fcitx5 shell has only been verified to build (see the fcitx5 README); the `ime-inactive` scenario of the old voice-harness was not ported; `CardView` does not implement `CardSink`, so fcitx5 and IBus each wrap it in an adapter type; the pinyin state machine of the Windows proxy has not yet been merged into core; input on a real desktop (Wayland, X11) has not been retested on the Rust version.
