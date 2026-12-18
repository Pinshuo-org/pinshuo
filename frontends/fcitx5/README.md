# fcitx5 frontend

**Rust cdylib + a thin C++ shell** (decision `docs/decisions/0020-remaining-cpp-plan.md`):

- `core/`: the Rust cdylib `libpinshuo_fcitx5_core.so` (crate `pinshuo-fcitx5-core`, a member of the root Cargo workspace). The Gateway connection, the pinyin and voice state machines, hotkeys, modifier-key handling, the UI helper process, threads and timeouts all live here, built on `frontends/core` (`pinshuo-frontend-core`). The only external surface is one hand-written C ABI: `core/include/pinshuo_fcitx5.h`.
- `src/`: the C++ shell, 242 lines, no logic. It maps fcitx5 objects to ABI calls and ABI callbacks to fcitx5 calls. It does not link gRPC or protobuf and does not depend on `frontends/common`.
- `fake-gateway/`: the fake Gateway used by tests (a Rust executable, crate `pinshuo-fcitx5-fake-gateway`, a member of the root workspace).
- The host does not need cmake or the fcitx5 development packages. The C++ build and all tests run in a podman container.

## Layout

```
frontends/fcitx5/
  CMakeLists.txt        Calls cargo to build the core, compiles the shell, installs (components common / pinyin / voice)
  Containerfile         Build and test image (fedora:45 + fcitx5 dev packages + rust, cargo + rpm-build)
  Containerfile.debian  Image for DEB packaging checks (debian:stable-slim + fcitx5 dev packages + stable installed via rustup)
  cmake/PinshuoPackaging.cmake  Packaging (CPack RPM/DEB), this frontend's own copy (originally a copy of frontends/common/cmake; no longer depends on it)
  icons/pinshuo.svg     Input method icon (belongs to the common component)
  core/                 Rust cdylib (src/lib.rs ABI entry + catch_unwind; host.rs shell callbacks and threads; pinyin.rs, voice.rs, card.rs)
    include/pinshuo_fcitx5.h  Hand-written C header
  fake-gateway/         Fake Gateway (stateful: sessions, pinyin candidates, voice hold/release, a few "magic letters" that cause lost compositions and late replies)
  src/                  C++ shell (shell.h/.cpp callback table and tasks; pinyin.cpp pinyin engine; voice.cpp voice addon)
    pinshuo.conf.in  pinshuo-im.conf  pinshuo-voice.conf.in   addon and input method entries
  tests/                Integration tests run in the container (see below)
  scripts/pinshuo-fcitx5.sh  Local install and restart (see the end)
```

## Running the tests

```
bash frontends/fcitx5/tests/run-in-container.sh all       # load + pinyin + voice + shell
bash frontends/fcitx5/tests/run-in-container.sh load|pinyin|voice|shell
bash frontends/fcitx5/tests/run-in-container.sh rust      # cargo test (core and fake Gateway)
bash frontends/fcitx5/tests/run-in-container.sh package   # build RPMs and check install per component
bash frontends/fcitx5/tests/package-deb.sh               # build DEBs (Debian 13 image) and check install per component, then run load and scenarios
```

Environment variables: `PINSHUO_FCITX5_IMAGE` (image name, default `pinshuo-fcitx5-test`) and `PINSHUO_FCITX5_PREFIX` (prefix for container and volume names, default `pinshuo-fcitx5`). The build phase has network access (cargo downloads are cached in a named volume), the test phase runs with `--network=none`, and each scenario runs in its own process. The `core` and `ui-interop` targets are retired (they exit with 2): the framework-independent scenarios are the Rust tests in `frontends/core`, and the integration with pinshuo-ui is covered in `frontends/ui`.

