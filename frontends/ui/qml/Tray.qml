import QtQuick
import Qt.labs.platform
import pinshuo.ui

// 系统托盘图标:一个状态色的圆点(绿:正常,黄:降级或有后端没运行,红:不可用或 Gateway 连不上,灰:未知),
// 悬停显示一句话。右键点图标打开或关闭拼说自己画的状态面板(StatusPanel.qml,内容在 StatusPanelView.qml),
// 面板里列出前端、Gateway、拼音和语音能力、每个后端的状态,并有"打开设置…"。左键点图标没有任何效果。
// 托盘不再有原生菜单(原先的状态行菜单由面板取代);内容全部来自 TrayBridge(Rust 一侧见 src/tray.rs 和 src/overview.rs)。
// 桌面没有系统托盘(没有 StatusNotifierWatcher)时 Qt 什么也不画,`available` 为假,不影响输入。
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
            // 右键(Context)打开或关闭状态面板;左键(Trigger)和其他点击不做任何事。
            // 托盘没有原生菜单:Plasma 对没有菜单的图标会在右键时调用 ContextMenu,Qt 把它报告成 Context。
            // Windows 一次右键会送两次 Context(鼠标抬起和上下文菜单消息,在真实桌面上测出来),
            // 第二次会把刚打开的面板又关掉。同一次点击里的重复不算。
            const now = Date.now()
            if (reason === SystemTrayIcon.Context && now - root.lastContextAt >= root.contextDebounceMs) {
                root.lastContextAt = now
                root.panel.toggle(tray.geometry)
            }
        }
    }

    // 测试用:设了快照目录(PINSHUO_UI_SNAPSHOT_DIR)时,状态落定后写下 tray-state.json。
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
