import QtQuick

// 画出来的小图标:关闭(✕)和设置(齿轮)。工具栏、状态面板共用。
// 用矩形拼出来,不依赖系统字体里有没有 ✕、⚙,线条粗细在所有机器上一样;只依赖 QtQuick,不碰窗口和平台。
// kind:"close" 或 "gear";color 是线条色;size 是图标的边长(像素,默认 14),线宽随它按比例走。
Item {
    id: icon

    property string kind: "close"
    property color color: "black"
    property real size: 14
    // 线宽:14 像素时约 1.6,取整到半个像素,免得在低分屏上糊成两层
    readonly property real stroke: Math.max(1, Math.round(size * 0.115 * 2) / 2)

    width: size
    height: size
    implicitWidth: size
    implicitHeight: size
    Accessible.ignored: true

    // ✕:两根交叉的线,各占对角线的约 72%,两端圆头
    Repeater {
        model: icon.kind === "close" ? [45, -45] : []
        delegate: Rectangle {
            required property real modelData
            width: icon.size * 0.78
            height: icon.stroke
            radius: icon.stroke / 2
            color: icon.color
            anchors.centerIn: parent
            rotation: modelData
            antialiasing: true
        }
    }

    // 齿轮:一圈环加八个齿,中间是空的
    Rectangle {
        visible: icon.kind === "gear"
        anchors.centerIn: parent
        width: icon.size * 0.68
        height: width
        radius: width / 2
        color: "transparent"
        border.width: Math.max(1.5, icon.stroke * 1.15)
        border.color: icon.color
        antialiasing: true
    }
    Repeater {
        model: icon.kind === "gear" ? 8 : 0
        delegate: Item {
            required property int index
            anchors.centerIn: parent
            width: 0
            height: 0
            rotation: index * 45
            Rectangle {
                // 齿从环的外沿伸出一小截;Item 在中心,y 向上为负
                width: icon.stroke * 1.5
                height: icon.size * 0.2
                x: -width / 2
                y: -icon.size / 2
                radius: width / 4
                color: icon.color
                antialiasing: true
            }
        }
    }
}
