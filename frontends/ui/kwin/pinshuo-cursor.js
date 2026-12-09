// KWin 脚本:告诉 pinshuo-ui 此刻鼠标指针在屏幕上的全局位置(一次性)。
//
// 为什么要它:Wayland 下 StatusNotifier 托盘不报告图标位置,应用也读不到全局指针坐标。用户右键点托盘图标的那一刻,
// 指针就在图标上,所以托盘状态面板用这个位置当作图标的位置。pinshuo-ui 在右键时装载本脚本,脚本把
// `workspace.cursorPos` 经 D-Bus(org.pinshuo.Ui /caret Cursor,一个 JSON 字符串)报告一次就结束;pinshuo-ui 每次用前先卸载旧的再装载。
var SERVICE = "org.pinshuo.Ui";
var PATH = "/caret";
var IFACE = "org.pinshuo.Ui";

var p = workspace.cursorPos;
callDBus(SERVICE, PATH, IFACE, "Cursor", JSON.stringify({ x: p.x, y: p.y }), function (ok) {});
