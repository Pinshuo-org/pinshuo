// KWin 脚本:告诉 pinshuo-ui 系统候选窗(输入法框架弹出的那个)在屏幕上的位置。
//
// Wayland 下输入法拿不到光标的全局坐标,但 KWin 把输入法的弹出窗(fcitx5 的候选窗)摆在光标下方,
// 光标移动它就跟着移动。本脚本盯着这个窗口(Window.inputMethod),把它的几何经 D-Bus
// (org.pinshuo.Ui /caret Locate,一个 JSON 字符串)报告给 pinshuo-ui。pinshuo-ui 回 true 时,
// 说明它已经在这个位置画出自己的卡片,脚本就把系统候选窗变成全透明,用户只看到卡片。
//
// 安全:只有收到 true 才隐藏。pinshuo-ui 回 false(此刻没有要显示的卡片或显示失败),候选窗立刻恢复;
// pinshuo-ui 不在了,上一次报告没有回音,下一次几何变化时候选窗恢复。所以辅助进程崩溃不会让用户没有候选。
// 由 pinshuo-ui 自己加载和卸载(它把本文件写到 $XDG_RUNTIME_DIR 再 loadScript),不需要手工安装到 KWin。
//
// 思路取自台阶输入法的 doubao-caret.js,服务名和接口名换成拼说自己的。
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
        if (pending) w.opacity = 1;   // 上一次报告没有回音:辅助进程不在了,不再隐藏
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
