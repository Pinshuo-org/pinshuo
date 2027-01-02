# Windows frontend (Rust)

The input method's frontend on Windows: a thin TSF DLL plus a proxy process. The architecture is in decision [0015](../../docs/decisions/0015-windows-tsf-thin-dll-and-proxy.md), and the switch to Rust is in [0016](../../docs/decisions/0016-windows-frontend-in-rust.md). There is no C++ here: the original C++ implementation (about 2800 lines plus a CMake and vcpkg build) has been deleted and remains in git history.

It does pinyin and voice (see "Voice" and the voice acceptance record). The candidate card, floating toolbar and tray are drawn by the UI helper process `pinshuo-ui.exe` (`frontends/ui`, Rust + Qt Quick). The proxy talks to it over gRPC on a named pipe (`UiService.Session`), with the same protocol as on Linux. When the helper process is unavailable, it falls back to the GDI candidate window (see "UI helper process" below).

## Keys

Tapping Shift on its own switches between Chinese and English, as on Linux (`frontends/core/src/ascii_mode.rs`; `mode-switch-key` set to `off` disables it). The floating toolbar does not show the mode on Windows yet. In a password or PIN field every key goes to the application.

## Voice

Hold right Alt, speak, release. Esc, or any other key that is not a modifier, cancels while the key is held. With one engine the text is committed directly; when several engines disagree, a choice card appears and a digit picks. The proxy records and runs the same `VoiceController` as Linux and macOS (decision [0094](../../docs/decisions/0094-windows-voice-in-the-proxy.md)). The status is shown as a preedit, and in the voice panel when the UI helper is available.

The Gateway needs a speech engine: `pinshuo-install.ps1 install -Voice` downloads the SenseVoice model and starts its container next to the Gateway and Wanxiang.

- **Voice key**: the `voice-key` file in `%APPDATA%\pinshuo`, default `Alt_R`. Also `Alt_L`, `Control_L`, `Control_R`, `Shift_L`, `Shift_R`, `Pause`, `Menu` and `F1` to `F24`. Anything else falls back to right Alt. Modifiers pass through to the application; the other keys are consumed.
- **Alt**: the DLL sends the unassigned key `0xE8` so that releasing Alt does not open the menu bar. On layouts where right Alt is AltGr it arrives as Ctrl+Alt and does not start voice; set another voice key there.
- **Esc while holding**: Windows takes Alt+Esc (next window) and Ctrl+Esc (Start menu) before TSF or a thread hook sees them, so while a modifier voice key is held the DLL installs a low-level keyboard hook that swallows Esc and cancels. It passes every other key on and is removed on release.
- **A lost release** is picked up within the next timer tick by reading the key state.
- **Password and PIN fields**: nothing is recorded and nothing is committed into them.
- **Deadlines**: the DLL sends the voice key without waiting for a reply. The proxy's calls keep the 700 ms limit.

**Test audio** (testing only, off by default): write the path of a WAV file (16 kHz, 16-bit, mono PCM) into `%APPDATA%\pinshuo\voice-test-wav`, or set `PINSHUO_VOICE_TEST_WAV` for the proxy. Each press then plays that file at real speed, followed by silence, in place of the microphone. The file setting is read on every press; delete it to go back to the microphone.

**Letters when the backend cannot take them**: TSF asks first (`OnTestKeyDown`) and drops a key it was told would be taken. If the proxy said so and then cannot use a letter (Gateway down, stale session), it commits the letter itself.

## Layout

