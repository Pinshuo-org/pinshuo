import QtQuick
import Qt.labs.platform
import pinshuo.ui

// System tray icon: a dot in a status color (green: normal, yellow: degraded or a backend is not running, red: unavailable or the Gateway cannot be reached, grey: unknown),
// a one-line tooltip on hover. Right-clicking the icon opens or closes the status panel that Pinshuo draws itself (StatusPanel.qml, content in StatusPanelView.qml),
// the panel lists the frontend, the Gateway, the pinyin and voice capabilities and the status of each backend, and has "打开设置…" (a UI label, kept in Chinese). Left-clicking the icon does nothing.
// The tray no longer has a native menu (the old status-line menu is replaced by the panel). All content comes from TrayBridge (the Rust side is in src/tray.rs and src/overview.rs).
// When the desktop has no system tray (no StatusNotifierWatcher), Qt draws nothing and `available` is false; input is not affected.
QtObject {
    id: root

    readonly property var rows: { try { return JSON.parse(TrayBridge.rows) } catch (e) { return [] } }
    readonly property string statusIcon: iconFor(TrayBridge.level)

    function iconFor(level) {
        return TrayBridge.iconDirectory === "" ? "" : TrayBridge.iconDirectory + "/" + level + ".png"
    }

    property real lastContextAt: -1000
    readonly property int contextDebounceMs: Qt.platform.os === "windows" ? 400 : 0

    property StatusPanel panel: StatusPanel {
        rows: root.rows
        level: TrayBridge.level
        summary: TrayBridge.tooltip
        onSettingsRequested: TrayBridge.openSettings()
        onPanelChanged: root.snapshotSoon()
    }

    property SystemTrayIcon tray: SystemTrayIcon {
        visible: TrayBridge.enabled && root.statusIcon !== ""
        icon.source: root.statusIcon
        tooltip: TrayBridge.tooltip

        onActivated: function (reason) {
            // Right-click (Context) opens or closes the status panel; left-click (Trigger) and other clicks do nothing.
            // The tray has no native menu: Plasma calls ContextMenu on right-click for an icon without a menu, and Qt reports it as Context.
            // On Windows one right-click sends Context twice (mouse-up and the context menu message, measured on a real desktop),
            // and the second one closes the panel that was just opened. Repeats within the same click do not count.
            const now = Date.now()
            if (reason === SystemTrayIcon.Context && now - root.lastContextAt >= root.contextDebounceMs) {
                root.lastContextAt = now
                root.panel.toggle(tray.geometry)
            }
        }
    }

    // For tests: when the snapshot directory (PINSHUO_UI_SNAPSHOT_DIR) is set, writes tray-state.json once the state has settled.
    function writeSnapshot() {
        if (TrayBridge.snapshotDir === "") return
        TrayBridge.writeState(JSON.stringify({
            available: tray.available, visible: tray.visible, enabled: TrayBridge.enabled, level: TrayBridge.level,
            tooltip: tray.tooltip, icon: root.statusIcon, rows: root.rows,
            settingsRequests: TrayBridge.settingsRequests, panel: root.panel.snapshotState()
        }))
        if (root.panel.visible) root.panel.saveImage(TrayBridge.snapshotDir + "/tray-panel.png")
    }
    property Timer snapshotTimer: Timer { interval: TrayBridge.snapshotDelay; onTriggered: root.writeSnapshot() }
    function snapshotSoon() { if (TrayBridge.snapshotDir !== "") snapshotTimer.restart() }
    property Connections watch: Connections {
        target: TrayBridge
        function onRowsChanged() { root.snapshotSoon() }
        function onTooltipChanged() { root.snapshotSoon() }
        function onLevelChanged() { root.snapshotSoon() }
        function onSettingsRequestsChanged() { root.snapshotSoon() }
    }

    Component.onCompleted: {
        TrayBridge.start()
        if (TrayBridge.panelOnStart) root.panel.openPanel(Qt.rect(0, 0, 0, 0))
        snapshotSoon()
    }
}
