import QtQuick
import pinshuo.ui

// 托盘状态面板的窗口宿主(Linux:KDE Wayland 的 layer-shell、X11、其他 Wayland 的普通窗口)。
// 内容在 StatusPanelView.qml,可跨平台复用;Windows 和 macOS 的宿主以后另写,不改内容。
//
// 打开与关闭:`toggle(anchor)` 由托盘的主点击调用。关闭的途径:再点一次托盘图标、面板里的 ✕、Esc、面板拿过焦点后又失去焦点
// (点了别处)、点"打开设置…"。layer-shell 下面板是 OnDemand 的键盘交互:不抢正在打字的应用的焦点,用户点它之后才拿到焦点。
// 点托盘图标本身会让面板先失去焦点而收起、随后才收到托盘的点击,所以"刚因失焦收起"的一小段时间里的点击算作那次关闭,不再重开。
//
// 位置:托盘图标位置已知时摆在图标旁;不知道时(StatusNotifier 在 Wayland 上不报告)KDE 下用 KWin 脚本取右键那一刻的鼠标位置,
// 摆在指针旁(TrayBridge.placePanel);取不到时 layer-shell 贴输出右下角、避开桌面面板,X11 贴可用区右下角,
// 没有覆盖层能力的合成器交给窗口系统。无论怎样都能打开。
Window {
    id: win
    objectName: "pinshuoStatusPanel"
    visible: false
    width: view.width
    height: view.height
    color: "transparent"
    title: "拼说状态"
    // layer-shell(mode 1)不看窗口标志;X11(2)和没有覆盖层的环境(0)用无边框置顶的工具窗口(不进任务栏)。
    flags: Qt.FramelessWindowHint | Qt.WindowStaysOnTopHint | (TrayBridge.mode === 1 ? 0 : Qt.Tool)

    property alias rows: view.rows
    property alias level: view.level
    property alias summary: view.summary
    signal settingsRequested()
    signal panelChanged()               // 开关或次数变了(测试快照用)

    property int opens: 0
    property int closes: 0
    property string lastClose: ""       // button、escape、focus、toggle、settings、hidden
    property bool wasActive: false
    property real focusClosedAt: -1000  // 因失去焦点收起的时刻(毫秒)
    readonly property int reclickGuardMs: 300

    function openPanel(anchor) {
        if (visible) return
        TrayBridge.placePanel(anchor.x, anchor.y, anchor.width, anchor.height)
        wasActive = false
        visible = true
        raise()
        requestActivate()
        opens += 1
        panelChanged()
    }
    function closePanel(why) {
        if (!visible) return
        if (why === "focus") focusClosedAt = Date.now()
        lastClose = why
        visible = false
    }
    // 托盘的主点击。anchor 是托盘图标的全局矩形(没有报告时为空矩形)。
    function toggle(anchor) {
        if (visible) closePanel("toggle")
        else if (Date.now() - focusClosedAt < reclickGuardMs) focusClosedAt = -1000    // 这一下点击就是让面板失焦的那一下
        else openPanel(anchor)
    }

    onVisibleChanged: {
        if (!visible) { closes += 1; wasActive = false }
        panelChanged()
    }
    onActiveChanged: {
        if (active) wasActive = true
        else if (wasActive && visible) closePanel("focus")
    }
    onClosing: function (close) { close.accepted = false; closePanel("hidden") }

    StatusPanelView {
        id: view
        focus: true
        shown: win.visible
        maxWidth: Screen.desktopAvailableWidth > 0 ? Screen.desktopAvailableWidth - 24 : 0    // 小屏上不超出可用区
        motion: TrayBridge.snapshotDir === ""     // 快照模式(测试)下没有持续动画,截图才稳定
        Keys.onEscapePressed: win.closePanel("escape")
        onSettingsRequested: {
            win.closePanel("settings")
            win.settingsRequested()
        }
        onCloseRequested: win.closePanel("button")
    }

    // 测试用:此刻的状态,和把面板渲染成 PNG。
    function snapshotState() {
        return {
            visible: win.visible, opens: win.opens, closes: win.closes, lastClose: win.lastClose,
            summary: view.summary, level: view.level, rows: view.renderedRows(),
            headerDot: String(view.headerDotColor), mood: view.mood, moodReady: view.moodReady, glyphs: view.glyphState(), total: view.totals.text, totalNote: view.totals.note,
            width: win.width, height: win.height, x: win.x, y: win.y,
            settingsButton: view.settingsButtonRect(), closeButton: view.closeButtonRect(), tabStops: view.tabStops()
        }
    }
    function saveImage(path) {
        view.grabToImage(function (result) { result.saveToFile(path) })
    }

    Component.onCompleted: TrayBridge.attachPanel()
}
