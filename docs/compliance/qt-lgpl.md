# Qt and PySide6 licensing: module review and compliance checklist

Status: draft (2026-12-07). This is not legal advice; someone familiar with open-source compliance must review it before formal distribution.

## Scope

The candidate card and voice panel of the Pinshuo front end. The plan follows the approach of the Taijie input method (`newbe-mono/repos/taijie-ime`): a separate Qt Quick helper process does the drawing, and the input method plugin itself does not link Qt. This document covers only that helper process. The repository itself is Apache-2.0 (`LICENSE`); Qt is used under the LGPL v3 option, dynamically linked.

## 1. Qt modules actually used by the helper process

Source: the `import` lines of Taijie's `scripts/taijie-candidates`, `taijie-voice-hud` and `taijie-toolbar`, then a minimal QML card (`QtQuick`, `QtQuick.Effects`) run on PySide6 6.12.1, recording the files the process actually loads (measurement method in `qt-bundle-size.md`).

| Module or component | Used for | License | Basis |
| --- | --- | --- | --- |
| Qt Core, Gui | Everything | LGPL-3.0-only or GPL-3.0-only | The official Qt 6.12 license page does not list them among the GPL-only modules; the License field of the local `qt6-qtbase` 6.11.2 RPM |
| Qt Qml, Quick | Everything | Same as above | Not listed on the official page; the License field of the local `qt6-qtdeclarative` 6.11.2 RPM |
| Qt Quick Effects (`QtQuick.Effects`, `MultiEffect` shadow) | Used by Taijie's QML; **not used by the Pinshuo prototype** (under software rendering MultiEffect makes the whole content disappear, so the shadow uses overlaid semi-transparent rounded rectangles) | Same as above | Belongs to `qtdeclarative`; same RPM License field |
| QmlModels, QmlMeta, QmlWorkerScript, OpenGL | Internal dependencies of Quick, loaded at runtime | Same as above | Confirmed loaded during measurement |
| Qt Network | Only the floating toolbar (`QLocalSocket`) | Same as above | Not listed on the official page; candidate card and voice panel do not need it |
| Qt DBus | Linux only, KDE cursor positioning and settings sync | Same as above | Belongs to `qtbase` |
| Qt Wayland **Client** (`libQt6WaylandClient` and the platform plugin) | Linux Wayland only | Same as above | The License field of the local `qt6-qtwayland` 6.11.2 RPM; note that this is not a Wayland Compositor |
| LayerShellQt | Linux only, screen-edge overlay | LGPL-3.0-or-later, BSD-3-Clause, MIT, CC0-1.0 | The License field of the local `layer-shell-qt` 6.8.3 RPM (a KDE project, not the Qt company). The overlay shim of the helper process (`frontends/ui/cpp/overlay.cpp`) **dynamically links** `LayerShellQtInterface` (6.8.4 tested in the container). The license field should follow the actual distribution package; re-check before release |
| libwayland-client | Linux only; the overlay shim probes whether the compositor has `zwlr_layer_shell_v1` (`wl_registry`) | MIT | The License field of the distribution's `libwayland-client`; dynamically linked |
| PySide6, Shiboken6 (Qt for Python) | Only if the Python implementation were used; decision 0006 chose Rust, so they are **not used** | LGPL-3.0-only or GPL-2.0-only or GPL-3.0-only | License expression of PySide6-Essentials 6.12.1 on PyPI |
| cxx-qt, cxx-qt-lib, cxx-qt-build (KDAB, the Rust-to-Qt bridge) | The helper process is implemented in Rust (decision 0006); the Rust code reaches Qt through them | MIT OR Apache-2.0 | License expression of cxx-qt 0.10 on crates.io; compatible with this repository's Apache-2.0 |
| `qmlcachegen`, `qmltyperegistrar`, `moc` and other build-time tools (called through cxx-qt-build) | Run only on the build machine; the output is compiled QML and meta-object code | GPL-3.0 with the Qt GPL Exception 1.0 (for the tools); the scope of the exception covering their output is in the exception terms | The License field of the local `qt6-qtdeclarative-devel` RPM; the coverage must be confirmed in the compliance review (section 3) |

