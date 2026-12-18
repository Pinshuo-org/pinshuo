// KWin script: tells pinshuo-ui the global position of the mouse pointer on screen (once).
//
// Why it is needed: under Wayland, the StatusNotifier tray does not report the icon position, and applications cannot read the global pointer coordinates. The moment the user right-clicks the tray icon,
// the pointer is on the icon, so the tray status panel uses this position as the icon position. pinshuo-ui loads this script on right click. The script reports `workspace.cursorPos` once over D-Bus
// (org.pinshuo.Ui /caret Cursor, one JSON string) and then ends. pinshuo-ui unloads the old copy and loads it again before each use.
var SERVICE = "org.pinshuo.Ui";
var PATH = "/caret";
var IFACE = "org.pinshuo.Ui";

var p = workspace.cursorPos;
callDBus(SERVICE, PATH, IFACE, "Cursor", JSON.stringify({ x: p.x, y: p.y }), function (ok) {});
