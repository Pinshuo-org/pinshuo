# Third-party notices for pinshuo-ui

pinshuo-ui is licensed under the Apache License 2.0 (see `LICENSE` in this directory).

This file is shipped with the package. It is not a legal opinion, and it is incomplete in the way stated at the end.

## Qt

pinshuo-ui uses Qt 6 (Core, Gui, Qml, Quick, and the Qt Wayland client platform plugin) under the GNU Lesser General Public
License version 3 (LGPL-3.0). Qt is linked dynamically. This package does not contain Qt: it depends on the Qt packages of your
distribution, which distribute Qt, its source code and its license texts. You can replace those libraries with your own build
of an interface-compatible Qt 6 and pinshuo-ui will use it.

Qt's source code and license texts: <https://www.qt.io/download-open-source> and <https://doc.qt.io/qt-6/licensing.html>.
The exact Qt version in use is the one your distribution installed (`pinshuo-ui` prints the platform it chose on start; the
package manager shows the Qt version).

pinshuo-ui uses only modules that Qt offers under the LGPL. It does not use the GPL-only modules (Qt Wayland Compositor, Qt Quick
Timeline, Qt Virtual Keyboard and the others in the list at the page above).

## layer-shell-qt

Used for the overlay window on Wayland: LGPL-3.0-or-later (with parts under BSD-3-Clause, MIT and CC0-1.0). Linked dynamically,
supplied by your distribution's `layer-shell-qt` package.

## libwayland-client

Used to detect whether the compositor supports the layer-shell protocol: MIT. Linked dynamically, supplied by your distribution.

## Rust crates compiled into the executable

The executable contains the Rust crates listed in `Cargo.lock` of the source repository (among them cxx, cxx-qt and cxx-qt-lib
(MIT OR Apache-2.0), tokio, tonic and prost (MIT or Apache-2.0)). **The license of every crate in that list has not been scanned
yet, and their individual license texts are not shipped here.** Until that scan is done, this notice is incomplete for the
crates. The source repository tracks this as an open item (`docs/compliance/qt-lgpl.md`, section 3).
