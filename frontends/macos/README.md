# macOS frontend

An InputMethodKit (IMK) input method in Rust that links `frontends/core` directly (decision [0074](../../docs/decisions/0074-macos-frontend.md), plan [0074](../../docs/plans/0074-macos-frontend.md)).
Pinyin and hold-to-talk voice input. With the Qt helper (`frontends/ui`) installed, it draws the candidate card, the voice panel, the floating toolbar and the settings panel; without it, the system candidate window (`IMKCandidates`) and marked text are used. Voice input (decision [0085](../../docs/decisions/0085-macos-voice.md)) has not been tried with a real microphone. The Gateway and the Wanxiang backend run in containers (`deploy/macos/pinshuo-install.sh`), and the app reaches the Gateway over loopback TCP.

**Partly accepted on a Mac** (2026-12-29, Apple silicon, macOS 27.3, `scripts/install-dev.sh`, Colima): typing pinyin in TextEdit works, with the system candidate window. The rest of decision item 9 has not been run (see below). The logic is tested against the fake Gateway, and CI on `macos-15` links the app and builds the bundle and the package.

## Layout

This directory is its own Cargo workspace, like `frontends/tsf`. It is not part of the root workspace and has its own `Cargo.lock`.

| Path | What it is |
| --- | --- |
| `logic/` | Platform-independent crate, tested on Linux. `keys.rs`: macOS virtual key codes and modifier flags to keysyms, and which keys go to pinyin and which to the app. `marked.rs`: marked text (caret in UTF-16) and the candidate list from a `PinyinView`. `engine.rs`: one engine per IMK controller, a `PinyinController` plus a `Surface` the app draws on. `main_thread.rs`: timers and posts through a `Dispatcher` (the main dispatch queue on macOS). `address.rs`: where the Gateway is. |
| `app/` | The `pinshuo-macos` binary. `src/mac/` builds only on macOS: `mod.rs` (IMK server, candidate window, run loop, logging, panic guard), `controller.rs` (`PinshuoInputController`, an `IMKInputController` subclass), `surface.rs` (marked text and `IMKCandidates` on the client), `register.rs` (Text Input Sources registration). On other systems `main` prints a message and exits 2. `Info.plist.in` is the bundle's plist (`@VERSION@` is filled in by `bundle.sh`). |
| `resources/` | Icons (rendered from `frontends/ibus/icons/pinshuo.svg`) and localized names (`en`, `zh-Hans`). |
| `scripts/` | `bundle.sh` (build `Pinshuo.app`), `build-pkg.sh` (the installer package), `install-dev.sh` and `uninstall.sh`. |
| `pkg/` | Installer package: `distribution.xml.in`, welcome, licence and conclusion pages, `preinstall` (stops a running copy) and `postinstall` (registers the input source for the console user). |

Identifiers: bundle `com.hagicode.inputmethod.Pinshuo`, input mode `com.hagicode.inputmethod.Pinshuo.Pinyin`, IMK connection `Pinshuo_1_Connection`, controller class `PinshuoInputController` (must match `InputMethodServerControllerClass` in `Info.plist.in`).

## Commands

```sh
# Linux or macOS: logic tests (key routing, marked text, the engine against the fake Gateway)
cargo test --locked -p pinshuo-macos-logic

# Linux: type-check the IMK glue (rustup target add aarch64-apple-darwin x86_64-apple-darwin)
cargo check --locked -p pinshuo-macos --target aarch64-apple-darwin
cargo clippy --locked --all-targets --target aarch64-apple-darwin -- -D warnings

# macOS only (Xcode command line tools):
cargo test --locked                                   # everything, including the logger tests in app/
scripts/bundle.sh --arch universal --out dist         # dist/Pinshuo.app (arm64 + x86_64 through lipo)
QMAKE=<qt>/bin/qmake scripts/bundle.sh --ui           # the same with the Qt helper and its Qt inside, as released
scripts/build-pkg.sh --app dist/Pinshuo.app           # dist/pinshuo-<version>-macos-universal.pkg
scripts/install-dev.sh                                # build for this Mac, copy to ~/Library/Input Methods, register
scripts/uninstall.sh [--system]                       # disable and remove (--system also removes /Library/Input Methods/Pinshuo.app)
```

