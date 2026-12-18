import QtQuick
import pinshuo.ui

// 悬浮工具栏的窗口。输入法活动(前端发来 Toolbar.active)且用户设置为开(设置里的"显示悬浮工具栏")时显示,可拖动。
// 取自台阶 taijie-toolbar;胶囊本身在 ToolbarPill.qml。
//
// layer-shell(KDE、wlroots 系):Top 层、锚在左上、边距就是位置、没有排他区和键盘焦点;窗口只盖住胶囊,
// 所以胶囊外的点击落到下面的窗口。X11:绕过窗口管理器的置顶窗口,按全局坐标摆。没有覆盖层能力时是普通工具窗口,
// 用系统的移动来拖,位置不存。
Window {
    id: win
    objectName: "pinshuoToolbar"
    width: pill.width
    height: pill.height
    visible: false
    color: "transparent"
    title: "拼说 工具栏"
    flags: Qt.FramelessWindowHint | Qt.WindowStaysOnTopHint | Qt.WindowDoesNotAcceptFocus
           | (ToolbarBridge.mode === 2 ? Qt.X11BypassWindowManagerHint : (ToolbarBridge.mode === 0 || ToolbarBridge.mode === 3 ? Qt.Tool : 0))

    // 该不该显示;窗口本身只在显示或淡出时可见。
    // 输入法停用后等一会儿再收起(去抖):fcitx5 每次切换焦点都是先停用再启用,不等的话工具栏会闪一下,
    // 点设置窗口时也会消失。用户在设置里关掉、或前端断开时同样等这一会儿,没关系。
    readonly property bool want: ToolbarBridge.active && ToolbarBridge.enabled
    property bool shown: false
    property int hides: 0           // 收起过几次(测试用)
    property real appear: 0
    readonly property int graceMs: 800
    onWantChanged: {
        if (want) { hideTimer.stop(); shown = true }
        else if (!ToolbarBridge.enabled) { hideTimer.stop(); shown = false }   // 用户关掉:立刻收起
        else hideTimer.restart()
    }
    Timer { id: hideTimer; interval: win.graceMs; onTriggered: win.shown = false }
    readonly property real k: pill.k
    readonly property bool calm: pill.calm

    // layer-shell 表面在第一次显示时落在合成器挑的输出上,不一定是显示前窗口自己报告的主屏。
    // 所以摆放用窗口自己的屏幕,它变了就重做。
    function placeOnScreen() {
        if (win.screen) ToolbarBridge.setOutput(win.screen.name, win.screen.width, win.screen.height, pill.width, pill.height, pill.screensJson())
    }
    onScreenChanged: placeOnScreen()

    function reveal() { placeOnScreen(); win.visible = true; win.appear = 1 }
    function conceal() { win.hides += 1; win.appear = 0 }

    Behavior on appear { NumberAnimation { duration: pill.dur(220); easing.type: Easing.OutCubic } }
    onAppearChanged: if (!win.shown && win.appear <= 0.001) win.visible = false

    Component.onCompleted: {
        ToolbarBridge.start()
        placeOnScreen()
        shown = want
        snapshotSoon()
    }

    // 测试用:设了快照目录(PINSHUO_UI_SNAPSHOT_DIR)时,动画落定后把界面渲染成 toolbar.png,并写下 toolbar-state.json。
    function writeSnapshot() {
        if (ToolbarBridge.snapshotDir === "") return
        ToolbarBridge.writeState(JSON.stringify({
            shown: shown, visible: win.visible, width: win.width, height: win.height, left: ToolbarBridge.left, top: ToolbarBridge.top,
            badge: ToolbarBridge.badge, busy: ToolbarBridge.busyLabel, enabled: ToolbarBridge.enabled, active: ToolbarBridge.active,
            fullWidth: ToolbarBridge.fullWidth, chinesePunct: ToolbarBridge.chinesePunct, voiceSuffix: ToolbarBridge.voiceSuffix,
            appear: win.appear, hides: win.hides, screen: win.screen ? win.screen.name : "", screens: JSON.parse(pill.screensJson())
        }))
        if (shown && win.visible) win.contentItem.grabToImage(function (r) { r.saveToFile(ToolbarBridge.snapshotDir + "/toolbar.png") })
    }
    Timer {
        id: snapshotTimer
        interval: ToolbarBridge.snapshotDelay
        onTriggered: win.writeSnapshot()
    }
    function snapshotSoon() { if (ToolbarBridge.snapshotDir !== "") snapshotTimer.restart() }
    onShownChanged: { if (shown) reveal(); else conceal(); snapshotSoon() }
    Connections {
        target: ToolbarBridge
        function onBadgeChanged() { win.snapshotSoon() }
        function onBusyLabelChanged() { win.snapshotSoon() }
        function onActiveChanged() { win.snapshotSoon() }
        function onEnabledChanged() { win.snapshotSoon() }
        function onFullWidthChanged() { win.snapshotSoon() }
        function onChinesePunctChanged() { win.snapshotSoon() }
        function onVoiceSuffixChanged() { win.snapshotSoon() }
    }

    // 看不见、大小为零:它的透明度随 tick 翻转,边距变化之后场景是脏的,Qt 会画一帧。
    // 这一帧才会把新的边距提交给 layer 表面;静止的场景什么也不提交。
    Rectangle {
        width: 0
        height: 0
        color: "transparent"
        opacity: ToolbarBridge.tick % 2 ? 0.99 : 1
    }

    ToolbarPill {
        id: pill
        appear: win.appear
        away: ToolbarBridge.away
    }
}
