import QtQuick

// Drawn icons: close (✕) and settings (gear). Shared by the toolbar and the status panel.
// Built from rectangles, so they do not depend on whether the system font has ✕ or ⚙, and the line thickness is the same on every machine. Depends only on QtQuick; does not touch windows or the platform.
// kind: "close" or "gear"; color is the line color; size is the side length of the icon (pixels, default 14), and the line width scales with it.
Item {
    id: icon

    property string kind: "close"
    property color color: "black"
    property real size: 14
    // Line width: about 1.6 at 14 px, rounded to half a pixel so it does not blur into two layers on low-DPI screens
    readonly property real stroke: Math.max(1, Math.round(size * 0.115 * 2) / 2)

    width: size
    height: size
    implicitWidth: size
    implicitHeight: size
    Accessible.ignored: true

    // ✕: two crossing lines, each about 72% of the diagonal, with round ends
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

    // Gear: a ring plus eight teeth, hollow in the middle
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
                // The tooth sticks out a little from the outer edge of the ring; the Item is at the center, and y is negative upward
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
