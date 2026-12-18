// KWin script: tells pinshuo-ui where the system candidate window (the popup the input method framework shows) is on screen.
//
// Under Wayland, the input method cannot get the global coordinates of the cursor. But KWin places the input method's popup window (fcitx5's candidate window) below the cursor,
// and it moves with the cursor. This script watches that window (Window.inputMethod) and reports its geometry to pinshuo-ui over D-Bus
// (org.pinshuo.Ui /caret Locate, one JSON string). When pinshuo-ui answers true,
// it has drawn its own card at this position, so the script makes the system candidate window fully transparent, and the user sees only the card.
//
// Safety: it hides the window only after receiving true. If pinshuo-ui answers false (no card to show now, or showing failed), the candidate window is restored at once.
// If pinshuo-ui is gone, the last report gets no reply, and the candidate window is restored on the next geometry change. So a crash of the helper does not leave the user without candidates.
// pinshuo-ui loads and unloads this file itself (it writes this file to $XDG_RUNTIME_DIR and then calls loadScript). It does not need to be installed into KWin by hand.
//
// The approach is taken from the doubao-caret.js of the Taijie input method, with the service and interface names changed to Pinshuo's own.
var SERVICE = "org.pinshuo.Ui";
var PATH = "/caret";
var IFACE = "org.pinshuo.Ui";

function track(w) {
    if (!w || !w.inputMethod) return;
    var pending = false;
    function report() {
        var g = w.frameGeometry;
        var out = null;
        if (w.output) {
            var o = w.output.geometry;
            out = { name: w.output.name, x: o.x, y: o.y, w: o.width, h: o.height };
        }
        if (pending) w.opacity = 1;   // No reply to the last report: the helper is gone, stop hiding
        pending = true;
        callDBus(SERVICE, PATH, IFACE, "Locate",
                 JSON.stringify({ x: g.x, y: g.y, w: g.width, h: g.height, out: out }),
                 function (ok) { pending = false; w.opacity = (ok === true) ? 0 : 1; });
    }
    w.frameGeometryChanged.connect(report);
    report();
}

workspace.windowAdded.connect(track);
var existing = workspace.windowList();
for (var i = 0; i < existing.length; ++i) track(existing[i]);
