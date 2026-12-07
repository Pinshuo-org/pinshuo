import QtQuick
import pinshuo.ui

// 候选卡片、语音面板和状态提示。内容全部来自 UiBridge 的属性(Rust 一侧由界面协议的 Scene 算出)。
// 窗口:大小跟内容走;覆盖层模式下(ui.overlayMode 非 0)不抢焦点、置顶、点击穿透,并按光标或回退位置摆放。
Window {
    id: root

    property bool cardShown: false   // 卡片还在屏幕上(含离场前的停留)
    readonly property bool dark: ui.colorScheme === 2 || (ui.colorScheme === 0 && Application.styleHints.colorScheme === Qt.ColorScheme.Dark)
    readonly property int dur: ui.reduceMotion ? 0 : 160

    readonly property color surface: dark ? "#2b2d31" : "#f6f6f8"
    readonly property color text: dark ? "#f2f3f5" : "#1f2328"
    readonly property color subtext: dark ? "#a6abb3" : "#5f6670"
    readonly property color accent: "#3b82f6"
    readonly property color hl: dark ? "#34476b" : "#dbe7ff"
    readonly property int rowHeight: 34

    // 窗口比内容四周各大 12 像素,留给阴影。
    readonly property int pad: 12
    // 内容与光标之间的空隙。
    readonly property int caretGap: 6

    visible: cardShown || ui.voiceVisible || ui.noticeVisible
    width: stack.width + 2 * pad
    height: stack.height + 2 * pad
    color: "transparent"
    // 覆盖层模式(0 普通窗口,1 layer-shell,2 X11):不抢焦点、点击穿透(鼠标点选还没做,所以窗口不接鼠标)。
    // X11 上再绕过窗口管理器,否则它会给窗口加边框、焦点和位置策略。layer-shell 的层和键盘交互在 C++ 薄壳里设。
    flags: Qt.FramelessWindowHint | Qt.WindowStaysOnTopHint | Qt.WindowDoesNotAcceptFocus
           | (ui.overlayMode !== 0 ? Qt.WindowTransparentForInput : 0)
           | (ui.overlayMode === 2 ? Qt.X11BypassWindowManagerHint : (ui.overlayMode === 0 ? Qt.Tool : 0))

    // ---- 摆放 ----
    // 返回窗口左上角的全局逻辑坐标。
    //   有光标:内容左缘对齐光标左缘,放在光标下方;下方放不下就翻到上方;再夹进所在屏幕。
    //   没有光标(语音面板、Wayland 拿不到光标):水平居中,垂直按 Appearance 的回退位置(上中、中、下中;默认下中)。
    function clamp(v, lo, hi) { return Math.max(lo, Math.min(v, hi)) }
    function screenNamed(name) {
        const screens = Qt.application.screens
        for (let i = 0; i < screens.length; i++)
            if (name !== "" && screens[i].name === name) return screens[i]
        return null
    }
    function screenAt(px, py) {
        const screens = Qt.application.screens
        for (let i = 0; i < screens.length; i++) {
            const s = screens[i]
            if (px >= s.virtualX && px < s.virtualX + s.width && py >= s.virtualY && py < s.virtualY + s.height) return s
        }
        return null
    }
    function targetPosition() {
        const screens = Qt.application.screens
        if (screens.length === 0) return Qt.point(40, 40)
        const cw = stack.width
        const ch = stack.height
        let px, py, s
        if (ui.caretKnown) {
            s = screenNamed(ui.outputName) || screenAt(ui.caretX, ui.caretY) || screens[0]
            px = ui.caretX
            py = ui.caretY + ui.caretH + caretGap
            if (py + ch > s.virtualY + s.height) py = ui.caretY - caretGap - ch
        } else {
            s = screenNamed(ui.outputName) || screens[0]
            const frac = ui.fallbackPosition === 1 ? 0.25 : (ui.fallbackPosition === 2 ? 0.5 : 0.75)
            px = s.virtualX + (s.width - cw) / 2
            py = s.virtualY + s.height * frac - ch / 2
        }
        px = clamp(px, s.virtualX, s.virtualX + s.width - cw)
        py = clamp(py, s.virtualY, s.virtualY + s.height - ch)
        return Qt.point(Math.round(px) - pad, Math.round(py) - pad)
    }
    readonly property point target: targetPosition()
    onTargetChanged: ui.placeWindow(target.x, target.y)
    onVisibleChanged: if (visible) ui.placeWindow(target.x, target.y)

    UiBridge {
        id: ui
        Component.onCompleted: start()
    }

    // 卡片离场:LINGER 停留 1.5 秒再淡出(期间新的卡片取消离场);IMMEDIATE 立刻收起。
    Timer {
        id: linger
        interval: 1500
        onTriggered: root.cardShown = false
    }
    Connections {
        target: ui
        function onCardVisibleChanged() {
            if (ui.cardVisible) {
                linger.stop()
                root.cardShown = true
            } else if (ui.exitImmediate) {
                linger.stop()
                root.cardShown = false
            } else {
                linger.restart()
            }
        }
        function onSceneSeqChanged() {
            if (ui.snapshotDir !== "" && root.visible)
                snapshotTimer.restart()
        }
    }

    // 快照:等动画落定再截图。
    Timer {
        id: snapshotTimer
        interval: 450
        onTriggered: {
            const seq = ui.sceneSeq
            root.contentItem.grabToImage(function (r) {
                r.saveToFile(ui.snapshotDir + "/scene-" + seq + ".png")
            })
        }
    }

    // 软阴影:几层半透明圆角矩形叠出来。不用 MultiEffect,因为它需要着色器,
    // 软件渲染(远程桌面、虚拟机、没有 GPU)下整块内容会消失。
    component Shadow: Item {
        anchors.fill: parent
        z: -1
        Repeater {
            model: 4
            Rectangle {
                anchors.fill: parent
                anchors.margins: -(index + 1) * 2
                anchors.topMargin: -(index + 1) * 2 + 2
                radius: parent.parent.radius + (index + 1) * 2
                color: "black"
                opacity: 0.05
            }
        }
    }

    Column {
        id: stack
        x: root.pad
        y: root.pad
        spacing: 12

        // ---- 候选卡片 ----
        Rectangle {
            id: card
            visible: opacity > 0
            opacity: root.cardShown ? 1 : 0
            scale: root.cardShown ? 1 : 0.96
            Behavior on opacity { NumberAnimation { duration: root.dur } }
            Behavior on scale { NumberAnimation { duration: root.dur; easing.type: Easing.OutBack } }
            width: 360
            height: cardColumn.implicitHeight + 24
            radius: 12
            color: root.surface
            border.color: root.dark ? "#3d4046" : "#dcdde1"
            Shadow {}

            Column {
                id: cardColumn
                x: 12
                y: 12
                width: parent.width - 24
                spacing: 6

                // 累计行:本轮已上屏的文字。
                Text {
                    visible: ui.runText !== ""
                    width: parent.width
                    text: ui.runText
                    color: root.text
                    font.pixelSize: 16
                    elide: Text.ElideLeft
                    maximumLineCount: 2
                    wrapMode: Text.WrapAnywhere
                }
                Rectangle { visible: ui.runText !== "" && ui.preedit !== ""; width: parent.width; height: 1; color: root.dark ? "#3d4046" : "#dcdde1" }

                // 预编辑(拼音字母)。
                Text {
                    visible: ui.preedit !== ""
                    text: ui.preedit
                    color: root.subtext
                    font.pixelSize: 14
                }

                // 候选行,高亮方块跟着高亮项移动。
                Item {
                    visible: ui.candidates !== ""
                    width: parent.width
                    height: candidateRepeater.count * root.rowHeight
                    Rectangle {
                        width: parent.width
                        height: root.rowHeight
                        radius: 6
                        y: ui.highlight * root.rowHeight
                        color: ui.picked >= 0 ? root.accent : root.hl
                        Behavior on y { NumberAnimation { duration: root.dur; easing.type: Easing.OutBack } }
                        Behavior on color { ColorAnimation { duration: root.dur } }
                    }
                    Repeater {
                        id: candidateRepeater
                        model: ui.candidates === "" ? [] : ui.candidates.split("\u001f")
                        Row {
                            y: index * root.rowHeight
                            height: root.rowHeight
                            spacing: 8
                            leftPadding: 8
                            Text { text: (index + 1) + "."; color: root.subtext; font.pixelSize: 14; anchors.verticalCenter: parent.verticalCenter }
                            Text { text: modelData; color: root.text; font.pixelSize: 18; anchors.verticalCenter: parent.verticalCenter }
                        }
                    }
                }

                // 页码,只有多页时显示。
                Text {
                    visible: ui.pageCount > 1
                    anchors.right: parent.right
                    text: (ui.pageIndex + 1) + " / " + ui.pageCount
                    color: root.subtext
                    font.pixelSize: 12
                }
            }
        }

        // ---- 语音面板 ----
        Rectangle {
            id: voice
            visible: ui.voiceVisible
            width: 360
            height: voiceColumn.implicitHeight + 24
            radius: 16
            color: root.surface
            border.color: root.dark ? "#3d4046" : "#dcdde1"
            Shadow {}

            Column {
                id: voiceColumn
                x: 12
                y: 12
                width: parent.width - 24
                spacing: 8

                Text {
                    color: root.text
                    font.pixelSize: 15
                    text: {
                        if (ui.voicePhase === 1) return "正在听…"
                        if (ui.voicePhase === 2) return "识别中…"
                        switch (ui.voiceOutcome) {
                        case 1: return "已上屏"
                        case 2: return "没听到"
                        case 3: return "已取消"
                        case 4: return "识别失败"
                        }
                        return ""
                    }
                }
                // 音量条,只在录音中显示。
                Rectangle {
                    visible: ui.voicePhase === 1
                    width: parent.width
                    height: 6
                    radius: 3
                    color: root.dark ? "#3d4046" : "#e3e5e8"
                    Rectangle {
                        width: parent.width * ui.voiceLevel
                        height: parent.height
                        radius: 3
                        color: root.accent
                        Behavior on width { NumberAnimation { duration: root.dur / 2 } }
                    }
                }
                Text {
                    visible: ui.voiceDraft !== "" || ui.voiceFinal !== ""
                    width: parent.width
                    text: ui.voiceFinal !== "" ? ui.voiceFinal : ui.voiceDraft
                    color: ui.voiceFinal !== "" ? root.text : root.subtext
                    font.pixelSize: 16
                    wrapMode: Text.WrapAnywhere
                    maximumLineCount: 3
                    elide: Text.ElideRight
                }
            }
        }

        // ---- 能力状态提示 ----
        Rectangle {
            visible: ui.noticeVisible
            width: 360
            height: noticeText.implicitHeight + 20
            radius: 10
            color: root.dark ? "#4a3b1f" : "#fff4d6"
            Text {
                id: noticeText
                x: 12
                y: 10
                width: parent.width - 24
                text: ui.noticeText
                color: root.dark ? "#f6d38b" : "#7a5a00"
                font.pixelSize: 14
                wrapMode: Text.Wrap
            }
        }
    }
}
