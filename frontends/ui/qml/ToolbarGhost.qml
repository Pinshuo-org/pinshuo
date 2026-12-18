import QtQuick
import pinshuo.ui

// While the toolbar is dragged across another screen, this is the capsule's ghost there: an image that takes no input. The real capsule keeps the press (and the pointer grab) all the time,
// and ToolbarBridge moves it to the new screen only after release; showing or hiding the ghost never touches that press. Used only under layer-shell.
Window {
    id: ghost
    objectName: "pinshuoToolbarGhost"
    width: pill.width
    height: pill.height
    visible: false
    color: "transparent"
    title: "拼说 工具栏（幽灵）"
    flags: Qt.FramelessWindowHint | Qt.WindowStaysOnTopHint | Qt.WindowDoesNotAcceptFocus | Qt.WindowTransparentForInput
           | (ToolbarBridge.mode === 0 || ToolbarBridge.mode === 3 ? Qt.Tool : 0)

    // Same as Toolbar.qml: flipping the tick marks the scene dirty, so the new margins get committed
    Rectangle {
        width: 0
        height: 0
        color: "transparent"
        opacity: ToolbarBridge.tick % 2 ? 0.99 : 1
    }

    ToolbarPill {
        id: pill
        ghost: true
        appear: 1
    }
}