| Target | Contents |
| --- | --- |
| `load` | 5 modes: unix, tcp, address missing, address invalid, Gateway not listening; also voice-only and pinyin-only installs; the two plugins share one core instance in the process (`/proc/self/maps` maps it once, and `dlopen(RTLD_NOLOAD)` twice returns the same instance) |
| `pinyin` | 15 scenarios: composing, highlight-paging, backspace-escape, modifiers, unhandled, click, focus-out, app-reset, destroy, switch-im, settings-action, lost-async, gateway-down, timeout, log |
| `voice` | 13 scenarios: hold-release, tap, cancel-esc, during-composing, pinyin-after-voice, app-reset, focus-out, destroyed-before-event, modifiers, hotkey-env, hotkey-invalid, hotkey-live-change, privacy |
| `shell` | 6 scenarios (needs `-DPINSHUO_TEST_HOOKS=ON`, test builds only): timer-fires, timer-cancel, poster-thread, poster-many, poster-ic-gone, poster-detached. Verifies the shell's task and timer rules; does not go through the Gateway |
| `package` | The file list, dependencies, `rpm -V` of the 3 RPMs; install voice-only / add pinyin / pinyin-only / uninstall with no leftovers; no gRPC, protobuf or abseil dependencies; the core exports the C ABI, has no `pinshuo_test_*`, and checks soname and NODELETE |

Exit codes: pass 0, fail 1, usage error 2.

Division of testing: the assertions check the requests the fake Gateway receives and the state of the fake input box. fcitx5 behavior (`filterAndAccept`, `commitString`, preedit, `scheduleWithContext`, timer accuracy, input context destruction) is verified by the C++ integration tests here. Logic that does not depend on fcitx5 (key mapping, session lifecycle, timeouts, failure handling) is verified by `frontends/core/tests/*.rs` and the Rust tests in `core/src`, and is not repeated here.

## C ABI and threads

- The process has only one core instance: the pinyin and voice plugins both `dlopen` the same `libpinshuo_fcitx5_core.so` (same directory and soname, linked with `-z nodelete`), and share one Gateway session per input context address (the pinyin and voice mutual exclusion happens inside that same session).
- Entry points: `pinshuo_core_*` (acquire, release, capability query), `pinshuo_plugin_*` (register the shell's callback table, close), `pinshuo_pinyin_*`, `pinshuo_voice_*` (one object per input context), `pinshuo_task_run/free`. The callback table `PinshuoHost`: `render`, `commit`, `caret_rect`, `start_timer`, `cancel_timer`, `poster_new/post/free`, `log`, `keysym_from_name`, `program` (the identifier of the program that owns the input context, used by the voice suffix blacklist).
- All entry points run inside `catch_unwind` (`panic = "unwind"`). A panic does not cross the ABI; the entry point returns 0 or NULL and writes the function name to stderr.
- Everything except `poster_post` and `poster_free` runs on the fcitx5 main thread. Background (tokio) tasks hand their work back to the main thread through `poster_post`; the shell uses `EventDispatcher::scheduleWithContext`. If the input context has been destroyed, the task does not run and is only released.
- Unload: in its destructor the shell first destroys the objects of all input contexts, then calls `pinshuo_plugin_close`. After that the core no longer calls the shell's callbacks and waits for any in-flight posts to return, and only then tears down the dispatcher and unloads the shell library.
- Timers use `addTimeEvent(CLOCK_MONOTONIC, ..., accuracy = 1 microsecond)`. With accuracy 0, an 80 ms timer in fcitx5 5.1.23 was measured to fire at about 305 ms (the shell's timer-fires scenario catches this).
- The shell library is built with `-fvisibility=hidden`; the core library exports only `pinshuo_*`.
- Logs record only method names, status codes and error codes; they never record pinyin, candidates or recognized text.

## Input method behavior

The plugin is a real input method (`Category=InputMethod`, input method name "拼说" (Pinshuo), icon `pinshuo`, label "拼"). The pinyin plugin's class derives from `fcitx::InputMethodEngineV2` (a plain `AddonInstance` makes fcitx5 5.1.23's `loadDynamicEntries` crash with a segmentation fault).

- **Key mapping** is owned by `frontends/core/src/pinyin.rs` and matches the Gateway's key path (`key_locked` in the Gateway's `gateway/src/frontend/pinyin.rs`): space sends `PinyinKey(0x20)`, digits 1–5 send `PinyinSelect` (index within the page plus snapshot), PgUp/PgDn send keys without calling `PinyinPage`, and Esc is handled by the Gateway, which clears the composition. The shell only passes the normalized key symbol and the raw modifier keys. Shift, Ctrl, Alt and Super combinations and key-release events are handed back to the application.
- The candidate window shows only one page at a time, as given by the Gateway (labels 1–5). Clicking a row is the same as pressing the matching digit key.
- **Session**: one session per input context. It opens on the first letter (or the first press of the voice key) and closes when the last user releases it. On focus-out or input method switch: pinyin sends `PinyinReset` first if composing, then releases. On an application reset of the input box: pinyin sends `PinyinReset`, voice sends `SpeechCancel`, and the session is kept. On input context destruction: each one releases.
- **Failures**: capability unavailable, transport failure or timeout: keys are handed back to the application, the local composition is discarded, and the next attempt retries. `UNKNOWN_SESSION` reopens the session next time. If a result carries `composition_lost`, the composition is cleared before applying the new result. Each call is time-bounded (see `gateway_down_returns_within_bounded_time` and similar in the core tests); a late reply past its deadline is handed back to the application as unhandled.
- **Address**: `PINSHUO_GATEWAY_ADDR` accepts only `unix:/absolute/path` and `127.0.0.1:port`. If it is missing or invalid, each plugin refuses to load on its own, the log names the variable, and there is no fallback to a default address.

