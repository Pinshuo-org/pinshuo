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

    // 配色:跟候选卡片(主输入框)用同一份主题(ToolbarBridge.theme,和卡片共用一个加载器):
    // 设置里选的候选卡片主题和明暗、没选时是系统配色。胶囊的底是卡片的底色,字是卡片的文字色。
    // 还没读到主题时(JSON 为空)用原来的墨色和纸色。
    readonly property var pal: {
        if (ToolbarBridge.theme === "") return ({ factor: 1 })
        try { return JSON.parse(ToolbarBridge.theme) } catch (e) { return ({ factor: 1 }) }
    }
    readonly property bool themed: pal.surface !== undefined
    readonly property color ink: themed ? pal.surface : "#17191d"       // 胶囊底色
    readonly property color paper: themed ? pal.text : "#f2f0ea"        // 主要文字
    readonly property color mute: themed ? pal.mute : "#a9a79f"         // 次要文字、抓手、图标
    readonly property color hover: themed ? pal.hl : "#2c3038"          // 悬停和亮起的底色(卡片的高亮行色)
    // 按下:在悬停底色上再叠一层次要文字色,四个按钮共用,明暗主题下都比悬停深(浅色主题)或亮(深色主题)一档
    readonly property color press: Qt.tint(hover, Qt.alpha(mute, 0.28))
    readonly property color accent: themed ? pal.accent : "#f2f0ea"     // 标志的底色
    readonly property color onAccent: themed ? pal.onAccent : "#17191d" // 标志上的字
    readonly property color busyDot: themed ? pal.fresh : "#4a7bd9"     // 忙碌的点
    readonly property color busyText: themed ? pal.pending : "#8fb0f2"  // 忙碌的文字
    readonly property real k: pal.factor === undefined ? 1 : pal.factor
    readonly property bool calm: k <= 0
    function dur(ms) { return calm ? 1 : Math.max(1, Math.round(ms * k)) }

    readonly property bool busy: ToolbarBridge.busyLabel !== ""

    // 悬停提示:胶囊的窗口只盖住胶囊,画不出系统提示框,所以把名称那一格临时换成按钮的说明(格子宽度不变,胶囊和窗口不会改变大小)。
    // 说的是点一下会发生什么;幽灵不接收输入,所以没有提示。
    readonly property string hint: {
        if (suffixArea.containsMouse) return ToolbarBridge.voiceSuffix ? "临时关闭语音后缀" : "临时打开语音后缀"
        if (widthArea.containsMouse) return ToolbarBridge.fullWidth ? "切为半角符号" : "切为全角符号"
        if (punctArea.containsMouse) return ToolbarBridge.chinesePunct ? "切为英文标点" : "切为中文标点"
        if (gearArea.containsMouse) return "打开拼说设置"
        if (closeArea.containsMouse) return "关闭工具栏"
        return ""
    }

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
        // 细边:胶囊的底色和下面的窗口接近时(浅色主题落在浅色窗口上)仍能看出边缘;和卡片的边同色
        border.width: 1
        border.color: Qt.alpha(pill.mute, 0.28)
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
                color: pill.accent
                anchors.verticalCenter: parent.verticalCenter
                Text {
                    anchors.centerIn: parent
                    text: "拼"
                    color: pill.onAccent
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
                    visible: !pill.busy && pill.hint === ""
                    text: "拼说 Pinshuo"
                    color: pill.paper
                    font.pixelSize: 15
                    font.weight: Font.DemiBold
                }

                // 按钮的悬停说明:比名称小一号,放不下就省略(最长的六个字在默认字体下放得下)
                Text {
                    id: hintText
                    objectName: "hintText"
                    anchors.verticalCenter: parent.verticalCenter
                    width: nameSlot.width
                    visible: pill.hint !== ""
                    text: pill.hint
                    elide: Text.ElideRight
                    color: pill.paper
                    font.pixelSize: 13
                }

                Row {
                    id: busyLabel
                    objectName: "busyLabel"
                    visible: pill.busy && pill.hint === ""
                    anchors.verticalCenter: parent.verticalCenter
                    spacing: 4
                    width: nameSlot.width

                    Rectangle {
                        id: busyDot
                        width: 7; height: 7; radius: 3.5
                        anchors.verticalCenter: parent.verticalCenter
                        color: pill.busyDot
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
                        color: pill.busyText
                        font.pixelSize: 15
                        font.weight: Font.DemiBold
                    }
                }
            }

            // 语音后缀:点一下临时开或关语音上屏后缀,不改设置里的默认值(登出即恢复),下一次语音上屏起生效。开着时字亮起并有底色。
            // 放在全/半钮的左边:右边几个钮到胶囊右缘的距离不变。
            Rectangle {
                id: suffixBtn
                objectName: "suffixBtn"
                width: 26; height: 26; radius: 13
                anchors.verticalCenter: parent.verticalCenter
                color: suffixArea.pressed ? pill.press : (ToolbarBridge.voiceSuffix ? pill.hover : (suffixArea.containsMouse ? pill.hover : "transparent"))
                Text {
                    anchors.centerIn: parent
                    text: "尾"
                    color: ToolbarBridge.voiceSuffix ? pill.paper : pill.mute
                    font.pixelSize: 14
                    font.weight: ToolbarBridge.voiceSuffix ? Font.DemiBold : Font.Normal
                }
                MouseArea {
                    id: suffixArea
                    objectName: "suffixArea"
                    anchors.fill: parent
                    enabled: !pill.ghost
                    hoverEnabled: true
                    cursorShape: Qt.PointingHandCursor
                    Accessible.role: Accessible.Button
                    Accessible.name: ToolbarBridge.voiceSuffix ? "语音后缀已开（点击临时关闭）" : "语音后缀已关（点击临时打开）"
                    onClicked: ToolbarBridge.toggleVoiceSuffix()
                }
            }

            // 全角/半角:点一下切换,写进设置文件,前端下一个符号键起生效。全角时字亮起并有底色。
            // 在 dragArea 之上(Row 里、声明得更晚),所以按它不会开始拖动;不拿焦点。
            Rectangle {
                id: widthBtn
                objectName: "widthBtn"
                width: 26; height: 26; radius: 13
                anchors.verticalCenter: parent.verticalCenter
                color: widthArea.pressed ? pill.press : (ToolbarBridge.fullWidth ? pill.hover : (widthArea.containsMouse ? pill.hover : "transparent"))
                Text {
                    anchors.centerIn: parent
                    text: ToolbarBridge.fullWidth ? "全" : "半"
                    color: ToolbarBridge.fullWidth ? pill.paper : pill.mute
                    font.pixelSize: 14
                    font.weight: ToolbarBridge.fullWidth ? Font.DemiBold : Font.Normal
                }
                MouseArea {
                    id: widthArea
                    objectName: "widthArea"
                    anchors.fill: parent
                    enabled: !pill.ghost
                    hoverEnabled: true
                    cursorShape: Qt.PointingHandCursor
                    Accessible.role: Accessible.Button
                    Accessible.name: ToolbarBridge.fullWidth ? "全角符号（点击切换为半角）" : "半角符号（点击切换为全角）"
                    onClicked: ToolbarBridge.toggleWidth()
                }
            }

            // 中文/英文标点:中文标点时显示"，。"并亮起,英文标点时显示",."。
            Rectangle {
                id: punctBtn
                objectName: "punctBtn"
                width: 26; height: 26; radius: 13
                anchors.verticalCenter: parent.verticalCenter
                color: punctArea.pressed ? pill.press : (ToolbarBridge.chinesePunct ? pill.hover : (punctArea.containsMouse ? pill.hover : "transparent"))
                Text {
                    anchors.centerIn: parent
                    text: ToolbarBridge.chinesePunct ? "，。" : ",."
                    color: ToolbarBridge.chinesePunct ? pill.paper : pill.mute
                    font.pixelSize: 12
                    font.weight: ToolbarBridge.chinesePunct ? Font.DemiBold : Font.Normal
                }
                MouseArea {
                    id: punctArea
                    objectName: "punctArea"
                    anchors.fill: parent
                    enabled: !pill.ghost
                    hoverEnabled: true
                    cursorShape: Qt.PointingHandCursor
                    Accessible.role: Accessible.Button
                    Accessible.name: ToolbarBridge.chinesePunct ? "中文标点（点击切换为英文标点）" : "英文标点（点击切换为中文标点）"
                    onClicked: ToolbarBridge.togglePunct()
                }
            }

            // 齿轮:打开设置面板。在 dragArea 之上(它在 Row 里,声明得更晚),所以按它不会开始拖动;不移动工具栏,不拿焦点。
            Rectangle {
                id: gearBtn
                width: 26; height: 26; radius: 13
                anchors.verticalCenter: parent.verticalCenter
                color: gearArea.pressed ? pill.press : (gearArea.containsMouse ? pill.hover : "transparent")
                Icon {
                    anchors.centerIn: parent
                    kind: "gear"
                    size: 16
                    color: gearArea.containsMouse ? pill.paper : pill.mute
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
                color: closeArea.pressed ? pill.press : (closeArea.containsMouse ? pill.hover : "transparent")
                Icon {
                    anchors.centerIn: parent
                    kind: "close"
                    size: 12
                    color: closeArea.containsMouse ? pill.paper : pill.mute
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
