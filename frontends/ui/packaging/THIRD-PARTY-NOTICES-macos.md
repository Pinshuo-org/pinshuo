# Third-party notices for pinshuo-ui on macOS

pinshuo-ui is licensed under the Apache License 2.0 (see `LICENSE` in this directory).

This file is shipped inside `pinshuo-ui.app`. It is not a legal opinion, and it is incomplete in the way stated at the end.

## Qt

pinshuo-ui uses Qt 6 under the GNU Lesser General Public License version 3 (`LGPL-3.0.txt`, which refers to `GPL-3.0.txt`,
both in this directory). Copyright (C) The Qt Company Ltd. and other contributors. The Qt version is in `QT-VERSION.txt`.

This package contains Qt as separate dynamic libraries and plugins, unmodified, in `Contents/Frameworks`,
`Contents/PlugIns` and `Contents/Resources/qml`. It uses no GPL-only Qt module. The source code of each Qt version is at
<https://download.qt.io/official_releases/qt/> (older releases: <https://download.qt.io/archive/qt/>).

## Replacing Qt

You may replace those libraries with your own build of an interface-compatible Qt 6. The replacement invalidates the
package's signature, so sign the helper again on your Mac:

    codesign --force --deep --sign - "/Library/Input Methods/Pinshuo.app/Contents/Helpers/pinshuo-ui.app"
    codesign --force --sign - "/Library/Input Methods/Pinshuo.app"

## Third-party code inside Qt

Qt includes third-party code (among others FreeType, HarfBuzz, libpng and PCRE2). Qt's software bill of materials, which
names each one and its license, is in `sbom/` when the Qt used for the build provides it.

## Rust crates compiled into the executable

The executable contains the Rust crates listed in `Cargo.lock` of the source repository (among them cxx, cxx-qt and
cxx-qt-lib (MIT OR Apache-2.0), tokio, tonic and prost (MIT or Apache-2.0)). **The license of every crate in that list has
not been scanned yet, and their individual license texts are not shipped here.** Until that scan is done, this notice is
incomplete for the crates. The source repository tracks this as an open item (`docs/compliance/qt-lgpl.md`, section 3).