**Voice** (the `pinshuo-voice` plugin, decision 0004; wired to the core, `pinshuo_voice_wired()` returns 1):

- A separate `AddonInstance` that intercepts the hotkey in the `PreInputMethod` stage, so it works even when Pinshuo is not the current input method or the pinyin plugin is not installed. The reverse also holds: pinyin can be used alone.
- The default hotkey is the right Alt key (`Alt_R`). It can be changed with the environment variable `PINSHUO_VOICE_KEY` (takes priority when non-empty) or with the file `~/.config/pinshuo/voice-key` written by the settings panel. An invalid key name falls back to `Alt_R` and logs a warning. File changes take effect within about one second at most (not while the key is held). The key-name-to-keysym table belongs to fcitx5; the core asks the shell for it through the `keysym_from_name` callback instead of keeping a copy.
- Press/release/tap (no flash for 150 ms), Esc cancels, nothing is handled while pinyin is composing, the keyboard goes to the selection card while it is open, and double-tapping the record key reopens the previous selection card (decision 0030). All of these are decided by the core (`frontends/core/src/voice.rs` and `core/src/voice.rs`). The shell only passes the "normalized key", the "raw key" and the raw modifier keys.
- On focus-out the event stream stops and the session is released. Draft and final recognition results are passed only in memory and in the input context, and are not written to logs.
- Known limitation: the voice draft is shown in the preedit, and it is overwritten when another input method is displaying its own preedit.

**UI helper process**: when the helper can draw overlays, the voice panel and the pinyin candidate card are drawn inside it. Otherwise they are drawn in the preedit and the system candidate window. For environment variables, see the documents in `frontends/core` and `frontends/ui`.

## Packaging

`cmake --install <build dir> --component common|pinyin|voice`:

| Component | Contents |
| --- | --- |
| `common` | `libpinshuo_fcitx5_core.so` (the Rust core, shared by both plugins) and the icon |
| `pinyin` | `libpinshuo.so`, addon configuration, input method entry |
| `voice` | `libpinshuo-voice.so`, addon configuration |