Do not run `cargo fmt --all` here: it follows the path dependency into `frontends/core` and the rest of the repository, which are not rustfmt-formatted. Run `rustfmt` on the files you changed. Do not run it on `logic/tests/common/mod.rs` either: it pulls in core's test helpers through `#[path]`.

The binary also takes `--register [path]` (register and enable the input sources of the bundle, used by `postinstall`), `--disable`, and `--version`.

## Environment

| Variable | Used by | Meaning |
| --- | --- | --- |
| `PINSHUO_GATEWAY_ADDR` | app | Gateway address, `127.0.0.1:port` or `unix:/path`. Otherwise the first line of `$XDG_CONFIG_HOME/pinshuo/gateway-addr` (or `~/.config/pinshuo/gateway-addr`), which the setup script writes. Otherwise `127.0.0.1:50151`. |
| `PINSHUO_VERSION` | `bundle.sh`, `build-pkg.sh` | Version in `Info.plist` and the package (default `0.1.0`; the release passes the tag's version without `-dev`). |
| `PINSHUO_MACOS_SIGN_IDENTITY` | `bundle.sh` | `Developer ID Application: …`: sign with the hardened runtime and a timestamp. Unset: ad hoc (runs only on the Mac that built it, or after the user allows it). |
| `PINSHUO_MACOS_INSTALLER_IDENTITY` | `build-pkg.sh` | `Developer ID Installer: …`: sign the package. Unset: unsigned. |
| `PINSHUO_MACOS_NOTARY_PROFILE`, or `APPLE_ID` + `APPLE_TEAM_ID` + `APPLE_APP_PASSWORD` | `build-pkg.sh` | Notarize and staple a signed package. |

Log: `~/Library/Logs/Pinshuo/pinshuo-macos.log` (rotated to `.log.1` at 1 MiB). Console.app lists the file under Log Reports. Each line also goes to stderr, which you only see when you run the binary from a terminal.

## Install for users

1. Install a container runtime (Docker Desktop, OrbStack, or Podman with `podman machine`), then run `pinshuo-install-macos.sh install` from the release. It starts the Gateway and Wanxiang and writes the Gateway address.
2. Open `pinshuo-<version>-macos-universal.pkg`. It installs `Pinshuo.app` to `/Library/Input Methods` and registers it for the signed-in user.
3. In System Settings → Keyboard → Input Sources, add 拼说拼音 under Simplified Chinese if it is not listed. After the first install you may need to log out and back in.

Release builds are unsigned until the macOS signing secrets are set (see the `macos` job in `.github/workflows/release.yml`). Until then Gatekeeper blocks the package: after the first blocked attempt, click Open Anyway in System Settings → Privacy & Security (on macOS 15 the Finder Control-click → Open bypass no longer works), then open the package again.

## How it works

- Chinese / English mode: tap Shift on its own to switch. In English mode every key goes to the application untouched; letters being composed are committed as typed. A small 中 / 英 badge shows by the caret for a moment after each switch. The `mode-switch-key` setting set to `off` disables the switch.
- Voice: hold right Option (the `voice-key` setting changes it), speak, release. The app records the default input device and streams it to the Gateway; listening and recognizing show as marked text. macOS asks for microphone access the first time. It needs the SenseVoice container: `deploy/macos/pinshuo-install.sh data --voice`, then `build --voice`, then `up --local`.
- Apple's recognizer as one more engine (decision [0093](../../docs/decisions/0093-macos-apple-speech.md), a trial, macOS 26 or later): `echo apple > ~/.config/pinshuo/mac-voice-engine` adds the lane `苹果` to the choice card, deleting the file removes it (so does the switch `苹果识别（本机）` in the settings panel's engine group); no restart needed. It runs on the Mac, and needs a Gateway new enough to accept `client_engines` (an older one ignores it). `scripts/bundle.sh` leaves it out when the macOS SDK is older than 26.
- Panel: `scripts/install-dev.sh` builds the helper when Qt 6 is installed (`brew install qtbase qtdeclarative`) and copies it to `~/Library/Application Support/pinshuo/bin/`. The package does not use that build: `bundle.sh --ui` puts the helper and its own copy of Qt at `Pinshuo.app/Contents/Helpers/pinshuo-ui.app`, about 170 MB installed and 60 MB as a package. CI builds it with the official universal Qt 6.9 (`aqt install-qt mac desktop 6.9.3 clang_64 --archives qtbase qtdeclarative qtsvg`). The app prefers the bundled helper, then the one in `Application Support`; `PINSHUO_UI_BIN` overrides both. The socket is in `$TMPDIR`. Settings open from the input menu (打开设置…) or the toolbar gear. The panel shows Mac key names, offers only the four right-hand modifiers as the voice key, and leaves out the continuous recording settings, which the Mac app does not have. The app forwards the Gateway's service status to the helper, so the panel lists the engines the Gateway actually runs. The helper draws no tray icon on macOS.
- User data sits where Linux keeps it, so files copied from a Linux home directory work: settings in `~/.config/pinshuo`, hot words and voice terms in `~/.local/share/pinshuo/vocabulary`, the personal pinyin lexicon in `~/.local/share/pinshuo/history`, pictures in `~/.local/share/pinshuo/images`. The setup script mounts the first three into the Gateway container. Wanxiang's learned words (`*.userdb`) live in `~/Library/Application Support/pinshuo/wanxiang` instead. Copy them with the Wanxiang containers stopped on both sides.
- The key path is `handleEvent:client:` (key down and modifier changes). The candidate window has `IMKCandidatesSendServerKeyEventFirst` set, so the controller sees digits, arrows and space before the window does. The window does not dismiss itself.
- Each controller (one per client text field) owns an `Engine` keyed by the controller's address. Engines share one `Client` and one `SessionTable`. Gateway calls time out after 700 ms. When the Gateway is down, keys go back to the app.
- `IMKCandidates` asks for its contents (`candidates:`) while a key is still being handled. The surface caches the texts it last showed and answers from that cache, so the engine is not re-entered.
- The controller class is registered before `IMKServer` is created. Registered any later, the system still activates the input method but no controller is ever made, and every key passes through as a Latin letter.
- While the voice choice card is open, Esc is held as a Carbon hot key (`app/src/mac/escape.rs`), so it cancels the card and reaches no application. Consuming it in `handleEvent:client:` alone is not enough, because there is no marked text then. Not yet tried on a real desktop.
- Panics are caught at every Objective-C entry point and logged. The key goes back to the app.
- Timers from core hold non-`Send` callbacks. They stay in a main-thread table, and only an id crosses the dispatch queue.

## Not done yet

- The rest of acceptance (decision item 9): selection by number, Backspace, Enter and Escape on a Mac; Safari, Terminal and a Qt or Electron app; secure input; switching input sources mid-composition; a stopped Gateway; the `.pkg` on a clean Mac.
- Punctuation is half-width English by default, as on Linux. Switch it on the toolbar, or write `chinese` to `~/.config/pinshuo/punctuation`.
- Signing and notarization: the code paths exist, but no Developer ID is configured.
- Voice with a real microphone and the permission prompt.
- The panel was checked with a stand-in text field, not inside real applications: where the card lands next to the caret, that no panel takes focus, the toolbar over full-screen apps, and the multi-engine choice card.
- The tray icon and status panel on macOS.
- The bundled Qt still has open compliance items (`docs/compliance/qt-lgpl.md`), and the signed, notarized form of the bundle has never been built.