A standalone Cargo workspace (like `frontends/ui`, it is not part of the root workspace: these crates only make sense on Windows, and the root workspace's `cargo build --workspace` must pass on Linux).

| Directory | Artifact | Contents |
| --- | --- | --- |
| `ipc/` | library | Wire protocol between the DLL and the proxy. A frame is a u32 little-endian length plus payload; the payload is a u8 type plus fields. The bytes match the old C++ `ipc.h`, verified by golden bytes produced by the C++ build |
| `proxy/` | `pinshuo-proxy.exe` | Pinyin state machine, Gateway client (tonic), named pipe server. Logic and transport are separate: the logic is tested on Linux over TCP loopback, and the named pipe is only used on Windows |
| `dll/` | `pinshuo_tsf.dll` | TSF text service: keys, edit sessions, composition, GDI candidate window, proxy client, registration. Depends only on system libraries; no gRPC |
| `desktop-test/` | `desktop-test.exe`, `fake-gateway.exe` | End-to-end tests: a fake Gateway plus the real TSF in a real window |
| `scripts/` | | `build.sh` (cross-build on Linux), `register.ps1` (register and unregister), `desktop-test.ps1` (end-to-end test; `-Ui` brings the helper process) |
| `installer/` | `pinshuo-windows-<arch>-setup.exe` | NSIS installer script; built by `scripts/build-installer.sh`; `scripts/sign.sh` is the signing hook |

The DLL depends only on system libraries, statically links the C runtime, and starts no threads. Panics must not cross the COM boundary or the window procedure: every entry point is wrapped in `catch_unwind`, so the release profile must keep `panic = "unwind"` (in the workspace root `Cargo.toml`).

## Build

Cross-compiling on Linux requires `cargo-xwin` and the Windows targets (`rustup target add x86_64-pc-windows-msvc` etc.). Windows, Visual Studio and vcpkg are not needed.

```bash
cd frontends/tsf
cargo test --workspace            # logic and pipe-level tests on Linux
scripts/build.sh                  # x86_64, output in dist/x86_64/
scripts/build.sh i686 aarch64     # other architectures
```

32-bit and ARM64 need extra SDK libraries; the script already sets `XWIN_ARCH`. `dist/` is ignored.

## UI helper process

As with the Linux fcitx5 and IBus frontends, the proxy reuses `UiClient`, `CardView` and `StatusWatcher` from `frontends/core`:

- **Candidate card**: in `conn.rs` the proxy hands the pinyin state to `CardView`. The DLL tells the proxy the caret rectangle with `ToProxy::Caret` (`GetTextExt`, converted to screen physical pixels), and the helper process converts it to Qt logical coordinates and places the card beside the caret. Once the helper confirms it is shown (`SceneResult` SHOWN), the proxy tells the DLL in `RenderState.card` to yield: the DLL hides the GDI candidate window and switches to a "virtual composition". It no longer keeps a TSF composition (Win32 EDIT would end an empty composition); it only records the current input context and polls for pushes, and commits are inserted at the selection. If the helper is not connected, times out or drops off, the DLL returns to the real TSF composition and the GDI candidate window.
- **Floating toolbar**: when an input box gets focus (or Pinshuo is activated in an input box that already has focus), the DLL sends `Focus`, and the proxy has the helper show the toolbar; it hides on focus loss.
- **Tray**: once the proxy starts, it uses `StatusWatcher` to read the Gateway's `WatchStatus` and hand it to the helper process (`PINSHUO_UI_TRAY=off` turns this off).
- **Launch**: the proxy connects to the pipe on the first focus; if that fails, it launches `pinshuo-ui.exe` (it looks first in the proxy's directory, then `PATH`; `PINSHUO_UI_BIN` changes this, and an empty value does not launch; `PINSHUO_UI=off` turns the whole thing off; `PINSHUO_UI_SOCKET` changes the pipe name, default `\\.\pipe\pinshuo-ui-<user name>`). Qt cold start takes several seconds, and the first composition has already started when the helper connects, so the proxy checks every 400 ms (up to 16 seconds) and draws the ongoing composition as a card once connected.
- **Packaging**: `frontends/ui/scripts/package-windows.ps1` builds the helper on Windows and collects the Qt libraries with `windeployqt`; put the output directory next to the proxy.

The end-to-end test with `-Ui <output directory>` tests this whole set (see below).

## Tests

Linux (`cargo test --workspace`):

| Scope | Test count |
| --- | --- |
| `ipc`: golden bytes, garbage input, frame length limits, invalid UTF-8, voice frames | 6 |
| `dll` pure functions: virtual key to keysym, UTF-8 to UTF-16 offsets, voice key hold and release | 14 |
| `proxy`: voice (8, with a fake Gateway: hold and release, password field, Gateway unavailable, cancel, choice card, focus out, lost connection, a DLL without voice), 5 symbol-translation, 5 unit, 13 behavior (protocol errors, effect order, `UNKNOWN_SESSION`, `composition_lost`, cleanup, timeouts, and 5 pinyin event stream push cases: candidate update, composition drop, ignored after composition ends, old Gateway, releasing the subscription on disconnect), 3 binary, 7 pipe scenarios | 41 |
| `desktop-test`: fake Gateway answer script, capabilities, writing the address file | 4 |

The 7 pipe scenarios are ported one-to-one from the old C++ `pipe-harness` (`compose`, `modifiers-and-release`, `focus-out`, `pick-row`, `disconnect-cleans-up`, `two-connections`, `gateway-failure`; 35 assertions, plus one order assertion that Reset comes before CloseSession).

Windows (cross-compiled to exe, run on real Windows):

- **Proxy pipe tests**, `proxy/tests/winpipe.rs` (`cfg(windows)`), 13 tests. Pipe names are unique and do not touch the real pipe. Build the test exe with `cargo xwin test --no-run --target x86_64-pc-windows-msvc -p pinshuo-tsf-proxy`. Coverage: Hello round trip and a full key round trip; a second listener with the same name is refused (`FILE_FLAG_FIRST_PIPE_INSTANCE`); listening is refused when another pipe took the name first; the DACL has only the current user and AppContainer, no Everyone, anonymous, authenticated users or Users; low integrity label; loopback access via `\\hostname\pipe\…` is refused; bad frames, wrong version, wrong direction and half frames disconnect only that connection; after a disconnect, Reset then CloseSession, and the listener keeps working; two concurrent connections do not interfere; communication still works when opened with the same `SECURITY_IDENTIFICATION` as the DLL; the pipe name is released after the service stops; the single-instance mutex (this one is `#[ignore]` by default, because the mutex name is hard-coded in the source and would take the real mutex; run it with `--include-ignored`).
- **End-to-end desktop test**, `scripts/desktop-test.ps1`: real TSF, real DLL, a real proxy started by the DLL itself, and a fake Gateway. 9 assertions: the window is in the foreground, `ActivateProfile` succeeds, the buffer is empty during composition (the preedit is a TSF composition), the candidate window is visible, digit 1 commits "你好", the candidate window hides, with no composition a space goes back to the application, and the test undoes its own enabling. It activates Pinshuo only for the test process (`TF_IPPMF_FORPROCESS`) and does not change the user's default IME. It must run in an interactive desktop session; the window appears on the desktop for a few seconds and types keys, so do not touch the keyboard meanwhile. It has a 45-second watchdog: on timeout it takes a screenshot, records the last step and exits with 99, so the window is never left on the desktop forever.

With `-Ui` (`desktop-test.ps1 -Dir … -Out … -Ui <package-windows.ps1 output directory>`), these assertions are added: the candidate card appears from the helper process the proxy launched (topmost, click-through, non-activating), the GDI candidate window yields, the floating toolbar appears, the card is placed near the input box where the caret is, digit 1 commits, a space goes back to the application, and the card disappears afterwards. The card waits up to 12 seconds (cold start of the helper).

`register.ps1` is in-place registration for development (for release use the installer above). Registration is in place: the COM class points to `pinshuo_tsf.dll` in `-Dir`, so the output directory must not be moved or deleted afterwards. `register.ps1` requires administrator rights; unregistering (`-Unregister`) removes the `HKLM` COM class and `CTF\TIP`, as well as the current user's `HKCU\Software\Microsoft\CTF\TIP\{CLSID}`. Registration is not enabling (`bEnabledByDefault` is `FALSE`): with `TRUE`, the system would load the DLL into every running application in that language, and those applications would keep the DLL file locked until they exit. The user adds it under "Settings > Time & language > Language & region > Chinese > Keyboard" themselves.

## Installer (NSIS)

A release installer, not MSIX: a process outside the package cannot load a DLL inside it, and registration inside the package cannot reach the real `HKLM` (decision [0024](../../docs/decisions/0024-windows-installer-nsis-not-msix.md)).

```bash
cd frontends/tsf
scripts/build.sh                                    # prepare dist/x86_64/ first
scripts/build-installer.sh x86_64 [--ui <UI helper directory>] [--version 0.1.0] [--out <dir>]
```

The output is `pinshuo-windows-<arch>-setup.exe`. It requires `makensis` (`apt install nsis`). The `windows` CI job builds it after zipping and attaches it to the Release.

| Command | Effect |
| --- | --- |
| `setup.exe` | Graphical install (welcome, directory, progress, finish), in Chinese and English UI languages, following the system |
| `setup.exe /S` | Silent install: no dialogs, no restart prompt |
| `setup.exe /S /D=C:\Pinshuo` | Install to a given directory (`/D=` must be the last argument, unquoted) |
| `"%ProgramFiles%\Pinshuo\uninstall.exe" /S` | Silent uninstall; it can also be uninstalled from "Settings > Apps", where `QuietUninstallString` is this command |

Exit codes: 0 success, 1 user cancelled, 2 system is not 64-bit, 3 registering the text service failed, 4 unsafe install directory (drive root, `Program Files` itself, the Windows directory).

What the install does (`installer/pinshuo.nsi`): it stops our own `pinshuo-proxy.exe` and `pinshuo-ui.exe`; copies the files to `Program Files\Pinshuo`; registers the DLL with the 64-bit `regsvr32` (it only registers and does not enable, like `register.ps1`); and records the program under "Apps & features". An upgrade keeps the previous install directory. It also copies `pinshuo-install.ps1` (the release copy has the release version in `$DefaultVersion`) and `pinshuo-setup.cmd` next to the program and adds a Start menu entry **Pinshuo setup** that runs it. The finish page offers to run the setup, on by default; it hands `pinshuo-setup.cmd` to the running Explorer, so the setup runs as the user and not elevated, and there is no finish page with `/S`. The installer does not start containers itself and does not check for Docker (decision 0055). Not tested on a clean machine with an interactive desktop: the Explorer hand-over and the finish page are checked only by the NSIS build.

**Upgrading while the DLL is in use**: TSF loads the DLL into each application, and it stays locked until they exit. The installer does not overwrite it. It renames the old DLL to `pinshuo_tsf.dll.old1` (a locked file can still be renamed), writes the new DLL and registers it, and the old file is marked for deletion on reboot. The IME works without a reboot; applications that are already open keep using the old DLL until they are reopened. Uninstall works the same way: files that cannot be deleted are left for reboot with `RMDir /REBOOTOK`.

**Signing: currently unsigned. The released installer is unsigned (decision, see decision 0024).** Nothing needs configuring; the build prints "stays unsigned" and produces the package as usual. When signing is wanted later, `scripts/sign.sh` is the ready-made hook. It reads the environment variable `PINSHUO_SIGN_CMD` (run in bash; the path of the file to sign is in `$PINSHUO_SIGN_FILE`; it must sign in place; examples are in the script header). `build-installer.sh` uses it to sign the PE files in the payload (DLL, proxy, UI helper), and the NSIS `!finalize` and `!uninstfinalize` then sign the uninstaller and the installer. If it is not set, the build only prints a notice and does not sign; setting `PINSHUO_REQUIRE_SIGN=1` makes an unsigned build fail (for official releases). Certificates and passwords are not kept in the repo: in CI they live in the secret `PINSHUO_SIGN_CMD` and the variable `PINSHUO_REQUIRE_SIGN`. Consequences of being unsigned: Windows SmartScreen warns about an "unknown publisher" when the installer runs, users must click "More info > Run anyway", and the UAC prompt shows the publisher as "Unknown". Microsoft's documentation requires third-party IMEs to be signed. On win01 (Windows 11 25H2, Smart App Control off), an unsigned DLL registered, was loaded by TSF and passed the end-to-end test. Machines with Smart App Control or an enterprise code integrity policy may block it; this has not been tested.

See the "Installer verification record" below for installer verification.

## Verification record

2026-12-08, on win01 (a Windows desktop).

| Item | Result |
| --- | --- |
| Pipe test `winpipe-tests.exe` (13 tests, including the ignored mutex one) | All passed. In the output, the pipe's DACL is `D:(A;;FA;;;<current user SID>)(A;;0x12019f;;;AC)` and the label is `S:AI(ML;;NW;;;LW)`. The loopback-access check printed "confirmed": the control pipe could be opened, and accessing the proxy pipe via a UNC path returned Win32 error 5 |
| End-to-end desktop test, all Rust (Rust DLL, Rust proxy, Rust fake Gateway, Rust `desktop-test`) | 9/9 passed |
| Mixed: Rust DLL with C++ proxy | 9/9 passed |
| Mixed: C++ DLL with Rust proxy | 9/9 passed |
| After each test | After uninstall, the CLSID and `CTF\TIP` in `HKLM` and `CTF\TIP` in `HKCU` do not exist, and no test processes remain |

The last two rows are interoperability checks done with the C++ version before it was replaced, proving the wire protocol is compatible. The C++ version is now deleted, so these two rows cannot be reproduced. The assertions can fail: with only a minimal Rust DLL that does nothing, the same desktop test reports 4 failures. The pipe test's author made several deliberate breakages (replacing the AppContainer entry with Everyone, lowering user rights, not closing the connection on a wrong Hello version, not closing it on an unknown message type); each one made the corresponding test fail (done in Wine).

Cross-compilation: the DLL, proxy and test programs for x86_64, i686 and ARM64 all compile and link.

## Video acceptance record

2027-01-01, on win01, with a real Gateway and Wanxiang (`pinshuo-install.ps1 install`, Docker Desktop). Keys were sent with `SendInput`, the screen was recorded, and the text was read back. Notepad and an Edge InPrivate window were used.

The released `0.21.0` was **not accepted**: in Edge's password field it composed, showed candidates and then showed the committed text in the card in clear. It also had no Chinese/English toggle. A local build with both fixed was recorded again the same day and passed; the fixes ship after `0.22.0`.

| Case | Result with the fixed build |
| --- | --- |
| Commit with space or digit, long sentence, Backspace during composition, PageDown, Enter (commits letters), Esc (cancels) | Passed in both applications |
| `,` and `.` after Chinese text | English marks, which is the default of the `punctuation` setting |
| Shift tap, also during composition (commits the letters); Shift+letter does not switch | Passed in both applications |
| Password field (Edge, a native Win32 edit box in a WinForms window, Electron 33): keys reach the field untouched, no candidates, no card; typing in the text box afterwards composes again | Passed in all three |

Password fields are recognised in two ways: the context is keyboard-disabled or empty (what Chromium does), or its input scope is a password or PIN. Only the first has been seen working; no host with such an input scope was tried. Edge InPrivate reports `IS_PRIVATE` for every field, which is not treated as a password.

Edge calls `OnKeyDown` and `OnKeyUp` without the `OnTest` calls before them, so anything done only in `OnTestKeyUp` does not run there. An application keeps the DLL it has loaded until its processes exit; Edge keeps processes after its last window closes.

Also seen: for about a second after a commit the card keeps the height of the candidate list and is empty below the committed text, then shrinks to one line.

Installing from an SSH session works, but `pinshuo-install.ps1 install` fails there at `docker pull` (the Docker credential helper needs a desktop session).

## Voice acceptance record

2027-01-01 and 02, on win01. Gateway, Wanxiang and SenseVoice images `0.22.0` in Docker Desktop, with Fun-ASR-Nano (`0.22.0`) added as a second engine for the choice card. DLL and proxy built from the commit that adds this record, UI helper built on win01 (Qt 6.10.3, MSVC) from the same. Audio was synthetic speech through `voice-test-wav`; keys were sent with `SendInput`, and the text was read back from Notepad and an Edge page.

| Case | Result |
| --- | --- |
| Hold right Alt, release, one engine | The sentence is committed in Notepad and in Edge; pinyin works right after |
| Voice panel | Shown by the UI helper while recording |
| Two engines that differ in one character | Choice card. Enter commits the highlighted sentence; up or down, then Enter, commits the other reading (the first arrow only shows the column, decision 0088); Tab walks items; Esc commits nothing; without input the countdown commits |
| Esc while holding | Nothing committed, the window stays in front (Notepad, Edge) |
| Another key while holding; a short tap | Nothing committed, typing works |
| Password field in Edge | The proxy starts no recording; keys reach the field |
| Focus leaves right after release | The result is dropped: neither window gets text |
| Gateway stopped | No text; typed letters reach the application; voice works again once the backends have reconnected (seen 30 s after a restart) |
| Speech engine stopped, or hung (`docker pause`) | No text; pinyin keeps working; voice works after the engine is back |
| Proxy killed during a hold | No stuck key; the next key starts a new proxy and voice works |
| Proxy pipe tests `winpipe` | 12 passed, 1 ignored by design |

Found and fixed during this run: the panel text was mojibake (MSVC read qmlcachegen's C++ in the system code page; `frontends/ui/build.rs` now passes `/utf-8`, which also affects other QML strings in released Windows builds), Alt+Esc switched windows, and letters were lost while the Gateway was away.

Also seen:

- With two engines configured and one stopped, the Gateway refused voice presses (`CAPABILITY_UNAVAILABLE`). This is Gateway behaviour, not specific to Windows.
- Once, in the first composition after a proxy start, `ni` and space left the letters `ni` instead of a candidate. The build before these fixes did the same; not traced.

Not verified: a focus change while the key is still held (Windows did not change the foreground window for the script; only the proxy test covers it), applications other than Notepad and Edge (Store apps included), and voice keys other than right Alt.

The test set-up was removed afterwards: the `0.21.0` install, its containers, settings and registration were put back, and the pulled images, build tools and test directory were deleted. Win11 Notepad was closed through its window and the tabs the tests opened were closed.

## Size and code amount

| | Old C++ | Rust |
| --- | --- | --- |
| DLL (x86_64) | 188 KB | 325 KB (i686 265 KB, ARM64 308 KB) |
| Proxy (x86_64) | 14.7 MB (statically linked gRPC) | 1.5 MB (i686 1.2 MB, ARM64 1.4 MB) |
| Source (including embedded tests) | About 2800 lines (including CMake and scripts; plus about 1066 lines from `frontends/common` used by pinyin; that directory was replaced by Rust `frontends/core` under decision 0020 and deleted) | About 4160 lines (`src` of `ipc`, `dll`, `proxy`, `desktop-test`), plus about 1570 lines under `tests/` |

The counts are not exactly comparable: the Rust counts include embedded unit tests and the Windows pipe security tests that the C++ version did not have, and the C++ `common` was shared with fcitx5 and IBus. The DLL is larger than the C++ one because it includes part of the standard library; the proxy is much smaller because it does not statically link the vcpkg-built gRPC.

## Rust-specific problems encountered

- `#[implement]` requires the object to be `Send + Sync`, while COM objects in a single-threaded apartment (STA) naturally use `Rc`/`RefCell`. A `Sta<T>` wrapper (`dll/src/service.rs`) is used; it holds only under the preconditions that the registry has `ThreadingModel=Apartment` and the object is never marshalled to another thread. This is the only hand-written `unsafe impl Send/Sync` in the DLL.
- `[profile.release]` written in a non-root crate is ignored by cargo (only a warning); it must be in the workspace root.
- `windows` crate 0.101: `BOOL` is in `windows::core`, and some methods need a feature enabled; on 32-bit, `SetWindowLongPtrW` takes `i32` rather than `isize` (use `as _`).
- In the proxy: `tokio::time::timeout` must be created inside the runtime; edition 2021 closures capture only the fields they use, which bypasses the wrapper type's `unsafe impl Send`; `HANDLE` is not `Send`.
- Call deadlines: the proxy waits 700 ms for ordinary calls (`CALL_TIMEOUT` in `main.rs`) and 2000 ms for select calls alone (`SELECT_TIMEOUT` in `gateway.rs`). When the remaining pinyin is long, a single select takes hundreds of milliseconds to a second in the backend, and if the proxy gives up waiting, text that has already been committed is lost. The select deadline must be less than the limit the DLL waits for the proxy's reply (`REPLY_TIMEOUT_MS` in `dll/src/client.rs`, 2500 ms).
- 32-bit and ARM64 need `XWIN_ARCH=x86,x86_64,aarch64`; otherwise the SDK libraries are missing and linking fails.

## Not verified

- Picking a candidate by clicking the candidate window (the window message path of `pick_row`): the old C++ desktop test did not cover it either, so it is not tested.
- i686 and ARM64 were only verified to compile and link, not loaded and run on those architectures.
- In real applications only Notepad, Edge, a WinForms window and a bare Electron app were tried (see the video acceptance record). Store apps (AppContainer) were not. The DLL's DACL has an AppContainer entry, but it has not been connected from a real AppContainer process.
- The pipe DACL was checked by reading it back; a refusal was not actually tried from another user or from a process at another integrity level.
- The automated desktop test uses only the fake Gateway; a real Gateway was used in the video acceptance only. Latency was later measured once with `tools/pinshuo-latency` (real Gateway, see its README): the transport round trip is under 1 ms, and per-key latency is decided by the slowest pinyin backend. The latency item in decision 0002 is still open.
- Only punctuation translation on a US keyboard was tested. Full-width/half-width and Chinese punctuation (`crates/pinshuo-symbols`) also translate Shift symbols using the US layout (`shifted_symbol_keysym` in `dll/src/keys.rs`). On Windows there is no floating toolbar, so to switch you edit the two config files `symbol-width` (`half`/`full`) and `punctuation` (`english`/`chinese`) directly; the proxy reads them on every symbol key. When the setting is on, every symbol key adds one pipe round trip when there is no composition. This path has only the proxy-side Linux test (`proxy/tests/symbols.rs`) and a compile check for the Windows target, and it has not been tried in real applications.
- No stress or long-running tests, and no memory leak check. The DLL's recovery after the proxy process is killed was not tested either. There is a reference cycle between `Core` and the composition sink in the DLL; it is broken in `Deactivate`, so if the host exits without calling `Deactivate`, it only leaks until the process ends.
- Voice: see the end of the voice acceptance record.
- Continuous dictation and `voice-suffix-blacklist` are not supported on Windows.
- No UI helper, composition underline, non-US keyboards, installation packages or signing.
- Known differences from the old C++ version: only Gateway addresses of the form `127.0.0.1:port` are accepted (`unix:` is rejected); `frontend_id` is `tsf` (the old proxy sent `fcitx5`); `Caret` and the timer were not ported; a truncated Focus message no longer counts as focus loss.

## Installer verification record

2026-12-09, on win01 (Windows 11 build 26200). The installer was built with NSIS 3.11 in a Debian 13 container.

| Item | Result |
| --- | --- |
| `setup.exe /S` fresh install | Exit code 0. `C:\Program Files\Pinshuo` contains the DLL, the proxy, `uninstall.exe`, LICENSE and NOTICE. The COM class in `HKLM` (`InprocServer32` points to the DLL in the install directory) and `CTF\TIP` both exist. "Apps & features" has an entry, and `QuietUninstallString` is correct |
| `setup.exe /S` upgrade while the DLL is loaded by another process | First confirmed that a direct overwrite is refused. The upgrade exits 0 and needs no reboot; the old file became `pinshuo_tsf.dll.old1`, and the new DLL bytes match the payload and are registered |
| `uninstall.exe /S` | Exit code 0. The install directory, the COM class and `CTF\TIP` in `HKLM`, the uninstall entry, and `CTF\TIP` in `HKCU` are all gone |
| End-to-end desktop test, DLL installed to `Program Files` by the installer (`setup.exe /S`) | 9/9 passed, twice in a row; the DLL and proxy both loaded from `C:\Program Files\Pinshuo`. Several earlier failures on the same machine are described under "Not verified" below |
| After each test | Test directory and registrations cleaned up; no processes left behind |

**Not verified**:
- **End-to-end desktop test: failed first, then passed; the cause of the failure was not found.**
  - Failure: the same day, win01 had three Windows updates installed (`KB5135566`, `KB5135565`, `KB5137282`) and was rebooted. The first few runs reported 4 to 5 failures. The DLL was not loaded into the test process and the proxy did not start; `ActivateProfile` either returned `E_FAIL` (`0x80004005`) or succeeded but the keys were not handled. Registering the way `register.ps1` originally did, with the DLL in an ordinary directory as a control, failed the same way, so it is unrelated to the installer.
  - Ruled out: the configuration was not recognized (`ITfInputProcessorProfileMgr::EnumProfiles(0x0804)` lists the Pinshuo profile); the user language list (it also passed with only `en-US`, and passed with Chinese added); the `HKCU` IME state (the same before and after passing); `ctfmon` restarted (the process did not change); Defender (no records, cloud protection off); CodeIntegrity; signing (the DLL was always unsigned, and it passed anyway); and fresh registration (after clearing the `HKCU` record and registering again, the test also passed right away).
  - Afterwards, the same DLL on the same machine passed 9/9 several times in a row, including the copy the installer put in `Program Files` (twice). The change from failing to passing happened during the period when I ran diagnostics through the TSF interface (enumerating profiles, two `ActivateProfile` calls); no single operation reproduced it on its own.
  - The most likely cause is a transient system state in the period after reboot and updates; there is no evidence. To find out, win01 would need to be rebooted to reproduce; that was not agreed to and was not done. **In future, if the end-to-end test fails on a machine that was just updated or rebooted, rerun it a few times, wait a while and retry before suspecting the code.**
- The case where the DLL is still held by an application during uninstall (`RMDir /REBOOTOK`).
- Installers for i686 and ARM64, installing to a directory given by `/D=`, and how the Chinese installer UI actually displays.
- Signing: not signed (decision). The hook has only been verified for: unset means skip, set means call, and required-but-unset means fail. Whether unsigned DLLs and installers are blocked on machines with Smart App Control enabled has not been tested.