RPM: `pinshuo-fcitx5-common`, `-pinyin`, `-voice`. `pinyin` and `voice` each depend on the same version of `common` and not on each other; both suggest (Suggests) `pinshuo-ui`. Build: `cmake -S frontends/fcitx5 -B build -DCMAKE_INSTALL_PREFIX=/usr -DCMAKE_BUILD_TYPE=Release -DPINSHUO_TEST_HOOKS=OFF && cmake --build build && (cd build && cpack)`. It needs cargo (`find_program` looks for cargo on PATH first; with rustup, pass `-DCARGO=$HOME/.cargo/bin/cargo`) and an environment that can download crates over the network (or a pre-filled `CARGO_HOME`). The packages are unsigned; sign them before release. The RPMs are verified by `run-in-container.sh package`. The DEBs are verified by `tests/package-deb.sh` (Debian 13 image; Rust is installed with rustup as stable, because tonic needs rustc 1.88 and Debian's own is too old). It builds the three packages with `cpack -G DEB` (the build needs `-DPINSHUO_PACKAGE_MAINTAINER`, otherwise cpack fails), checks the file lists and dependencies (the core depends only on libc and libgcc-s1, with no gRPC or protobuf), installs voice-only, pinyin-only and both, runs `load-harness` (voice-only, unix, pinyin-only) and `pinyin-harness composing` against the installed files, and uninstalls with no leftovers. The build phase has network access and the check phase uses `--network=none`. Environment variables are the same as in `run-in-container.sh`; `PINSHUO_FCITX5_PREFIX` is the prefix (image `<prefix>-deb-test`, volumes `<prefix>-deb-work` and `<prefix>-deb-cargo`). The DEB build uses fcitx5 5.1.12 from Debian stable, while the RPM build above uses Fedora's 5.1.23.

## Local install and restart (KDE Wayland)

`scripts/pinshuo-fcitx5.sh` makes local install and restart into repeatable steps:

| Subcommand | Action |
| --- | --- |
| `install [--force] [--no-restart]` | Builds the three libraries in a Fedora container (the Rust core plus the two shell libraries; the build downloads crates over the network and caches them in the named volume `pinshuo-fcitx5-cargo`), backs up to `bak-YYYYmmdd-HHMMSS/` (keeps the latest 5), writes `.new` and renames it into place, checks dependencies (missing libraries are filled from `/usr/lib64`; if that fails, it rolls back; the core no longer depends on gRPC or protobuf), writes the addon configuration if needed, and finally restarts. If the libraries have not changed, it does nothing |
| `restart` | Checks the Gateway socket, writes `PINSHUO_GATEWAY_ADDR` into the systemd user environment, runs `fcitx5-remote -e`, lets DBus activation start it again, makes KWin relaunch `fcitx5-wayland-launcher`, then checks both plugins and the voice key. If Pinshuo is missing from `profile`, it is restored |
| `install-ui [--force] [--no-restart]` | Builds the UI helper process `pinshuo-ui` in a container (reusing the image and cargo cache of `frontends/ui`), backs up to `~/.local/share/pinshuo/ui/pinshuo-ui.bak-YYYYmmdd-HHMMSS` (keeps the latest 3), replaces `~/.local/share/pinshuo/ui/pinshuo-ui`, writes `PINSHUO_UI_BIN` into the systemd user environment, restarts the helper, and checks that the socket is held by this binary. The build output differs in bytes every time, so it almost always replaces and restarts |
| `restart-ui` | Restarts only the UI helper process. fcitx5's client connects on demand and reconnects automatically on the next voice or candidate event |
| `rollback-ui [file]` | Switches back to the binary from before the last `install-ui`, then restarts the helper |
| `status` | Read-only: library hashes, processes, environment, launcher, voice key, and whether the helper's binary and process match |
| `rollback [dir]` | Switches back to the libraries from before the last `install`, then restarts |

Pitfalls, all of which the script handles:

- The copy that is actually in effect is `~/.local/share/pinshuo/fcitx5/` (`Library=` in `addon/*.conf` is an absolute path), so installing the RPM alone does not make new code take effect. The three libraries are `libpinshuo_fcitx5_core.so` (the Rust core), `libpinshuo.so` and `libpinshuo-voice.so`. The old `libpinshuo_core.so` is no longer used and is harmless to leave behind.
- A process started by hand with `fcitx5 -d` or `fcitx5 -r` has no `PINSHUO_GATEWAY_ADDR`, so the Pinshuo plugin fails to load, and fcitx5 also removes Pinshuo from `profile`.
- Killing fcitx5 makes `fcitx5-wayland-launcher` exit, and KWin does not relaunch it by itself. Change `InputMethod` in `kwinrc` and send a notification (`kwriteconfig6 --notify`); otherwise no text can be typed into Wayland applications.
- The UI helper process is started on demand by fcitx5 (`pinshuo-ui --listen $XDG_RUNTIME_DIR/pinshuo-ui.sock`). The command resolves through `PATH` by default, which finds the RPM version in `/usr/bin`. If an old process holds the socket, installing a new binary has no effect. `install-ui` points `PINSHUO_UI_BIN` at the local binary and checks after the restart that the process holding the socket is that binary.
