import QtQuick
import pinshuo.ui

// The floating toolbar window. Shown while an input method is active (the frontend sends Toolbar.active) and the user has it on (the "显示悬浮工具栏" (Show floating toolbar) setting); draggable.
// Taken from Taijie's taijie-toolbar; the capsule itself is in ToolbarPill.qml.
//
// layer-shell (KDE, wlroots family): Top layer, anchored top left, the margins are the position, no exclusive zone and no keyboard focus; the window covers only the capsule,
// so clicks outside the capsule fall through to the window below. X11: an always-on-top window that bypasses the window manager, placed by global coordinates. Without overlay capability it is an ordinary tool window,
// dragged with the system's move, and the position is not stored.
Window {
    id: win
    objectName: "pinshuoToolbar"
    width: pill.width
    height: pill.height
    visible: false
    color: "transparent"
    title: "拼说 工具栏"
    flags: Qt.FramelessWindowHint | Qt.WindowStaysOnTopHint | Qt.WindowDoesNotAcceptFocus
           | (ToolbarBridge.mode === 2 ? Qt.X11BypassWindowManagerHint : (ToolbarBridge.mode === 0 || ToolbarBridge.mode >= 3 ? Qt.Tool : 0))

    // Whether it should be shown; the window itself is visible only while shown or fading out.
    // After the input method is deactivated, wait a moment before hiding (debounce): fcitx5 deactivates and then reactivates on every focus switch, so without the wait the toolbar would flash,
    // and it would also vanish when the settings window is clicked. When the user turns it off in settings, or the frontend disconnects, the same wait applies; that is fine.
    readonly property bool want: ToolbarBridge.active && ToolbarBridge.enabled
    property bool shown: false
    property int hides: 0           // Number of times it has hidden (for tests)
    property real appear: 0
    readonly property int graceMs: 800
    onWantChanged: {
        if (want) { hideTimer.stop(); shown = true }
        else if (!ToolbarBridge.enabled) { hideTimer.stop(); shown = false }   // The user turned it off: hide at once
        else hideTimer.restart()
    }
    Timer { id: hideTimer; interval: win.graceMs; onTriggered: win.shown = false }
    readonly property real k: pill.k
    readonly property bool calm: pill.calm

    // The layer-shell surface lands on the output the compositor picks at first show, which is not necessarily the primary screen the window reported before showing.
    // So placement uses the window's own screen, and is redone when that changes.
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

    // For tests: when the snapshot directory (PINSHUO_UI_SNAPSHOT_DIR) is set, after the animation settles the UI is rendered to toolbar.png and toolbar-state.json is written.
    function writeSnapshot() {
        if (ToolbarBridge.snapshotDir === "") return
        ToolbarBridge.writeState(JSON.stringify({
            shown: shown, visible: win.visible, width: win.width, height: win.height, left: ToolbarBridge.left, top: ToolbarBridge.top,
            inputMode: ToolbarBridge.inputMode, badge: ToolbarBridge.badge, busy: ToolbarBridge.busyLabel, enabled: ToolbarBridge.enabled, active: ToolbarBridge.active,
            fullWidth: ToolbarBridge.fullWidth, chinesePunct: ToolbarBridge.chinesePunct, voiceSuffix: ToolbarBridge.voiceSuffix, translateAvailable: ToolbarBridge.translateAvailable, translate: ToolbarBridge.translateLabel,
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
        function onInputModeChanged() { win.snapshotSoon() }
        function onBadgeChanged() { win.snapshotSoon() }
        function onBusyLabelChanged() { win.snapshotSoon() }
        function onActiveChanged() { win.snapshotSoon() }
        function onEnabledChanged() { win.snapshotSoon() }
        function onFullWidthChanged() { win.snapshotSoon() }
        function onChinesePunctChanged() { win.snapshotSoon() }
        function onVoiceSuffixChanged() { win.snapshotSoon() }
        function onTranslateAvailableChanged() { win.snapshotSoon() }
        function onTranslateLabelChanged() { win.snapshotSoon() }
    }

    // Invisible, zero size: its opacity flips with tick, so after a margin change the scene is dirty and Qt draws a frame.
    // That frame is what commits the new margins to the layer surface; a static scene commits nothing.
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