Conclusion: these modules all fall within the LGPL option; none of them appears on the official "GPL-only modules" list.

### Official "GPL-only" module list (Qt 6.12 license page)

Qt Canvas Painter, CoAP, Graphs, GRPC, HTTP Server, Lottie Animation, MQTT, Network Authorization, **Qml Compiler**, Quick 3D, Quick 3D Physics, **Quick Timeline**, **Virtual Keyboard**, **Wayland Compositor**.

These modules must not enter the distribution package. Some easy-to-miss cases:

- **Qt Wayland Compositor**: the PySide6 Linux wheel contains `libQt6WaylandCompositor.so.6`. The helper process only needs Wayland **Client**, so packaging must pick files from an allowlist, not copy the whole directory.
- **Qt Qml Compiler**: checked with `ldd` locally; `libQt6Quick.so.6` and `libQt6Qml.so.6` do not depend on `libQt6QmlCompiler`, so it is not needed at runtime. The build-time compiler tools (`qmlcachegen` etc.) are tools under GPL with the Qt GPL Exception 1.0; the actual coverage of the exception terms must be confirmed during review.
- **Quick Timeline**: not used by Taijie's QML. Do not `import QtQuick.Timeline` in new QML.
- Every time Qt is upgraded, or the distribution changes (for example to Qt shipped by the OS), re-check the official page; the list changes.

## 2. Compliance checklist

Each item needs matching evidence before release (a file path, a packaging script check, or a screenshot).

### 2.1 Linking method and process boundary

- [x] Qt is distributed as dynamic libraries, not statically linked. The Qt official documentation explicitly warns that static linking may change whether the work counts as one "that uses the library". Evidence: `frontends/ui/tests/package-check.sh` runs `ldd` on the executable in the package, and `libQt6Core.so` must be a shared-library dependency (run for both RPM and DEB).
- [x] The helper process is a separate executable and talks to the input method plugin over gRPC; the input method plugin does not link Qt. Evidence: `pinshuo-ui` is a separate package, and the front-end package only Suggests it; the front-end package's check script verifies the file list and dependencies, and the front-end package does not depend on Qt.
- [x] The packaging script takes only allowlisted files. Before release, a script lists every `libQt6*` in the package and compares it with the GPL-only list in section 1; any hit fails. Evidence: `package-check.sh` compares the `libQt6*` entries from `ldd` by library name against the GPL-only list (from the Qt 6.12 page, written into the script; update the script when the list changes). The Linux package does not ship Qt libraries; Qt comes from the distribution.

### 2.2 Notices and license texts

