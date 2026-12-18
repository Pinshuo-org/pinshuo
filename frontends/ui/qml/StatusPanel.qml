import QtQuick
import pinshuo.ui

// Window host for the tray status panel (Linux: layer-shell on KDE Wayland, X11, or an ordinary window on other Wayland compositors).
// The content is in StatusPanelView.qml and is reusable across platforms; the Windows and macOS hosts will be written later, without changing the content.
//
// Open and close: `toggle(anchor)` is called by the tray's primary click. Ways to close: click the tray icon again, the ✕ in the panel, Esc, or after the panel has had focus and then lost it
// (clicking elsewhere), or clicking "打开设置…" (Open settings). Under layer-shell the panel's keyboard interactivity is OnDemand: it does not take focus from the application being typed in, and gets focus only after the user clicks it.
// Clicking the tray icon itself makes the panel lose focus and hide first, and only then receive the tray click; so a click during the short time right after a focus-loss hide counts as that close and does not reopen it.
//
// Position: next to the tray icon when its position is known; when it is not (StatusNotifier does not report it on Wayland), on KDE a KWin script gets the mouse position at the moment of the right click,
// and the panel is placed beside the pointer (TrayBridge.placePanel); when that is unavailable, layer-shell puts it at the output's bottom right, avoiding desktop panels, and X11 at the usable area's bottom right,
// and a compositor without overlay capability leaves it to the window system. It can always be opened.
Window {
    id: win
    objectName: "pinshuoStatusPanel"
    visible: false
    width: view.width
    height: view.height
    color: "transparent"
    title: "拼说状态"
    // layer-shell (mode 1) ignores the window flags; X11 (2) and environments without overlay (0) use a borderless always-on-top tool window (not in the taskbar).
    flags: Qt.FramelessWindowHint | Qt.WindowStaysOnTopHint | (TrayBridge.mode === 1 ? 0 : Qt.Tool)

    property alias rows: view.rows
    property alias level: view.level
    property alias summary: view.summary
    signal settingsRequested()
    signal panelChanged()               // The toggle or the count changed (for test snapshots)

    property int opens: 0
    property int closes: 0
    property string lastClose: ""       // button、escape、focus、toggle、settings、hidden
    property bool wasActive: false
    property real focusClosedAt: -1000  // The moment it was hidden by losing focus (milliseconds)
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
    // The tray's primary click. anchor is the tray icon's global rectangle (an empty rectangle when none was reported).
    function toggle(anchor) {
        if (visible) closePanel("toggle")
        else if (Date.now() - focusClosedAt < reclickGuardMs) focusClosedAt = -1000    // This click is the one that makes the panel lose focus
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
        maxWidth: Screen.desktopAvailableWidth > 0 ? Screen.desktopAvailableWidth - 24 : 0    // On small screens, do not extend beyond the usable area
        motion: TrayBridge.snapshotDir === ""     // In snapshot mode (tests) there is no continuous animation, so the screenshot is stable
        Keys.onEscapePressed: win.closePanel("escape")
        onSettingsRequested: {
            win.closePanel("settings")
            win.settingsRequested()
        }
        onCloseRequested: win.closePanel("button")
    }

    // For tests: the current state, and rendering the panel to PNG.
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
