# Distribution package size measurement for the Qt Quick helper process

Status: draft (2026-12-07). Only Linux x86_64 was measured. Windows and macOS were not measured; only the PyPI wheel sizes are used as a reference.

## What is measured

A minimal QML card, equivalent to the dependencies of the step-candidate card: `import QtQuick` and `import QtQuick.Effects` (`MultiEffect` shadow), with a borderless, always-on-top, non-focus-stealing transparent window. Run with PySide6-Essentials 6.12.1, recording the files the process actually loads.

Not included: the Python interpreter, the PySide6 Python bindings (`QtCore.abi3.so` etc., about 10.7 MB), and `QtQuick.Controls`. If the helper process is written in C++ or Rust instead (for example with cxx-qt), these would not exist at all.

## Method (repeatable)

1. Create a venv in a temporary directory and run `pip install PySide6-Essentials==6.12.1`.
2. Run the QML with `QT_QPA_PLATFORM=offscreen` and `QT_QUICK_BACKEND=software`. Before exit, read `/proc/self/maps` and take the files under `site-packages/PySide6`.
3. Remove the Python bindings and copy the remaining Qt files, with the same relative paths, into a new directory (package A: also add the Wayland client libraries and the platform plugin; package B: only the files actually loaded).
4. Measure the raw size, then compress with `tar.xz -9e` and `zip -9`.

## Results (Linux x86_64, Qt bundled with PySide6 6.12.1)

| Package | File count | Raw size | tar.xz | zip |
| --- | --- | --- | --- | --- |
| A: files actually loaded, plus Wayland client libraries and platform plugin | 42 | 79 MB | 20.2 MB | 30.3 MB |
| B: only the files actually loaded (offscreen platform, no Wayland libraries) | 17 | 77 MB | 19.8 MB | not measured |

Largest files in package A:

| File | Size |
| --- | --- |
| `libicudata.so.73` | 30.6 MB |
| `libQt6Gui.so.6` | 11.3 MB |
| `libQt6Quick.so.6` | 8.0 MB |
| `libQt6Core.so.6` | 7.4 MB |
| `libQt6Qml.so.6` | 6.5 MB |
| `libicui18n.so.73` | 4.3 MB |
| `libicuuc.so.73` | 2.5 MB |
| `libQt6Network.so.6` | 2.1 MB |

Key points:

- **ICU takes almost half.** The three ICU libraries total about 37 MB, which is 47% of package A's raw size. This Qt build links ICU, so it is included even when the UI only displays text. Building Qt ourselves with ICU disabled (`-no-icu`) would remove this part, at the cost of falling back to Qt's built-in implementations for sorting, case and locale rules. Whether this affects Chinese display has not been verified.
- **Qt itself (without ICU) is about 42 MB raw.** The four libraries Gui, Quick, Core and Qml total about 33 MB.
- **No surprise from stripping.** The libraries in this package are the official wheel's files as shipped; no extra strip or link-time trimming was applied.

## Reference: the full, untrimmed wheel

Wheel sizes on PyPI for PySide6-Essentials 6.12.1 (this is the full Qt Essentials set, not a trimmed package):

| Platform | Wheel size |
| --- | --- |
| Windows x86_64 | 78.1 MB |
| Windows ARM64 | 59.1 MB |
| macOS universal2 | 110.8 MB |
| Linux x86_64 | 80.7 MB |
| Linux aarch64 | 80.1 MB |

The wheel itself is a compressed archive. The same Linux wheel expanded on this machine gives a `PySide6` directory of about 245 MB.

## Judgement for the distribution packages

- **Linux x86_64, bundled Qt, trimmed by allowlist:** about 80 MB raw, about 20 MB (`tar.xz`) to 30 MB (`zip`) compressed.
- **Linux through the distribution's package manager:** depends on the system's Qt 6 and `layer-shell-qt`. Pinshuo only carries the QML and the launcher, so the size is negligible.
- **Windows and macOS:** not measured. Using the wheel sizes as a reference, the untrimmed Essentials set is 78 MB (Windows) and 111 MB (macOS) compressed. Applying the same allowlist trimming is expected to bring them into the same range as Linux (between 20 and 40 MB compressed), but this is an inference and must be measured on both platforms.
- If the Python implementation is kept, add the Python runtime (on this machine `libpython3.15` is 7.1 MB, plus the standard library) and the PySide6 bindings (about 12 MB).
- If a slimmed Qt is built from source (ICU disabled, only Core, Gui, Qml, Quick, QuickEffects and the platform plugin kept), the lower size bound has not been measured.

## Not done

- Not packaged on Windows and macOS with the deployment tools (`windeployqt`, `macdeployqt`); startup time and memory were not measured.
- The set of libraries loaded under a real Wayland session was not measured (this machine's measurement used the offscreen platform); the Wayland part of package A was added by hand based on file names.
- A source-built slim Qt was not measured.
- Alternatives such as Slint were not measured.