- [ ] Ship the full LGPL-3.0 text and the full GPL-3.0 text it refers to.
- [~] The "About" page of the software or the bundled `THIRD-PARTY-NOTICES` clearly states: Qt is used, under LGPL v3, with the Qt version number and copyright notice. `THIRD-PARTY-NOTICES.md` is already bundled (`frontends/ui/packaging/`) and covers Qt and LayerShellQt. **The license scan of the Rust dependencies has not been done, and the file honestly says it is incomplete**, so this item is not finished.
- [ ] Ship the notices for third-party code bundled inside Qt (FreeType, HarfBuzz, libpng, PCRE2, ICU, etc.). Qt 6.8 and later provide an SPDX-format SBOM that can be referenced directly.
- [ ] Include the notices for LayerShellQt (BSD, MIT, CC0, LGPL-3.0-or-later), PySide6 and Shiboken6, and the Python runtime (PSF license) together; if `jieba` (MIT, used only for the Taijie voice panel's correction) is used, it must be listed too. The helper links `jieba-rs` with its dictionary (MIT) for the word-sized forks (decision 0088): list it.
- [ ] Update the repository's `NOTICE` when Qt is first distributed with a package.

### 2.3 Source code and replaceability

- [ ] Provide a way to obtain the source of the Qt version used (a link to the official Qt source package, with the exact version stated), kept for at least three years. If Qt is modified, publish the modified parts.
- [ ] Users can replace the Qt libraries in the package with their own built, interface-compatible Qt libraries, and the helper process still starts. Run and record a replacement drill before release.
- [ ] The end-user license terms must not prohibit modifying the Qt-related parts, or reverse engineering done to debug such modifications.
- [ ] Code signing: on Windows and macOS, signed packages lose their signature after the Qt libraries are replaced. Confirm how "allow replacement" and "signing and notarization" can both be satisfied (for example, put the Qt libraries in a replaceable separate directory and explain how to re-sign). **Pending review.**

### 2.4 Distribution channels

- [ ] The terms of channels such as the Microsoft Store and the Mac App Store may conflict with the LGPL (the Qt official page gives the same warning). Confirm each one before listing; until then, distribute only through our own site or package managers.
- [x] When the Linux distribution package depends directly on the system's Qt 6, Qt is distributed by the distribution, and Pinshuo only declares the dependency and keeps the notices above. The `pinshuo-ui` RPM and DEB work this way: they do not ship Qt libraries and only declare the dependency (see `frontends/ui/README.md`). Gaps in the notices and license texts are covered in 2.2.

### 2.5 macOS package (2026-12-29)

Unlike the Linux packages, the macOS `.pkg` ships Qt 6.9.3 (official build) inside `Pinshuo.app/Contents/Helpers/pinshuo-ui.app`, as unmodified frameworks, plugins and QML modules. `frontends/macos/scripts/bundle.sh --ui` fails the build on a GPL-only module name, and copies the LGPL-3.0 and GPL-3.0 texts, `THIRD-PARTY-NOTICES-macos.md`, the Qt version and Qt's SPDX files into the bundle; `NOTICE` mentions Qt. Still open: the Rust crate license scan, a recorded Qt replacement drill, how replacement works with a notarized package, and a hosted copy of (or written offer for) the matching Qt source, which today is only a link to the Qt download site.

### 2.6 Changes that trigger a re-review

- [ ] Introducing any new Qt module or QML `import`.
- [ ] Upgrading the major version of Qt or PySide6.
- [ ] A closed-source version, a version with digital rights management, or a version for consumer devices appears (the LGPL v3 has extra installation-information requirements for "User Products"). In these cases, evaluate a Qt commercial license directly.
- [ ] Switching to another UI library (for example Slint) requires a matching license review.

## 3. Evidence and unverified items

- Official license page: `https://doc.qt.io/qt-6/licensing.html` (retrieved 2026-12-07, page version Qt 6.12).
- License fields of local packages: `rpm -qi qt6-qtbase qt6-qtdeclarative qt6-qtwayland qt6-qtsvg layer-shell-qt`.
- PySide6 license expression: `https://pypi.org/pypi/PySide6-Essentials/json`.
- **The source header of each module file was not read one by one**, and the origin of each `.so` inside the PySide6 wheel was not checked; the conclusions above come from the official page and the package metadata.
- The licenses of each module in the Qt official installers for Windows and macOS were not checked item by item; they are expected to match Linux, and must be confirmed before release.
- The Rust helper process (`frontends/ui/`) is built and run on Qt 6.11.2 on Fedora 45, dynamically linking `libQt6Core`, `Gui` and `Qml` (the cxx-qt link argument list has these three, plus Qt's own dependencies); the build-time QML precompilation (`qmlcachegen`) is called by cxx-qt-build. Whether the tool output falls within the Qt GPL Exception 1.0 has not been checked word by word, the same as the other items above.
- Distribution packages (2026-12-07): the RPM was built on Fedora 45 (Qt 6.11) and the DEB on Debian 13, and both were started in clean containers. **Not verified**: the License fields of Debian 13's Qt and layer-shell-qt 6.3.4 (the distribution package license metadata was not checked); package signing; the replacement drill in 2.3; other distributions such as Ubuntu.
- `cargo deny` or a similar tool has not been used to scan the license of all Rust dependencies in `frontends/ui/Cargo.lock`; this must be done before release.
