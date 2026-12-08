import QtQuick
import pinshuo.ui

// 悬浮工具栏的胶囊:抓手、标志、名称、设置齿轮、关闭钮,右上角有可选的小标记。取自台阶 taijie-toolbar,
// 真的工具栏窗口(Toolbar.qml)和拖过另一块屏幕时的幽灵(ToolbarGhost.qml)共用它。
//
// 拖动:按住胶囊的任何地方(除了齿轮和关闭钮,它们在 Row 里、声明在拖动区域之后,盖在它上面)再移动。
// layer-shell 和 X11 下由我们摆窗口(ToolbarBridge.drag 改位置);普通窗口交给系统移动。
// 窗口大小只随内容变,不随动画变;右上角的标记画在胶囊上而不在 Row 里,所以出现和消失都不改变胶囊和窗口的大小。
Item {
    id: pill

    // false:真的胶囊,接收按下和拖动。true:幽灵,只是一张图,不接收输入。
    property bool ghost: false
    // 0 隐藏 .. 1 显示
    property real appear: 1
    // 幽灵显示期间,真的胶囊仍握着按下,但什么也不画
    property bool away: false

    width: bar.width
    height: bar.height

    // 配色:语音胶囊的墨色,配暖纸色的字
    readonly property color ink: "#17191d"
    readonly property color paper: "#f2f0ea"
    readonly property color mute: "#a9a79f"
    readonly property color hover: "#2c3038"

    readonly property var pal: {
        if (ToolbarBridge.theme === "") return ({ factor: 1 })
        try { return JSON.parse(ToolbarBridge.theme) } catch (e) { return ({ factor: 1 }) }
    }
    readonly property real k: pal.factor === undefined ? 1 : pal.factor
    readonly property bool calm: k <= 0
    function dur(ms) { return calm ? 1 : Math.max(1, Math.round(ms * k)) }

    readonly property bool busy: ToolbarBridge.busyLabel !== ""

    function screensJson() {
        const out = []
        const screens = Qt.application.screens
        for (let i = 0; i < screens.length; i++) {
            const s = screens[i]
            out.push({ name: s.name, x: s.virtualX, y: s.virtualY, w: s.width, h: s.height })
        }
        return JSON.stringify(out)
    }

    // ---- 拖动:指针自上一帧以来的位移,和上一次的指针位置,都用窗口自己的像素 ----
    property real pendX: 0
    property real pendY: 0
    property real lastX: 0
    property real lastY: 0

    // 每帧最多应用一次待处理的位移。窗口移动了桥实际摆放的量(夹过的),指针在窗口里的位置也随之移动同样的量;
    // lastX/lastY 跟着它,下一次的位移才对。
    function flushDrag() {
        const dx = Math.round(pendX), dy = Math.round(pendY)
        pendX = 0; pendY = 0
        if (dx === 0 && dy === 0) return
        const l0 = ToolbarBridge.left, t0 = ToolbarBridge.top
        ToolbarBridge.drag(dx, dy, screensJson())
        lastX -= ToolbarBridge.left - l0
        lastY -= ToolbarBridge.top - t0
    }

    Timer {
        id: frame
        interval: 16
        repeat: true
        onTriggered: pill.flushDrag()
    }

    Rectangle {
        id: bar
        objectName: "pillBar"
        width: row.implicitWidth + 20
        height: 52
        radius: height / 2
        color: pill.ink
        opacity: pill.appear * (pill.away ? 0 : 1)
        scale: 0.94 + 0.06 * pill.appear

        MouseArea {
            id: dragArea
            objectName: "dragArea"
            anchors.fill: parent
            enabled: !pill.ghost
            cursorShape: Qt.SizeAllCursor
            onPressed: (mouse) => {
                if (!ToolbarBridge.layered) { Window.window.startSystemMove(); return }
                pill.lastX = mouse.x; pill.lastY = mouse.y
                pill.pendX = 0; pill.pendY = 0
                ToolbarBridge.dragBegin()
                frame.start()
            }
            onPositionChanged: (mouse) => {
                if (!pressed || !ToolbarBridge.layered) return
                pill.pendX += mouse.x - pill.lastX
                pill.pendY += mouse.y - pill.lastY
                pill.lastX = mouse.x; pill.lastY = mouse.y
            }
            onReleased: {
                if (!ToolbarBridge.layered) return
                frame.stop()
                pill.flushDrag()
                ToolbarBridge.dragEnd(pill.screensJson())
            }
        }

        Row {
            id: row
            anchors.centerIn: parent
            spacing: 10

            // 抓手:六个点,拖动把手的样子(拖动本身是 dragArea,它盖住整个胶囊)
            Item {
                width: 22
                height: 36
                anchors.verticalCenter: parent.verticalCenter

                Grid {
                    anchors.centerIn: parent
                    columns: 2
                    spacing: 4
                    Repeater {
                        model: 6
                        Rectangle { width: 4; height: 4; radius: 2; color: pill.mute }
                    }
                }
            }

            // 标志
            Rectangle {
                width: 26; height: 26; radius: 8
                color: pill.paper
                anchors.verticalCenter: parent.verticalCenter
                Text {
                    anchors.centerIn: parent
                    text: "拼"
                    color: pill.ink
                    font.pixelSize: 16
                    font.bold: true
                }
            }

            // 名称;忙碌时变成"闪动的蓝点 + 文字"。名称占的宽度不变,所以胶囊和窗口不会改变大小。
            Item {
                id: nameSlot
                objectName: "nameSlot"
                width: nameText.implicitWidth
                height: 26
                anchors.verticalCenter: parent.verticalCenter

                Text {
                    id: nameText
                    objectName: "nameText"
                    anchors.verticalCenter: parent.verticalCenter
                    visible: !pill.busy
                    text: "拼说 Pinshuo"
                    color: pill.paper
                    font.pixelSize: 15
                    font.weight: Font.DemiBold
                }

                Row {
                    id: busyLabel
                    objectName: "busyLabel"
                    visible: pill.busy
                    anchors.verticalCenter: parent.verticalCenter
                    spacing: 4
                    width: nameSlot.width

                    Rectangle {
                        id: busyDot
                        width: 7; height: 7; radius: 3.5
                        anchors.verticalCenter: parent.verticalCenter
                        color: "#4a7bd9"
                        SequentialAnimation on opacity {
                            running: pill.busy && !pill.calm
                            loops: Animation.Infinite
                            NumberAnimation { to: 0.3; duration: pill.dur(600); easing.type: Easing.InOutSine }
                            NumberAnimation { to: 1; duration: pill.dur(600); easing.type: Easing.InOutSine }
                        }
                    }
                    Text {
                        anchors.verticalCenter: parent.verticalCenter
                        width: nameSlot.width - busyDot.width - parent.spacing
                        elide: Text.ElideRight
                        text: ToolbarBridge.busyLabel
                        color: "#8fb0f2"
                        font.pixelSize: 15
                        font.weight: Font.DemiBold
                    }
                }
            }

            // 齿轮:打开设置面板。在 dragArea 之上(它在 Row 里,声明得更晚),所以按它不会开始拖动;不移动工具栏,不拿焦点。
            Rectangle {
                id: gearBtn
                width: 26; height: 26; radius: 13
                anchors.verticalCenter: parent.verticalCenter
                color: gearArea.containsMouse ? pill.hover : "transparent"
                Text {
                    anchors.centerIn: parent
                    text: "⚙"
                    color: pill.mute
                    font.pixelSize: 15
                }
                MouseArea {
                    id: gearArea
                    objectName: "gearArea"
                    anchors.fill: parent
                    enabled: !pill.ghost
                    hoverEnabled: true
                    cursorShape: Qt.PointingHandCursor
                    Accessible.role: Accessible.Button
                    Accessible.name: "拼说设置"
                    onClicked: ToolbarBridge.reportSettings()
                }
            }

            Rectangle {
                id: closeBtn
                width: 26; height: 26; radius: 13
                anchors.verticalCenter: parent.verticalCenter
                color: closeArea.containsMouse ? pill.hover : "transparent"
                Text {
                    anchors.centerIn: parent
                    text: "✕"
                    color: pill.mute
                    font.pixelSize: 13
                }
                MouseArea {
                    id: closeArea
                    objectName: "closeArea"
                    anchors.fill: parent
                    enabled: !pill.ghost
                    hoverEnabled: true
                    cursorShape: Qt.PointingHandCursor
                    Accessible.role: Accessible.Button
                    Accessible.name: "关闭工具栏"
                    onClicked: ToolbarBridge.reportClosed()
                }
            }
        }

        // 右上角的小标记(如 EN):纯文字,画在胶囊的右上角、关闭钮上方。它是胶囊的子项而不是 Row 的,
        // 所以胶囊和窗口都不会改变大小。不处理输入。
        Text {
            id: badge
            objectName: "badge"
            visible: ToolbarBridge.badge !== ""
            anchors.top: parent.top
            anchors.topMargin: 4
            anchors.right: parent.right
            anchors.rightMargin: 14
            text: ToolbarBridge.badge
            color: pill.mute
            font.pixelSize: 9
            font.weight: Font.DemiBold
        }
    }
}
