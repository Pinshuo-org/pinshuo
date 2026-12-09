import QtQuick
import pinshuo.ui

// 拖动工具栏经过另一块屏幕时,胶囊在那里的幽灵:一张不接收输入的图。真的胶囊一直握着按下(和指针的抓取),
// 只在松手之后才由 ToolbarBridge 移到新屏幕;显示或收起幽灵从不碰这次按下。只在 layer-shell 下用到。
Window {
    id: ghost
    objectName: "pinshuoToolbarGhost"
    width: pill.width
    height: pill.height
    visible: false
    color: "transparent"
    title: "拼说 工具栏(幽灵)"
    flags: Qt.FramelessWindowHint | Qt.WindowStaysOnTopHint | Qt.WindowDoesNotAcceptFocus | Qt.WindowTransparentForInput
           | (ToolbarBridge.mode === 0 || ToolbarBridge.mode === 3 ? Qt.Tool : 0)

    // 同 Toolbar.qml:翻转 tick 让场景变脏,新的边距才会提交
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
