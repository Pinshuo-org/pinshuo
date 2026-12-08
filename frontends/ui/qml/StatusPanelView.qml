import QtQuick

// 托盘状态面板的内容:标题行(总体状态和一句话)、每个部分一行(前端、Gateway、拼音、语音、各个 Provider)、"打开设置…"。
// 只依赖 QtQuick,不碰窗口和平台:宿主(今天是 StatusPanel.qml 的 Window,Windows、macOS 以后各自的宿主)给它 `rows`、`level`、
// `summary`,听它的 `settingsRequested`、`closeRequested`。数据格式见 src/overview.rs:rows 是
// [{ text, level }],level 是 ok、warn、down、unknown 之一。
//
// 每一行的状态用文字加色点两种方式表示(绿:正常,黄:降级或有后端没运行,红:不可用或连不上,灰:未知),颜色与托盘图标一致,
// 色盲用户读文字也一样完整。内容随绑定实时更新,面板开着时状态变了就地刷新。
Rectangle {
    id: view

    property var rows: []
    property string level: "unknown"
    property string summary: ""
    signal settingsRequested()
    signal closeRequested()

    // 调色:拼说工具栏和设置面板的暖纸色。
    readonly property color paper: "#f2f0ea"
    readonly property color card: "#fffdf8"
    readonly property color ink: "#17191d"
    readonly property color mute: "#625f58"
    readonly property color line: "#d9d5c9"
    readonly property color hover: "#dedbd0"
    readonly property var levelColors: ({ ok: "#3fb950", warn: "#e3b341", down: "#f85149", unknown: "#8b949e" })
    readonly property var levelWords: ({ ok: "正常", warn: "降级", down: "不可用", unknown: "未知" })
    function levelColor(name) { return levelColors[name] !== undefined ? levelColors[name] : levelColors.unknown }
    function levelWord(name) { return levelWords[name] !== undefined ? levelWords[name] : levelWords.unknown }

    readonly property real pad: 14
    readonly property real rowSpacing: 4

    width: 320
    height: content.implicitHeight + pad * 2
    radius: 12
    color: paper
    border.width: 1
    border.color: line

    // 给测试:此刻真正画出来的行(文字和色点颜色),以及按钮在面板里的位置。
    function renderedRows() {
        var out = []
        for (var i = 0; i < list.count; i++) {
            var item = list.itemAt(i)
            if (item) out.push({ text: item.label, color: String(item.dot) })
        }
        return out
    }
    function settingsButtonRect() {
        var p = settingsButton.mapToItem(view, 0, 0)
        return { x: p.x, y: p.y, width: settingsButton.width, height: settingsButton.height }
    }
    function closeButtonRect() {
        var p = closeButton.mapToItem(view, 0, 0)
        return { x: p.x, y: p.y, width: closeButton.width, height: closeButton.height }
    }
    readonly property color headerDotColor: levelColor(level)

    Column {
        id: content
        x: view.pad
        y: view.pad
        width: view.width - view.pad * 2
        spacing: 10

        // 标题行:总体状态点、摘要、关闭钮。
        Item {
            id: header
            width: parent.width
            height: 28
            Rectangle {
                id: headerDot
                objectName: "headerDot"
                x: 0
                anchors.verticalCenter: parent.verticalCenter
                width: 12; height: 12; radius: 6
                color: view.headerDotColor
                Accessible.role: Accessible.StaticText
                Accessible.name: "总体状态:" + view.levelWord(view.level)
            }
            Text {
                id: headline
                objectName: "headline"
                anchors.left: headerDot.right
                anchors.leftMargin: 10
                anchors.right: closeButton.left
                anchors.rightMargin: 8
                anchors.verticalCenter: parent.verticalCenter
                text: view.summary === "" ? "拼说" : view.summary
                color: view.ink
                font.pixelSize: 15
                font.bold: true
                elide: Text.ElideRight
            }
            Rectangle {
                id: closeButton
                objectName: "closeButton"
                anchors.right: parent.right
                anchors.verticalCenter: parent.verticalCenter
                width: 28; height: 28; radius: 14
                color: closeArea.containsMouse ? view.hover : "transparent"
                Text { anchors.centerIn: parent; text: "✕"; color: view.mute; font.pixelSize: 13 }
                Accessible.role: Accessible.Button
                Accessible.name: "关闭状态面板"
                Accessible.onPressAction: view.closeRequested()
                MouseArea {
                    id: closeArea
                    anchors.fill: parent
                    hoverEnabled: true
                    onClicked: view.closeRequested()
                }
            }
        }

        // 各部分的状态。
        Rectangle {
            id: listCard
            width: parent.width
            height: rowsColumn.implicitHeight + 16
            radius: 8
            color: view.card
            border.width: 1
            border.color: view.line
            Column {
                id: rowsColumn
                x: 10
                y: 8
                width: parent.width - 20
                spacing: view.rowSpacing
                Repeater {
                    id: list
                    model: view.rows
                    delegate: Item {
                        id: row
                        required property var modelData
                        readonly property string label: modelData.text
                        readonly property color dot: view.levelColor(modelData.level)
                        width: rowsColumn.width
                        height: Math.max(24, label_.implicitHeight + 6)
                        Accessible.role: Accessible.StaticText
                        Accessible.name: label + "," + view.levelWord(modelData.level)
                        Rectangle {
                            id: dot_
                            objectName: "rowDot"
                            anchors.verticalCenter: parent.verticalCenter
                            width: 10; height: 10; radius: 5
                            color: row.dot
                        }
                        Text {
                            id: label_
                            anchors.left: dot_.right
                            anchors.leftMargin: 10
                            anchors.right: parent.right
                            anchors.verticalCenter: parent.verticalCenter
                            text: row.label
                            color: view.ink
                            font.pixelSize: 13
                            wrapMode: Text.WordWrap
                        }
                    }
                }
            }
        }

        Rectangle {
            id: settingsButton
            objectName: "settingsButton"
            width: parent.width
            height: 34
            radius: 8
            color: settingsArea.pressed ? view.line : (settingsArea.containsMouse ? view.hover : "transparent")
            border.width: 1
            border.color: view.line
            Text { anchors.centerIn: parent; text: "打开设置…"; color: view.ink; font.pixelSize: 13 }
            Accessible.role: Accessible.Button
            Accessible.name: "打开设置"
            Accessible.onPressAction: view.settingsRequested()
            MouseArea {
                id: settingsArea
                anchors.fill: parent
                hoverEnabled: true
                onClicked: view.settingsRequested()
            }
        }
    }
}
