# Research: replacing the Qt Quick helper process (Avalonia, Slint, Flutter), and moving only the settings page

Research date: 2026-12-20. Status: research note, not a decision. Nothing here has been decided. If any of it is to be done, write a decision record (`docs/decisions/`), numbered after the highest existing one. It would supersede or refine ADR 0005 and ADR 0006.

## Why this note exists

The question was: if the settings page UI moved from Qt to C# Avalonia or something else, would platform consistency be better, or would cost be lower? ADR 0005 said that if Slint were compared later, a separate record would be written. This is that record, widened to the other candidates and to the "settings page only" variant.

## What was read, and what was not

- Read in this repository: ADR 0005, 0006, 0011, 0038; `docs/compliance/qt-lgpl.md`, `docs/compliance/qt-bundle-size.md`; the file sizes under `frontends/ui/` (`qml/`, `src/`).
- Read on the web (search results only, no pages opened in full, no code run, nothing built): Avalonia's Linux and Wayland pages and the 12.1 release notes; Slint's license files and backend/renderer docs; Flutter's desktop windowing API post and a few multi-window packages.
- **Not done:** no candidate was built or run; no size, startup time, memory or Chinese typesetting measurement was made for any candidate; Tauri/WebView and GTK/libadwaita were not researched. Every "not found" below means the search did not show it, not that it does not exist.

## What the helper process has to do (the yardstick)

From ADR 0005, 0006 and 0011. A candidate must be judged against all of these, not against the settings page alone:

1. Draw the candidate card and the voice panel as **overlay windows**: transparent, always on top, not stealing keyboard focus, click-through, positioned at the text cursor. On Linux Wayland this means wlr-layer-shell (`frontends/ui/cpp/overlay.cpp` uses LayerShellQt); on X11 override-redirect.
2. Work under **software rendering** (remote desktop, virtual machines, no GPU). ADR 0006 dropped `MultiEffect` for this reason.
3. Typeset Chinese text correctly, including the moving highlight, spring entrance and gradient running line the candidate card has.
4. Be reachable from Rust: the helper speaks `protocol/ui/` (gRPC over a Unix socket or named pipe) and reuses `pinshuo-proto`, tokio and tonic.
5. Draw the tray, the status panel, the floating toolbar and the settings page, from one set of QML on three platforms.
6. Keep a small, license-clean release package. Qt is LGPL v3, dynamically linked, with a compliance checklist.

Current size of what would be replaced (`frontends/ui/`): about 7,100 lines of QML (`main.qml` 2,900; `SettingsPanel.qml` 2,600; `StatusPanelView.qml` 840) and about 16,400 lines of Rust, of which `settings_panel.rs` is about 3,750, plus many tests that start the real process and compare rendered images.

## The settings page is not separable in practice

- The settings page is a window of the **same process** as the candidate card, the voice panel, the tray, the status panel and the toolbar (`SettingsPanel.qml` is loaded by `main.rs`). The candidate card and voice panel must stay on whatever toolkit meets item 1 above.
- So moving only the settings page means **two toolkits in one product**: Qt plus the new one. Qt would still be bundled (Linux about 80 MB raw, about 20–30 MB compressed, ADR 0005; Windows and macOS not measured). The new runtime is added on top.
- Settings are plain files (ADR 0038): the settings page, the `pinshuo` command line and the floating toolbar write the same files, and the frontend re-reads them. There is no settings service. This is the one thing that makes a split technically easy: a separate settings program would need no new protocol.
- Platform consistency: Qt Quick and Avalonia both draw their own controls; neither is native. Today one QML set gives one look, one font path, one scaling and dark-mode behaviour, and one accessibility implementation across all windows. A second toolkit gives each of these twice, and they would drift. Moving the settings page does not buy consistency; it costs it.
- Cost: a rewrite of the settings QML and Rust glue (about 6,000 lines) and its tests, a .NET build and release chain next to cargo/cmake, a second dependency and license review, and the contract with the helper re-checked. ADR 0006 rejected Python for the same reasons (second release chain, second copy of the gRPC code).

Conclusion for the "settings only" variant: not worth it on consistency or on cost. It would only make sense as part of replacing the whole helper, which is the rest of this note.

## Candidates for the whole helper

### Avalonia (C#, .NET)

- **Found:** Avalonia's docs say that on Wayland desktops apps run through XWayland by default; since Avalonia 12.1.0 a native Wayland backend can be switched on with the `Avalonia.Wayland` package and `UseWayland()`. The Avalonia blog post on Wayland says quality support across distributions needs significant investment and that embedded came first. A Devolutions forum post calls native Wayland experimental (its date is not shown, so it may predate 12.1).
- **Not found:** any statement that Avalonia supports wlr-layer-shell or non-focus-stealing click-through overlays on Wayland. This is the main risk for item 1: on Wayland, XWayland windows cannot be placed at the text cursor the way the layer-shell overlay is.
- Size: the official docs give no sizes. One third-party Windows NativeAOT template reports about 18 MB (anecdotal, not our app). A different framework's NativeAOT sample (Uno) came out larger than non-AOT, so do not assume AOT is smaller. Must be measured.
- Rust: the helper would be C#, or C# talking to Rust over the existing gRPC contract. `pinshuo-proto` would need a C# generation of `protocol/ui/`, a second copy of the client code.
- License: Avalonia is MIT (from general knowledge; not re-checked in this search). .NET runtime licenses and any bundled fonts and Skia would still need a review.
- Verdict for now: the overlay requirement on Linux Wayland, the center of ADR 0005, is unproven. Without it, Avalonia is not a candidate for the candidate card.

