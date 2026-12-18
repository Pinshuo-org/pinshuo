# 0005 Candidate Window and Voice Panel UI: Qt Quick Helper Process

Status: Accepted (2026-12-07). The Windows and macOS sides have items to verify (see "To verify"). The results of that verification do not change the direction of this decision, only the specific approach.

> Note: Item 3 is refined by [ADR 0006](0006-ui-helper-rust-and-ui-protocol.md). The helper does not connect to the Gateway; the contract is `protocol/ui/` (frontend to helper). The "implementation language" item is set to Rust with cxx-qt in ADR 0006.

## Context

ADR 0001 established that the frontend is implemented with each platform's native mechanisms. The candidate window and the voice panel must look the same on three platforms, without losing the effects Taijie IME already had (spring entrance, the moving highlight block, the gradient on the running line, shadows, and the voice panel's state and level). Taijie's approach: the plugin launches a PySide6 helper process that draws with QML. That works only on KDE Wayland; positioning relies on a KWin script, and staying on top relies on layer-shell.

Options compared: fully native drawing on each platform; a self-written software rendering core that paints bitmaps; a Qt Quick helper process; Slint, Flutter, and WebView. The comparison of assets, effects, and maturity is in the discussion of this session; license checks, the compliance checklist, and size measurements are in `docs/compliance/`.

## Decision

1. **Interface content is drawn with Qt Quick (QML).** The candidate card and the voice panel share one set of QML, so the three platforms share layout, colors, animation, and hit regions. The starting point is the QML of Taijie's `taijie-candidates` and `taijie-voice-hud`.
2. **Drawing lives in a separate helper process.** The input-method plugins (fcitx5, IBus, TSF, InputMethodKit) do not link Qt. The helper only displays and does not handle keys; keys are still handled in the plugins. On Windows, the TSF DLL enters every host application, so this point is a hard requirement.
3. **The helper subscribes to render-independent state.** The state comes from the UI state messages in `protocol/client/` (preedit, candidate page, highlight, voice state, level), not from Taijie's stdin text lines. The concrete fields will be defined separately in the contract.
4. **Each platform has a thin shell in its own frontend directory.** The shell is responsible for: non-focus-stealing, always-on-top, click-through window properties; obtaining the cursor position; screen and scale; system theme and font; and falling back to the system candidate window when the helper is unavailable. Content is unified; window behavior is not.
5. **Keep a fallback path.** When the helper fails to start, crashes, or cannot be displayed in some environment, the frontend falls back to the system's candidate window and the draft in the preedit, so the user never loses candidates.
6. **Qt under the LGPL v3 option, dynamically linked.** No static linking, and no modules from the official "GPL-only" list (see `docs/compliance/qt-lgpl.md`). The license obligations are implemented item by item per the checklist in that file.

## Consequences

- Given up: a pixel-identical self-written rendering core (animation and shadows would have to be implemented by hand, and the quality would be hard to match); Slint, Flutter, and WebView (no comparable verification record for overlay windows and Chinese typesetting). If Slint is to be compared later, a separate record will be written.
- Costs: one window shell per platform; the Windows and macOS release packages must bundle Qt (on Linux, the distribution's Qt can be relied on). On Linux, the measured allow-listed package is about 80 MB, roughly 20 to 30 MB compressed. Windows and macOS have not been measured.
- Responsibilities: the license compliance checklist (`docs/compliance/qt-lgpl.md`) becomes a pre-release check; every new Qt module or QML `import`, and every major Qt upgrade, requires a review.
- The implementation language of the helper (keeping Python with PySide6, C++, or Rust with cxx-qt) **is not decided in this record**. It affects size (the Python path adds about 12 MB of bindings and runtime), dependencies, and development speed; a separate decision record will be written after the first prototype.
- The helper is one more resident process. The startup policy follows Taijie's "start it on first activation," so that users who have never used Pinshuo do not get an idle process after login.

## To verify

- On Windows and macOS: whether Qt Quick windows can be transparent, non-focus-stealing, always on top, and click-through; whether they can be displayed on Windows administrator windows, Store apps, and the lock screen, and whether the fallback path works when they cannot.
- On Windows and macOS: the real release package size, startup time, and memory.
- On Linux GNOME Wayland: whether the overlay works, and the fallback rules when it does not. GNOME has no layer-shell. It was verified with the headless weston compositor, which also lacks it: the helper's probe finds nothing and reports `overlay=false`, and the frontend keeps the system candidate window (2026-12-07). The real KDE (KWin) session has been verified (see ADR 0006); **the real GNOME session has not been tried yet.**
- How a signed package and "allowing users to replace the Qt library" can both be satisfied (item 2.3 of the checklist, pending compliance review).
- The effect of a Qt build with ICU disabled on Chinese display and sorting.
