import QtQuick
import pinshuo.ui

// The capsule of the floating toolbar: grip, badge, name, settings gear, close button, with an optional small badge at the top right. Taken from Taijie's taijie-toolbar,
// shared by the real toolbar window (Toolbar.qml) and the ghost shown when dragged across another screen (ToolbarGhost.qml).
//
// Dragging: press anywhere on the capsule and move (except the gear and close button, which are in the Row, declared after the drag area, and sit on top of it).
// Under layer-shell and X11 we place the window (ToolbarBridge.drag changes the position); a normal window is moved by the system.
// The window size changes only with content, not with animation; the top-right badge is drawn on the capsule rather than in the Row, so its appearing or disappearing changes neither the capsule's nor the window's size.
Item {
    id: pill

    // false: the real capsule, which receives presses and drags. true: the ghost, just an image, which receives no input.
    property bool ghost: false
    // 0 hidden .. 1 shown
    property real appear: 1
    // While the ghost is shown, the real capsule still holds the press but draws nothing
    property bool away: false

    width: bar.width
    height: bar.height

    // Colors: shared with the candidate card (the main input box) with the same theme (ToolbarBridge.theme, one loader shared with the card):
    // the candidate card theme and light/dark chosen in settings, or the system colors when none is chosen. The capsule's background is the card's background, and its text is the card's text color.
    // Until the theme has been read (JSON empty), the original ink and paper colors are used.
    readonly property var pal: {
        if (ToolbarBridge.theme === "") return ({ factor: 1 })
        try { return JSON.parse(ToolbarBridge.theme) } catch (e) { return ({ factor: 1 }) }
    }
    readonly property bool themed: pal.surface !== undefined
    readonly property color ink: themed ? pal.surface : "#17191d"       // Capsule background
    readonly property color paper: themed ? pal.text : "#f2f0ea"        // Primary text
    readonly property color mute: themed ? pal.mute : "#a9a79f"         // Secondary text, grip, icons
    readonly property color hover: themed ? pal.hl : "#2c3038"          // Hover and lit background (the card's highlight row color)
    // Pressed: the secondary text color layered over the hover background; shared by the four buttons; one step darker than hover in light themes, or lighter in dark themes
    readonly property color press: Qt.tint(hover, Qt.alpha(mute, 0.28))
    readonly property color accent: themed ? pal.accent : "#f2f0ea"     // Badge background
    readonly property color onAccent: themed ? pal.onAccent : "#17191d" // Text on the badge
    readonly property color busyDot: themed ? pal.fresh : "#4a7bd9"     // Busy dot
    readonly property color busyText: themed ? pal.pending : "#8fb0f2"  // Busy text
    readonly property real k: pal.factor === undefined ? 1 : pal.factor
    readonly property bool calm: k <= 0
    function dur(ms) { return calm ? 1 : Math.max(1, Math.round(ms * k)) }

    readonly property bool busy: ToolbarBridge.busyLabel !== ""

    // Hover hint: the capsule's window only covers the capsule and cannot draw a system tooltip, so the name cell temporarily shows the button's description (the cell width does not change, so the capsule and window keep their size).
    // It says what a click will do; the ghost takes no input, so it has no hint.
    readonly property string hint: {
        if (modeArea.containsMouse) return ToolbarBridge.inputMode === 2 ? "切到中文输入" : "切到英文输入"
        if (translateArea.containsMouse) return ToolbarBridge.translateNext === "" ? "关闭翻译" : "切到 " + ToolbarBridge.translateNext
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

    // ---- Drag: the pointer's displacement since the last frame, and its last position, both in the window's own pixels ----
    property real pendX: 0
    property real pendY: 0
    property real lastX: 0
    property real lastY: 0

    // Apply the pending displacement at most once per frame. The window moved by the amount the bridge actually placed (clamped), and the pointer's position in the window moves by the same amount;
    // lastX/lastY follow it, so the next displacement is correct.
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
        // Hairline border: keeps the edge visible when the capsule's background is close to the window below (light theme on a light window); same color as the card's border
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

            // Grip: six dots, the look of a drag handle (dragging itself is done by dragArea, which covers the whole capsule)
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

            // Badge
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

            // Name; when busy it becomes "a blinking blue dot + text". The width the name takes does not change, so the capsule and window keep their size.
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

                // Button hover description: one size smaller than the name; elided when it does not fit (the longest six-character one fits in the default font)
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

            // Chinese / English mode: shows the current one, a click asks the frontend for the other (a lone Shift tap does the same). Hidden when the frontend has no mode switch.
            Rectangle {
                id: modeBtn
                objectName: "modeBtn"
                visible: ToolbarBridge.inputMode !== 0
                width: 26; height: 26; radius: 13
                anchors.verticalCenter: parent.verticalCenter
                color: modeArea.pressed ? pill.press : pill.hover
                Text {
                    objectName: "modeText"
                    anchors.centerIn: parent
                    text: ToolbarBridge.inputMode === 2 ? "英" : "中"
                    color: pill.paper
                    font.pixelSize: 14
                    font.weight: Font.DemiBold
                }
                MouseArea {
                    id: modeArea
                    objectName: "modeArea"
                    anchors.fill: parent
                    enabled: !pill.ghost && ToolbarBridge.inputMode !== 0
                    hoverEnabled: true
                    cursorShape: Qt.PointingHandCursor
                    Accessible.role: Accessible.Button
                    Accessible.name: ToolbarBridge.inputMode === 2 ? "英文输入（点击切换为中文）" : "中文输入（点击切换为英文）"
                    onClicked: ToolbarBridge.pickMode()
                }
            }

            // Voice translation (decision 0066): a click chooses the next direction (off, then the list) and writes the persistent setting, so the choice survives a restart; the frontend reads it on the next press.
            // Shown only when the Gateway has translation configured. Fixed width, so the capsule does not resize on every click: off shows "译" dimmed, a direction shows its short label lit.
            Rectangle {
                id: translateBtn
                objectName: "translateBtn"
                visible: ToolbarBridge.translateAvailable
                width: 44; height: 26; radius: 13
                anchors.verticalCenter: parent.verticalCenter
                color: translateArea.pressed ? pill.press : (ToolbarBridge.translateLabel !== "" ? pill.hover : (translateArea.containsMouse ? pill.hover : "transparent"))
                Text {
                    objectName: "translateText"
                    anchors.centerIn: parent
                    text: ToolbarBridge.translateLabel === "" ? "译" : ToolbarBridge.translateLabel
                    color: ToolbarBridge.translateLabel === "" ? pill.mute : pill.paper
                    font.pixelSize: ToolbarBridge.translateLabel === "" ? 14 : 12
                    font.weight: ToolbarBridge.translateLabel === "" ? Font.Normal : Font.DemiBold
                }
                MouseArea {
                    id: translateArea
                    objectName: "translateArea"
                    anchors.fill: parent
                    enabled: !pill.ghost && ToolbarBridge.translateAvailable
                    hoverEnabled: true
                    cursorShape: Qt.PointingHandCursor
                    Accessible.role: Accessible.Button
                    Accessible.name: ToolbarBridge.translateLabel === "" ? "语音翻译已关（点击切换方向）" : "语音翻译 " + ToolbarBridge.translateLabel + "（点击切换）"
                    onClicked: ToolbarBridge.cycleTranslate()
                }
            }

            // Voice suffix: a click temporarily turns the voice commit suffix on or off without changing the default in settings (restored on logout); it takes effect from the next voice commit. When on, the text lights up and gets a background.
            // Placed to the left of the full/half button: the distance from the buttons on the right to the capsule's right edge does not change.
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

            // Full/half width: a click toggles it and writes the settings file; the frontend applies it from the next symbol key. When full width, the text lights up and gets a background.
            // Above dragArea (in the Row, declared later), so pressing it does not start a drag; it does not take focus.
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

            // Chinese/English punctuation: with Chinese punctuation it shows "，。" and lights up; with English punctuation it shows ",.".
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

            // Gear: opens the settings panel. Above dragArea (it is in the Row, declared later), so pressing it does not start a drag; it does not move the toolbar or take focus.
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

        // Small badge at the top right (such as EN): plain text, drawn at the capsule's top right above the close button. It is a child of the capsule, not of the Row,
        // so neither the capsule nor the window changes size. It handles no input.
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