### Slint (Rust-first)

- **Found:** Slint has a software renderer and a Skia renderer on desktop; Skia has a heavy disk footprint. A GitHub discussion (#1765) on `zwlr_layer_shell_v1` exists, and the third-party `layer-shika` crate exists, but this search did not open them, so Slint's layer-shell status is **unknown**. A May 2026 changelog entry says the software renderer and FemtoVG use swash for glyph rasterization.
- **License (Slint 1.17.x files):** `GPL-3.0-only OR LicenseRef-Slint-Royalty-free-2.0 OR LicenseRef-Slint-Software-3.0`. Royalty-free 2.0 permits proprietary desktop, mobile and web apps at no cost if the use of Slint is disclosed (for example the AboutSlint widget or the Slint badge); embedded systems need the commercial license. Older versions had different terms (a 1.12-era text tied some versions to a paid plan), so the exact version matters. This repository is Apache-2.0; whether Apache-2.0 plus Slint's Royalty-free or GPLv3 option works for a distributed package is a compliance question, as `qt-lgpl.md` already notes ("switching to another UI library requires a matching license review").
- **Not found:** binary size figures, and desktop Chinese IME/typesetting reports. Both must be measured.
- Fit: Rust-native, so no bridge like cxx-qt and no second language; the single-language benefit ADR 0006 valued. The unknowns are overlay behaviour and CJK text quality.
- Verdict for now: the most plausible alternative for the long run, and the only one that is Rust-native, but two of the six requirements (item 1 on Wayland and Windows, item 3) have no evidence yet.

### Flutter

- **Found:** Flutter has a Desktop Windowing API for multi-window on desktop, with an escape hatch to build a native window (described as not the recommended route). Community packages (`multiview_desktop`, `desktop_multi_window`, `multi_window_manager`) exist; one uses GTK's keep-above hint on Linux, which depends on the compositor.
- **Not found:** anything on non-activating, click-through windows, layer-shell, or software-rendering behaviour. Not found: Rust integration details (Flutter would be Dart, with a third gRPC client).
- Verdict for now: needs the most native code per platform for overlay windows, adds Dart as a third language, and its shell-level features are the ones we need. Lowest priority.

### Not researched

- Tauri or another WebView: ADR 0005 listed WebView as rejected for lack of a verification record on overlay windows and Chinese typesetting. Not re-researched.
- GTK/libadwaita or fully native per platform: ADR 0005's rejected "fully native drawing on each platform", which loses the shared look.

## Comparison (evidence-based, not scored)

| Requirement | Qt Quick (now) | Avalonia | Slint | Flutter |
| --- | --- | --- | --- | --- |
| Overlay: layer-shell, no focus, click-through | Verified on KDE, sway, Xvfb; GNOME not verified; Windows and macOS not verified (ADR 0006) | Not found; XWayland by default, native Wayland opt-in since 12.1 | Unknown | Not found |
| Software rendering | Works, with `MultiEffect` dropped | Not checked | Software renderer exists | Not checked |
| Chinese text | Works in the helper; ICU-less build not verified | Not checked | Not found | Not checked |
| Rust integration | cxx-qt 0.10 (younger, 0.x) | gRPC client in C# | Native | gRPC client in Dart |
| License | LGPL v3, checklist exists | Not re-checked in this search (believed MIT) | GPLv3 or Royalty-free 2.0 with disclosure, or commercial | Not checked |
| Size | Linux about 80 MB raw; Windows, macOS unmeasured | One anecdotal Windows figure | Not found | Not found |
| Cost to adopt | None | Highest (new language, chain, contract client) | High (rewrite about 7,000 lines of QML and 3,750 lines of Rust glue) | Highest |

## What would have to be true before switching

1. The overlay requirement (item 1) works in a small prototype on **each** of Linux KDE Wayland, Linux wlroots, Windows and macOS, with the same checks as in ADR 0006: not stealing focus, click-through, correct placement near the cursor and across screens and scales.
2. The release package is clearly smaller or simpler than Qt's, measured with the method of `qt-bundle-size.md`, on all three platforms.
3. The candidate card's animation (spring, moving highlight, running gradient) and Chinese typesetting are at least as good, checked by eye against the current rendered images.
4. The license review is done and fits Apache-2.0 distribution.
5. The measured gain is larger than the rewrite, which would also drop the helper's session tests and force new ones.

## Smaller moves that address the usual complaints without switching

- **Package size is the complaint:** the ICU libraries are about 37 MB of the 79 MB Linux package (`qt-bundle-size.md`). A Qt build with ICU disabled is the cheapest test; the open question there is Chinese sorting and display.
- **cxx-qt's 0.x interface is the complaint:** it is already pinned to 0.10 with `Cargo.lock` committed; the cost is an upgrade review, not a rewrite.
- **Windows and macOS are the unknowns:** ADR 0005 and 0006 list window behaviour, size and startup time on both as still to verify. Doing that verification first gives the data any later comparison needs.

## Suggested order

1. Measure the Windows and macOS Qt helper (overlay behaviour, size, startup, memory). This is needed with or without a switch.
2. Prototype the overlay window only (not the settings page) in Slint, and in Avalonia if the Wayland native backend is judged mature, as two small programs against the existing `protocol/ui/` with the fake-Gateway tests.
3. Only if one clears the list above, write the decision record.
