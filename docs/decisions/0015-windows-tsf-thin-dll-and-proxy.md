# 0015 Windows Frontend: Thin TSF DLL Plus a Proxy Process

Status: Accepted (2026-12-08). The first version contains only pinyin; voice, the UI helper process, and the 32-bit DLL are known follow-ups (see "Follow-ups"). The verification record is at the end. Voice was added later ([0094](0094-windows-voice-in-the-proxy.md)).

The implementation language is changed to Rust by [ADR 0016](0016-windows-frontend-in-rust.md). The architecture and behavior below still hold. However, the C++ files mentioned (`ipc.h`, `pipe-io.h`, `pinshuo_core`, `vcpkg`, `pipe-harness`) refer to the deleted C++ implementation, which is in git history; the current equivalents are the three crates `ipc`, `proxy`, and `dll` in `frontends/tsf/`.

## Context

ADR 0002 left open whether the Windows TSF frontend could carry gRPC directly, with a leaning towards "keep the TSF part thin and connect over local inter-process communication to a separate proxy process." ADR 0005 made "input-method plugins do not link Qt" a hard requirement, because the TSF DLL is loaded into every application that uses TSF. ADR 0004 placed the framework-independent core in `frontends/common/` (`PinyinController`, `GatewaySession`, and so on), and fcitx5 and IBus each write only an adapter layer.

Characteristics of TSF: a text service (TIP) is an in-process COM component, called on the UI thread of the host application; keys arrive through `ITfKeyEventSink`, first asking `OnTestKeyDown` whether the key will be eaten, then `OnKeyDown`; text changes must happen inside an edit session; the system provides no candidate window, so the input method draws its own.

## Decision

1. **Two processes.** `pinshuo-tsf.dll` is the TIP. It depends only on the Windows SDK (`ole32`, `advapi32`, `user32`, `gdi32`), statically links its runtime, and contains no gRPC, protobuf, or threads. `pinshuo-proxy.exe` links `pinshuo_core`, runs `PinyinController` inside, and connects to the Gateway over gRPC. One proxy per user.
2. **Named pipe between the DLL and the proxy; the protocol is in `frontends/tsf/src/ipc.h`.** A byte-mode pipe `\\.\pipe\pinshuo-tsf-<user SID>`; frames are a little-endian u32 length followed by a payload, which is a u8 type followed by fields. A DACL on the pipe limits access to the current user and to application containers (TSF threads in Store apps also need to connect); remote clients are refused; the first instance carries `FILE_FLAG_FIRST_PIPE_INSTANCE` to prevent other processes from grabbing the name.
3. **Synchronous request and reply.** The DLL sends `Key` (with the `probe` flag set, it asks only whether the key will be eaten, producing no effect). While handling it, the proxy collects the preedit, candidates, and commits that `PinyinController` produces through `PinyinHost`, and emits them all before replying `KeyReply`; the DLL, once it has everything, applies them in **one edit session**. If the same request causes several redraws, only the last one is kept.
4. **Key translation is in the DLL.** Virtual keys are translated into X11 keysyms (the set that `PinyinController::key` recognizes), and modifier keys are sent along. Keys with Shift, Ctrl, Alt, or Super are handed back to the application, with rules consistent with fcitx5 and IBus. `OnTestKeyDown` asks the proxy with `probe`, and does not copy the routing rules into the DLL. A key eaten on press is also eaten on release.
5. **The candidate window is drawn in the DLL (GDI), until the UI helper process is ported to Windows.** It does not steal focus, stays on top, and picks candidates on click; its position comes from `ITfContextView::GetTextExt`. Composition text goes into the application through TSF's composition (`ITfComposition`), so the preedit and commit seen by the application are both standard.
6. **The Gateway address keeps using `PINSHUO_GATEWAY_ADDR`.** On Windows only loopback TCP `127.0.0.1:port` is used (as ADR 0002 anticipated). If the proxy has no environment variable, it reads the first line of `%APPDATA%\pinshuo\gateway-addr` (a proxy launched by the DLL inherits the host application's environment, and a user-level environment variable may not reach it). If neither is present, it exits with a clear error and does not fall back to a default address.
7. **The DLL launches the proxy.** When the first key cannot connect to the pipe, the DLL starts `pinshuo-proxy.exe` from its own directory (detached from the host's job object, and not relaunched within five seconds), and waits up to two seconds. If it cannot connect or times out, the key is handed back to the application, and the user keeps typing English as usual.
8. **Registration is not activation.** `bEnabledByDefault` of `RegisterProfile` is `FALSE`: passing `TRUE` makes the system load the DLL into every running application in that language (observed in practice: it entered other people's Compass and Windows Terminal, which kept the DLL file locked until they exited). The user adds it in system settings. Tests enable it with `TF_IPPMF_ENABLEPROFILE`, but that writes to the user account, so tests revert it themselves, and uninstall also clears the entries under `HKCU`.
9. **Only an x64 DLL.** Registration is in `HKLM`, using `regsvr32` (requires administrator). It cannot be loaded into 32-bit applications; this is a known gap.
10. **`pinshuo_core` is a static library on Windows.** ADR 0004 made it a shared library because the generated protobuf descriptors can be registered only once per process, and the two fcitx5 plugins are in the same process. On Windows only the proxy process links it, so the structure guarantees there is only one copy, and no export markers are needed on each class.

## Consequences

- Given up: gRPC directly inside the DLL (it would enter every application, and the size, dependencies, and crash surface would be unacceptable); one proxy per application (session and voice state would have nowhere to be shared).
- Costs: each keystroke makes two pipe round trips (the probe and the handling). On a local pipe this is sub-millisecond, but all connections in the proxy share one thread, so when the Gateway is slow (the backend timeout is 700 ms), input in every application slows down together. The IBus engine process also uses this model; it is accepted for now and will be split if the measured problems warrant it.
- Responsibilities: the proxy's single-instance property, reconnecting after a proxy crash (the DLL reconnects and relaunches it on the next key), and the access control of the pipe.
- When `OnTestKeyDown` says it will eat a key but `OnKeyDown` actually hands it back (for example, the Gateway returns "not handled" for that key), the key still reaches the application; TSF allows this.

## Follow-ups

- Voice: this requires the proxy to push messages on its own (results from `SessionEvents`, timers). The DLL needs a read thread and a hidden window to deliver messages back to the UI thread, and then to request asynchronous edit sessions. The `Msg` in the protocol leaves room for this; the top of `ipc.h` states that there is no push yet.
- The shell of the UI helper process (ADR 0005, ADR 0006) on Windows: `UiClient` neither launches nor connects on Windows (`uiConfigFromEnvironment` returns false), and what transport replaces the Unix socket is undecided.
- 32-bit and ARM64 DLLs; display attributes (the underline of composition text, which requires implementing `ITfDisplayAttributeProvider`); punctuation on non-US keyboards; the installer and signing; "Settings…" in the system tray and the input method status area; Chinese/English switching through `ITfLangBarItem`; layout events other than `ITfThreadMgrEventSink` (the candidate window following the cursor when the application moves it).
- ADR 0002's status: the full path from the proxy over gRPC (loopback TCP) to a **fake** Gateway has been run on Windows (see the verification), but it has not been tested against the real Gateway, and latency has not been measured, so it stays "Proposed."

## Verification

See the "Verification record" section of `frontends/tsf/README.md`.
