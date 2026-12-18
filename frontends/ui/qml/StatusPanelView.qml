import QtQuick

// The content of the tray status panel: a "link diagram". The header is the overall status (the Pinshuo bubble's state figure, one summary sentence, and one sentence saying what is wrong),
// below it is Pinshuo's real chain: frontend → Gateway → pinyin and voice → each backend. Each link is a station; the lines between stations change color with their state:
// when healthy, light dots flow slowly along the line; when unavailable, the line breaks into dashes; when unknown, it is a gray dotted line. Each backend is a card in its engine's color, hung under the capability it serves, with its state and resource use in that one card.
// It depends only on QtQuick and does not touch windows or the platform: the host (today StatusPanel.qml's Window, and the Windows and macOS hosts later) gives it `rows`, `level`,
// `summary`, and listens for `settingsRequested` and `closeRequested`. For the data format see src/overview.rs: rows is
// [{ text, level, kind, name, state, detail, key, color, caps, hosting, location, usage }] (hosting and location appear only on backend rows: container or process, local or remote; if not declared it is "unknown"; usage is the resource use the backend reports, a ready-made line, empty if none; meters is the same use split into numbers { cpu, memory, memory_limit, memory_text, disk_text, pids }, unreadable items are null, and the whole object is null when nothing was reported), level is one of ok, warn, down, unknown,
// kind is frontend, gateway, capability, backend, in that fixed order: frontend, Gateway, capability, backend.
//
// State is shown with both text and color (green: normal, yellow: degraded or a backend not running, red: unavailable or cannot connect, gray: unknown); the colors match the tray icon,
// and every station carries its state word, so color-blind users read the same information from the text. Content updates live with the bindings; if the state changes while the panel is open, it refreshes in place.
//
// Backend cards: one card per backend; state, hosting, resource use, and the reason it is not healthy all sit in that one card, and the name is written only once. The first line is the state dot, the name, and the state word; on the right is "hosting · location · data directory · process count"; then CPU and memory. CPU is 100% per core; the bar fills up to one core and the number is written as is;
// when memory has a limit, a bar shows the share of the limit; with no limit only the number is written, no bar is drawn without a basis; when memory use is above 90% of the limit the bar and text switch to a warning color and "near limit" is written.
// Unreadable items are not drawn at all, not written as 0. The last line of the header is the total across backends, and says how many backends reported readings.
//
// There are only two motion effects: when the panel opens or a state changes, the stations appear one after another, and the figure jumps and sends out one ripple (each once); while open, the light dots on the lines flow slowly (when `motion` is false they stay still at fixed positions).
// The host sets `shown` to false when the panel is not visible, and the animations stop accordingly.
Rectangle {
    id: view

    property var rows: []
    property string level: "unknown"
    property string summary: ""
    property bool shown: true      // Whether the panel is visible: when not, all animations stop
    property bool motion: true     // When false there is no continuous animation at all (test snapshots, a future "reduce motion" switch)
    signal settingsRequested()
    signal closeRequested()

    // Palette: the warm paper colors of the toolbar and settings panel.
    readonly property color paper: "#f2f0ea"
    readonly property color card: "#fffdf8"
    readonly property color ink: "#17191d"
    readonly property color mute: "#625f58"
    readonly property color line: "#d9d5c9"
    readonly property color hover: "#dedbd0"
    // State colors for the dots and lines (matching the tray icon); the text uses a darker shade of the same family, which reads clearly on the warm paper (all above 4.5:1).
    readonly property var levelColors: ({ ok: "#3fb950", warn: "#e3b341", down: "#f85149", unknown: "#8b949e" })
    readonly property var levelInks: ({ ok: "#1a7f37", warn: "#8a5a00", down: "#c4232d", unknown: "#625f58" })
    readonly property var levelWords: ({ ok: "正常", warn: "降级", down: "不可用", unknown: "未知" })
    function levelColor(name) { return levelColors[name] !== undefined ? levelColors[name] : levelColors.unknown }
    function levelInk(name) { return levelInks[name] !== undefined ? levelInks[name] : levelInks.unknown }
    function levelWord(name) { return levelWords[name] !== undefined ? levelWords[name] : levelWords.unknown }
    function alpha(c, a) { return Qt.rgba(c.r, c.g, c.b, a) }

    readonly property real pad: 14

    // ---- Data: arrange the flat rows into stations on the chain ----
    // Stations = frontend, Gateway, each capability (with the backend cards hung under it), and backends not hung under any capability ("other backends").
    // A backend that serves more than one capability appears once under each capability.
    function buildStations(list) {
        var out = [], lanes = [], backends = []
        for (var i = 0; i < list.length; i++) {
            var r = list[i]
            var item = {
                idx: i, kind: r.kind || "backend", key: r.key || "", name: r.name || r.text, state: r.state || "",
                detail: r.detail || "", level: r.level, text: r.text, color: r.color || "", caps: r.caps || [], hosting: r.hosting || "", location: r.location || "", usage: r.usage || "", meters: r.meters || null, traffic: r.traffic || "", export: r.export || "", chips: []
            }
            if (item.kind === "backend") backends.push(item)
            else {
                out.push(item)
                if (item.kind === "capability") lanes.push(item)
            }
        }
        // A backend's resource use belongs to the backend, not to any one capability: a backend serving two capabilities has its card drawn in both places, but the resources are drawn only in the first place's card (meterHere), so they are not read twice.
        var placed = {}
        for (var b = 0; b < backends.length; b++)
            for (var l = 0; l < lanes.length; l++)
                if (backends[b].caps.indexOf(lanes[l].key) >= 0) {
                    var chip = {}
                    for (var field in backends[b]) chip[field] = backends[b][field]
                    chip.meterHere = placed[backends[b].idx] !== true
                    lanes[l].chips.push(chip)
                    placed[backends[b].idx] = true
                }
        var rest = []
        for (var k = 0; k < backends.length; k++) if (!placed[backends[k].idx]) { backends[k].meterHere = true; rest.push(backends[k]) }
        if (rest.length > 0) {
            var worst = "ok"
            for (var w = 0; w < rest.length; w++) {
                if (rest[w].level === "down") worst = "down"
                else if (rest[w].level === "warn" && worst !== "down") worst = "warn"
                else if (rest[w].level === "unknown" && worst === "ok") worst = "unknown"
            }
            out.push({ idx: -1, kind: "other", key: "", name: "其他后端", state: "", detail: "", level: worst, text: "", color: "", caps: [], hosting: "", location: "", usage: "", meters: null, traffic: "", export: "", chips: rest })
        }
        return out
    }
    readonly property var stations: buildStations(rows)
    readonly property var emptyStation: ({ idx: -1, kind: "", key: "", name: "", state: "", detail: "", level: "unknown", text: "", color: "", caps: [], hosting: "", location: "", usage: "", meters: null, traffic: "", export: "", chips: [] })

    // The sentence under the header: what is wrong. When everything is fine, say so in one sentence.
    readonly property string subline: {
        var bad = []
        for (var i = 0; i < rows.length; i++) {
            var r = rows[i]
            if (r.level === "ok") continue
            var name = r.name || r.text
            bad.push(r.kind === "capability" ? name + (r.state || "") : name + " " + (r.state || ""))
        }
        if (bad.length === 0) return rows.length === 0 ? "还没有拿到状态" : "各个环节都在正常运行"
        return bad.join(" · ")
    }

    // Byte counts are written in a human-readable form, with the same rule as format_bytes in src/overview.rs.
    function formatBytes(bytes) {
        var kib = 1024
        if (bytes >= kib * kib * kib) return (bytes / (kib * kib * kib)).toFixed(1) + " GiB"
        if (bytes >= kib * kib) return Math.round(bytes / (kib * kib)) + " MiB"
        return Math.round(bytes / kib) + " KiB"
    }
    // Totals across backends: only readings that exist are added; reporting is the number of backends with readings, backends is the total number of backends.
    readonly property var totals: {
        var cpu = 0, memory = 0, hasCpu = false, hasMemory = false, reporting = 0, backends = 0
        for (var i = 0; i < rows.length; i++) {
            var r = rows[i]
            if (r.kind !== "backend") continue
            backends++
            if (!r.meters) continue
            reporting++
            if (r.meters.cpu !== null && r.meters.cpu !== undefined) { cpu += r.meters.cpu; hasCpu = true }
            if (r.meters.memory !== null && r.meters.memory !== undefined) { memory += r.meters.memory; hasMemory = true }
        }
        var parts = []
        if (hasCpu) parts.push("CPU " + cpu + "%")
        if (hasMemory) parts.push("内存 " + formatBytes(memory))
        var text = parts.join(" · ")
        // Not every backend reported: the totals cover only those that did, and a separate line says so.
        var note = (text !== "" && reporting < backends) ? "仅 " + reporting + " / " + backends + " 个后端报告了读数" : ""
        return { text: text, note: note }
    }
    // Memory at or above this fraction of the limit counts as near the limit.
    readonly property real memoryNear: 0.9

    // ---- Animation clock ----
    property real flow: 0.3                     // Position of the light dots along the line (0 to 1); all lines share one clock
    NumberAnimation on flow {
        running: view.motion && view.shown
        from: 0; to: 1; duration: 2800; loops: Animation.Infinite
    }
    property real reveal: 2                     // On open, the stations appear one after another: 0 to 2, station i starts after i*0.12 and takes 0.8
    function localReveal(i) { return Math.max(0, Math.min(1, (reveal - i * 0.12) / 0.8)) }
    onShownChanged: {
        if (shown && motion) { revealAnimation.restart(); ripple.restart() }
        else if (!shown) { revealAnimation.stop(); ripple.stop(); reveal = 2; hop.y = 0 }
    }
    NumberAnimation {
        id: revealAnimation
        target: view; property: "reveal"
        from: 0; to: 2; duration: 760
        easing.type: Easing.OutCubic
    }
    onLevelChanged: if (motion && shown) ripple.restart()

    // For tests: the rows actually drawn right now (text and dot color), and the position of the buttons in the panel.
    // Rows are collected from the stations and backend cards actually drawn, and returned in the order of rows (a backend shown under two capabilities counts as one row).
    function renderedRows() {
        var found = {}
        function take(it) { if (it && it.rowIndex >= 0 && found[it.rowIndex] === undefined) found[it.rowIndex] = { text: it.label, color: String(it.dot) } }
        for (var i = 0; i < stationList.count; i++) {
            var st = stationList.itemAt(i)
            if (!st) continue
            take(st)
            for (var j = 0; j < st.chipCount(); j++) take(st.chipAt(j))
        }
        var out = []
        for (var n = 0; n < rows.length; n++) if (found[n] !== undefined) out.push(found[n])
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
    // For tests: both buttons can be reached by keyboard (Tab stops), not only by the mouse area.
    function tabStops() {
        return { close: closeButton.activeFocusOnTab, settings: settingsButton.activeFocusOnTab }
    }
    readonly property color headerDotColor: levelColor(level)
    // The header figures: four images in art/ (generated with Codex, provenance in art/README.md), loaded into the Qt resources through build.rs.
    // An unknown level name always uses the "unknown" image, consistent with the fallback of the state color and state word.
    readonly property string artBase: "qrc:/qt/qml/pinshuo/ui/art/"
    readonly property var moodNames: ({ ok: "ok", warn: "warn", down: "down", unknown: "unknown" })
    function moodName(name) { return moodNames[name] !== undefined ? moodNames[name] : moodNames.unknown }
    function moodSource(name) { return artBase + "mood-" + moodName(name) + ".png" }
    // A small illustration before each link's name (the same Codex-generated set, same palette, see art/README.md), and the gear on the "Open settings…" button.
    // The illustrations are decoration only: the state is still carried by the color dot, the state word and the text, so for a state that is not lit the illustration is dimmed (down 0.75, unknown 0.5) and it does not carry the state.
    // A link with no matching illustration returns an empty string, and the name stays left-aligned as usual.
    readonly property var glyphNames: ({ frontend: "frontend", gateway: "gateway", other: "backends", pinyin: "pinyin", speech: "speech" })
    function glyphName(kind, key) {
        if (kind === "capability") return glyphNames[key] !== undefined ? glyphNames[key] : ""
        return glyphNames[kind] !== undefined ? glyphNames[kind] : ""
    }
    function glyphSource(kind, key) { var n = glyphName(kind, key); return n === "" ? "" : artBase + "glyph-" + n + ".png" }
    function glyphOpacity(lvl) { return lvl === "down" ? 0.75 : (lvl === "unknown" ? 0.5 : 1) }
    // For tests: how many links should have an illustration, how many actually loaded, and whether the gear on the settings button loaded.
    function glyphState() {
        var want = 0, ready = 0
        for (var i = 0; i < stationList.count; i++) {
            var st = stationList.itemAt(i)
            if (!st || !st.hasGlyph) continue
            want++
            if (st.glyphReady) ready++
        }
        return { want: want, ready: ready, settings: settingsGlyph.status === Image.Ready }
    }
    readonly property string mood: moodName(level)                       // For tests: which image is shown right now
    readonly property bool moodReady: mascot.status === Image.Ready      // For tests: the image actually loaded

    // Width: besides the chain, the panel now has each backend's small "hosting · location" label, the data directory and process count, and the CPU and memory bars.
    // At the original 320 px, after the padding and trunk indent, the text had only about 220 px: the hosting label wrapped, "data … · N processes" was cut off on the left, and the progress bar was too short to tell apart.
    // Widened to 440 (body text about 340 px) so these fit on one line; when the host gives `maxWidth` (the usable width of its screen minus margins) it does not exceed that,
    // but it is not narrower than `minWidth`; on small screens the content falls back to wrapping and ellipses, so nothing is clipped.
    readonly property real preferredWidth: 440
    readonly property real minWidth: 300
    property real maxWidth: 0       // 0 means the host gave no limit
    width: maxWidth > 0 ? Math.max(minWidth, Math.min(preferredWidth, maxWidth)) : preferredWidth
    height: content.implicitHeight + pad * 2
    radius: 12
    color: paper
    border.width: 1
    border.color: line

    // A line segment between stations. Healthy and degraded: solid, with light dots flowing over it; unavailable: broken into dashes; unknown: gray dotted.
    // Inline components do not share scope with the outside, so the colors and the dot clock are passed in as properties.
    component Link: Item {
        id: link
        property string level: "unknown"
        property color tone: "#8b949e"
        property real flow: 0
        property real phase: 0
        readonly property bool alive: level === "ok" || level === "warn"
        width: 2
        visible: height > 0

        Rectangle {
            visible: link.alive
            anchors.fill: parent
            color: Qt.rgba(link.tone.r, link.tone.g, link.tone.b, 0.55)
        }
        Column {
            visible: !link.alive
            spacing: link.level === "down" ? 4 : 3
            Repeater {
                model: link.alive ? 0 : Math.ceil(link.height / (link.level === "down" ? 7 : 5))
                Rectangle {
                    width: 2
                    height: link.level === "down" ? 3 : 2
                    color: Qt.rgba(link.tone.r, link.tone.g, link.tone.b, link.level === "down" ? 0.9 : 0.55)
                }
            }
        }
        // A light dot: a very small bright point, faded at both ends, moving down the line; each line's phase is offset so it looks like a continuous flow.
        Rectangle {
            readonly property real t: (link.flow + link.phase) % 1
            visible: link.alive && link.height > 8
            width: 6; height: 6; radius: 3
            x: -2
            y: t * (link.height + 6) - 6
            color: Qt.lighter(link.tone, 1.35)
            opacity: Math.sin(t * Math.PI) * 0.95
        }
    }

    // A station's dot: a solid state-colored circle with a light point in the middle; when the state changes the color fades over.
    component Node: Item {
        id: node
        property color tone: "#8b949e"
        property real size: 14
        width: size; height: size
        Rectangle {
            anchors.fill: parent
            radius: width / 2
            color: node.tone
            Behavior on color { ColorAnimation { duration: 240 } }
            Rectangle {
                anchors.centerIn: parent
                width: parent.width * 0.32; height: width; radius: width / 2
                color: "#ffffff"
                opacity: 0.8
            }
        }
    }

    Column {
        id: content
        x: view.pad
        y: view.pad
        width: view.width - view.pad * 2
        spacing: 10

        // Header: the overall state figure, summary, what is wrong, and the close button. The background is a faint tint of the state color, which fades with the state.
        Rectangle {
            id: header
            width: parent.width
            height: Math.max(64, headerText.implicitHeight + 24)
            radius: 10
            color: view.alpha(view.headerDotColor, 0.14)
            Behavior on color { ColorAnimation { duration: 240 } }

            // The overall state figure: the Pinshuo bubble (the same bubble as the tray icon), with its expression changing by state, on a state-colored disc underneath,
            // so the state is still conveyed by three things, figure, color and text, not by color alone.
            Item {
                id: orb
                x: 10
                anchors.verticalCenter: parent.verticalCenter
                width: 72; height: 56
                // The ripple that spreads when the state changes and when the panel opens (only once).
                Rectangle {
                    id: rippleRing
                    anchors.centerIn: disc
                    width: disc.width; height: disc.height; radius: width / 2
                    color: "transparent"
                    border.width: 2
                    border.color: view.headerDotColor
                    opacity: 0
                    scale: 1
                }
                // The figure jumps: only once, on a state change and when the panel opens, together with the ripple.
                ParallelAnimation {
                    id: ripple
                    NumberAnimation { target: rippleRing; property: "scale"; from: 1; to: 1.5; duration: 760; easing.type: Easing.OutExpo }
                    NumberAnimation { target: rippleRing; property: "opacity"; from: 0.7; to: 0; duration: 760; easing.type: Easing.OutQuad }
                    SequentialAnimation {
                        NumberAnimation { target: hop; property: "y"; to: -6; duration: 120; easing.type: Easing.OutQuad }
                        NumberAnimation { target: hop; property: "y"; to: 0; duration: 300; easing.type: Easing.OutExpo }
                    }
                }
                Rectangle {
                    id: disc
                    objectName: "headerDisc"
                    anchors.centerIn: parent
                    anchors.horizontalCenterOffset: -7        // Sits under the bubble's body; the sound waves are on the right and are not counted in the center
                    width: 48; height: 48; radius: 24
                    color: view.alpha(view.headerDotColor, 0.26)
                    Behavior on color { ColorAnimation { duration: 240 } }
                }
                Image {
                    id: mascot
                    objectName: "headerMascot"
                    anchors.centerIn: parent
                    anchors.verticalCenterOffset: 1
                    width: 72; height: 54
                    source: view.moodSource(view.level)
                    fillMode: Image.PreserveAspectFit
                    smooth: true
                    mipmap: true
                    transform: Translate { id: hop }
                    Accessible.role: Accessible.StaticText
                    Accessible.name: "总体状态：" + view.levelWord(view.level)
                }
            }
            Column {
                id: headerText
                anchors.left: orb.right
                anchors.leftMargin: 8
                anchors.right: closeButton.left
                anchors.rightMargin: 6
                anchors.verticalCenter: parent.verticalCenter
                spacing: 2
                Text {
                    id: headline
                    objectName: "headline"
                    width: parent.width
                    text: view.summary === "" ? "拼说" : view.summary
                    color: view.ink
                    font.pixelSize: 15
                    font.bold: true
                    elide: Text.ElideRight
                }
                Text {
                    id: subline
                    objectName: "subline"
                    // When the summary already says it (for example "Pinshuo: Gateway cannot connect"), it is not repeated.
                    visible: view.summary.replace(/^拼说[:：]/, "") !== view.subline
                    width: parent.width
                    text: view.subline
                    color: view.mute
                    font.pixelSize: 12
                    wrapMode: Text.WordWrap
                    maximumLineCount: 2
                    elide: Text.ElideRight
                }
                Text {
                    id: totalLine
                    objectName: "totalLine"
                    visible: view.totals.text !== ""
                    width: parent.width
                    text: "后端合计 " + view.totals.text + (view.totals.note !== "" ? "\n" + view.totals.note : "")
                    color: view.mute
                    font.pixelSize: 11
                    wrapMode: Text.WordWrap
                    maximumLineCount: 3
                    elide: Text.ElideRight
                    Accessible.role: Accessible.StaticText
                    Accessible.name: text
                }
            }
            Rectangle {
                id: closeButton
                objectName: "closeButton"
                anchors.right: parent.right
                anchors.rightMargin: 8
                anchors.top: parent.top
                anchors.topMargin: 8
                width: 28; height: 28; radius: 14
                color: closeArea.pressed ? view.line : (closeArea.containsMouse ? view.hover : "transparent")
                // Keyboard: Tab reaches it, Enter and Space trigger it, with a focus ring (like the controls in the settings panel). Esc is not handled here; it bubbles up to the host to close the panel.
                activeFocusOnTab: true
                Icon { anchors.centerIn: parent; kind: "close"; size: 12; color: closeArea.containsMouse ? view.ink : view.mute }
                Accessible.role: Accessible.Button
                Accessible.name: "关闭状态面板"
                Accessible.focusable: true
                Accessible.onPressAction: view.closeRequested()
                Keys.onReturnPressed: view.closeRequested()
                Keys.onEnterPressed: view.closeRequested()
                Keys.onSpacePressed: view.closeRequested()
                MouseArea {
                    id: closeArea
                    anchors.fill: parent
                    hoverEnabled: true
                    cursorShape: Qt.PointingHandCursor
                    onClicked: view.closeRequested()
                }
                Rectangle {
                    objectName: "closeFocusRing"
                    anchors.fill: parent
                    anchors.margins: -3
                    radius: width / 2
                    color: "transparent"
                    border.width: 2
                    border.color: view.ink
                    visible: closeButton.activeFocus
                }
            }
        }

        // Chain: the frontend and Gateway are on the trunk; each capability branches off the Gateway, and backends hang under their capability.
        Rectangle {
            id: chain
            width: parent.width
            height: stationColumn.implicitHeight + 12
            radius: 8
            color: view.card
            border.width: 1
            border.color: view.line

            Column {
                id: stationColumn
                x: 10
                y: 6
                width: parent.width - 20

                // The model only gives the count: when a state changes the stations update in place (dots and backend card colors fade over), without rebuilding.
                Repeater {
                    id: stationList
                    model: view.stations.length
                    delegate: Item {
                        id: station
                        required property int index
                        readonly property var st: view.stations[index] || view.emptyStation
                        readonly property bool isLane: st.kind === "capability" || st.kind === "other"
                        readonly property var next: view.stations[index + 1] || null
                        readonly property real trunkX: 11                                  // The trunk's x coordinate (the center of the station dots)
                        readonly property real nodeSize: isLane ? 12 : 14
                        readonly property real nodeCenterX: isLane ? 33 : trunkX
                        readonly property real textX: nodeCenterX + nodeSize / 2 + 10
                        readonly property real nodeCenterY: 16                              // The midline of the name row
                        // For tests and renderedRows(): which row in rows this station corresponds to, the whole row's text, and the dot color.
                        readonly property int rowIndex: st.idx
                        readonly property string label: st.text
                        readonly property color dot: view.levelColor(st.level)
                        readonly property bool hasGlyph: glyph.source.toString() !== ""
                        readonly property bool glyphReady: glyph.status === Image.Ready
                        function chipCount() { return chips.count }
                        function chipAt(i) { return chips.itemAt(i) }

                        width: stationColumn.width
                        height: body.implicitHeight + 12
                        opacity: view.localReveal(index)
                        transform: Translate { y: (1 - view.localReveal(station.index)) * 6 }
                        Accessible.role: Accessible.StaticText
                        Accessible.name: st.text !== "" ? st.text + "，" + view.levelWord(st.level) : st.name
                        Accessible.ignored: st.text === ""

                        // Trunk: from the top of this row down to the dot is this link's own connection; from the dot to the bottom is the connection to the next link (its color is the next link's).
                        // A capability station branches off the trunk: the vertical line stays at trunkX, and a short horizontal segment joins the dot.
                        Link {
                            x: station.trunkX - 1
                            y: 0
                            height: station.index === 0 ? 0 : station.nodeCenterY
                            level: station.st.level
                            tone: view.levelColor(station.st.level)
                            flow: view.flow
                            phase: station.index * 0.23
                        }
                        Link {
                            x: station.trunkX - 1
                            y: station.nodeCenterY
                            height: station.next === null ? 0 : station.height - station.nodeCenterY
                            level: station.next === null ? "unknown" : station.next.level
                            tone: view.levelColor(level)
                            flow: view.flow
                            phase: station.index * 0.23 + 0.5
                        }
                        Rectangle {
                            visible: station.isLane
                            x: station.trunkX
                            y: station.nodeCenterY - 1
                            width: station.nodeCenterX - station.trunkX - station.nodeSize / 2
                            height: 2
                            color: view.alpha(view.levelColor(station.st.level), station.st.level === "unknown" ? 0.45 : 0.55)
                        }
                        Node {
                            objectName: "rowDot"
                            x: station.nodeCenterX - station.nodeSize / 2
                            y: station.nodeCenterY - station.nodeSize / 2
                            size: station.nodeSize
                            tone: view.levelColor(station.st.level)
                        }

                        Column {
                            id: body
                            x: station.textX
                            y: 6
                            width: parent.width - station.textX
                            spacing: 4
                            // Name and state word.
                            Item {
                                width: parent.width
                                height: 20
                                // The small illustration before the name: decoration only, not in the accessibility tree (the station's own name and state are already read out).
                                Image {
                                    id: glyph
                                    anchors.left: parent.left
                                    anchors.verticalCenter: parent.verticalCenter
                                    width: source.toString() !== "" ? 18 : 0
                                    height: 18
                                    source: view.glyphSource(station.st.kind, station.st.key)
                                    sourceSize: Qt.size(36, 36)
                                    fillMode: Image.PreserveAspectFit
                                    smooth: true
                                    mipmap: true
                                    asynchronous: false
                                    opacity: view.glyphOpacity(station.st.level)
                                    Behavior on opacity { NumberAnimation { duration: 240 } }
                                    Accessible.ignored: true
                                }
                                Text {
                                    anchors.left: glyph.right
                                    anchors.leftMargin: glyph.width > 0 ? 7 : 0
                                    anchors.right: stateWord.left
                                    anchors.rightMargin: 8
                                    anchors.verticalCenter: parent.verticalCenter
                                    text: station.st.name
                                    color: view.ink
                                    font.pixelSize: 13
                                    font.bold: !station.isLane
                                    elide: Text.ElideRight
                                }
                                Text {
                                    id: stateWord
                                    anchors.right: parent.right
                                    anchors.verticalCenter: parent.verticalCenter
                                    text: station.st.state
                                    color: view.levelInk(station.st.level)
                                    font.pixelSize: 12
                                    font.bold: station.st.level !== "ok"
                                }
                            }
                            // The reason (if any).
                            Text {
                                visible: station.st.detail !== ""
                                width: parent.width
                                text: station.st.detail
                                color: view.mute
                                font.pixelSize: 11
                                wrapMode: Text.WordWrap
                            }
                            // Buffer usage of the decision-event export (only the Gateway station has it; empty and not drawn when Gateway export is off): buffered, cumulative, dropped counts, and whether the collector service is online.
                            Text {
                                visible: station.st.export !== ""
                                objectName: "exportLine"
                                width: parent.width
                                text: "决策导出:" + station.st.export
                                color: view.mute
                                font.pixelSize: 11
                                wrapMode: Text.WordWrap
                            }
                            // Backends hung under this capability: one card per backend; state, hosting, resource use, and the reason it is not healthy all sit in that one card, and the name is not repeated in several places.
                            // First line: state dot, name, (state word when not healthy, memory near limit); on the right "hosting · location · data directory · process count";
                            // then the CPU and memory bars (drawn only when readable); last, the reason when not healthy. A backend serving two capabilities has a card in each place, and resources only in the first.
                            Column {
                                width: parent.width
                                spacing: 6
                                Repeater {
                                    id: chips
                                    model: station.st.chips.length
                                    delegate: Rectangle {
                                        id: chip
                                        required property int index
                                        readonly property var info: station.st.chips[index] || view.emptyStation
                                        readonly property int rowIndex: info.idx
                                        readonly property string label: info.text
                                        readonly property color dot: view.levelColor(info.level)
                                        readonly property bool healthy: info.level === "ok"
                                        readonly property color engine: info.color !== "" ? info.color : "#9aa0a8"
                                        // Resource use: reported by the backend; if it reported nothing, the whole block is not drawn.
                                        readonly property var m: info.meters
                                        readonly property bool showMeters: m !== null && m !== undefined && info.meterHere === true
                                        readonly property bool hasCpu: showMeters && m.cpu !== null && m.cpu !== undefined
                                        readonly property bool hasMemory: showMeters && m.memory !== null && m.memory !== undefined
                                        readonly property bool hasLimit: hasMemory && m.memory_limit > 0
                                        readonly property real memoryRatio: hasLimit ? Math.min(1, m.memory / m.memory_limit) : 0
                                        readonly property bool near: hasLimit && m.memory / m.memory_limit >= view.memoryNear
                                        // The string at the top right: hosting and location (if the Gateway did not declare them, "unknown", no guessing), plus data directory and process count.
                                        readonly property string meta: {
                                            var parts = []
                                            if (info.hosting !== "") parts.push(info.hosting + " · " + info.location)
                                            if (showMeters && m.disk_text !== "") parts.push("数据 " + m.disk_text)
                                            if (showMeters && m.pids > 0) parts.push(m.pids + " 个进程")
                                            return parts.join(" · ")
                                        }
                                        width: parent.width
                                        height: cardColumn.implicitHeight + 16
                                        radius: 8
                                        // A faint tint of the engine color as the background; when not healthy the border switches to the state color.
                                        color: healthy ? view.alpha(engine, 0.10) : "transparent"
                                        border.width: healthy ? 1 : 1.5
                                        border.color: healthy ? view.alpha(engine, 0.5) : view.levelColor(info.level)
                                        Behavior on color { ColorAnimation { duration: 240 } }
                                        Behavior on border.color { ColorAnimation { duration: 240 } }
                                        Accessible.role: Accessible.StaticText
                                        Accessible.name: info.text + "，" + view.levelWord(info.level) + (showMeters && info.usage !== "" ? "，资源占用：" + info.usage : "") + (info.meterHere === true && info.traffic !== "" ? "，调用统计：" + info.traffic : "") + (near ? "，内存接近上限" : "")

                                        Column {
                                            id: cardColumn
                                            x: 10
                                            y: 8
                                            width: parent.width - 20
                                            spacing: 4
                                            Item {
                                                width: parent.width
                                                height: 18
                                                Row {
                                                    id: lead
                                                    anchors.verticalCenter: parent.verticalCenter
                                                    spacing: 6
                                                    Rectangle {
                                                        anchors.verticalCenter: parent.verticalCenter
                                                        width: 8; height: 8; radius: 4
                                                        color: chip.dot
                                                        Behavior on color { ColorAnimation { duration: 240 } }
                                                    }
                                                    Text {
                                                        anchors.verticalCenter: parent.verticalCenter
                                                        text: chip.info.name
                                                        color: view.ink
                                                        font.pixelSize: 12
                                                        font.bold: true
                                                    }
                                                    Text {
                                                        visible: !chip.healthy
                                                        anchors.verticalCenter: parent.verticalCenter
                                                        text: chip.info.state
                                                        color: view.levelInk(chip.info.level)
                                                        font.pixelSize: 11
                                                        font.bold: true
                                                    }
                                                    // Memory at or above 90% of the limit: written out, not only shown by color.
                                                    Text {
                                                        visible: chip.near
                                                        anchors.verticalCenter: parent.verticalCenter
                                                        text: "内存接近上限"
                                                        color: view.levelInk("warn")
                                                        font.pixelSize: 10
                                                        font.bold: true
                                                    }
                                                }
                                                Text {
                                                    visible: chip.meta !== ""
                                                    anchors.left: lead.right
                                                    anchors.leftMargin: 8
                                                    anchors.right: parent.right
                                                    anchors.verticalCenter: parent.verticalCenter
                                                    horizontalAlignment: Text.AlignRight
                                                    text: chip.meta
                                                    color: view.mute
                                                    font.pixelSize: 10
                                                    elide: Text.ElideLeft
                                                }
                                            }
                                            // CPU: 100% per core; the bar fills up to one core and the number is written as is.
                                            Item {
                                                visible: chip.hasCpu
                                                width: parent.width
                                                height: 14
                                                Text { anchors.verticalCenter: parent.verticalCenter; text: "CPU"; color: view.mute; font.pixelSize: 10 }
                                                Text {
                                                    id: cpuValue
                                                    anchors.right: parent.right
                                                    anchors.verticalCenter: parent.verticalCenter
                                                    text: chip.hasCpu ? chip.m.cpu + "%" : ""
                                                    color: view.ink
                                                    font.pixelSize: 11
                                                }
                                                Rectangle {
                                                    anchors.left: parent.left
                                                    anchors.leftMargin: 34
                                                    anchors.right: cpuValue.left
                                                    anchors.rightMargin: 8
                                                    anchors.verticalCenter: parent.verticalCenter
                                                    height: 4; radius: 2
                                                    color: view.line
                                                    Rectangle {
                                                        height: parent.height; radius: 2
                                                        width: parent.width * Math.min(1, (chip.hasCpu ? chip.m.cpu : 0) / 100)
                                                        color: view.mute
                                                        Behavior on width { enabled: view.motion; NumberAnimation { duration: 240; easing.type: Easing.OutCubic } }
                                                    }
                                                }
                                            }
                                            // Memory: with a limit, the bar shows the share of the limit; with no limit, only the number.
                                            Item {
                                                visible: chip.hasMemory
                                                width: parent.width
                                                height: 14
                                                Text { anchors.verticalCenter: parent.verticalCenter; text: "内存"; color: view.mute; font.pixelSize: 10 }
                                                Text {
                                                    id: memValue
                                                    anchors.right: parent.right
                                                    anchors.verticalCenter: parent.verticalCenter
                                                    text: chip.hasMemory ? chip.m.memory_text : ""
                                                    color: chip.near ? view.levelInk("warn") : view.ink
                                                    font.pixelSize: 11
                                                    font.bold: chip.near
                                                }
                                                Rectangle {
                                                    visible: chip.hasLimit
                                                    anchors.left: parent.left
                                                    anchors.leftMargin: 34
                                                    anchors.right: memValue.left
                                                    anchors.rightMargin: 8
                                                    anchors.verticalCenter: parent.verticalCenter
                                                    height: 4; radius: 2
                                                    color: view.line
                                                    Rectangle {
                                                        height: parent.height; radius: 2
                                                        width: parent.width * chip.memoryRatio
                                                        color: chip.near ? view.levelInk("warn") : view.mute
                                                        Behavior on width { enabled: view.motion; NumberAnimation { duration: 240; easing.type: Easing.OutCubic } }
                                                    }
                                                }
                                            }
                                            // Call statistics: throughput, latency and failure count measured by the Gateway (including queueing), one line; backends not yet called are not drawn.
                                            Text {
                                                visible: chip.info.meterHere === true && chip.info.traffic !== ""
                                                width: parent.width
                                                text: chip.info.traffic
                                                color: view.mute
                                                font.pixelSize: 10
                                                elide: Text.ElideRight
                                            }
                                            // The reason when not healthy: the name is already above, so only the reason is written here.
                                            Text {
                                                visible: !chip.healthy && chip.info.detail !== ""
                                                width: parent.width
                                                text: chip.info.detail
                                                color: view.mute
                                                font.pixelSize: 11
                                                wrapMode: Text.WordWrap
                                            }
                                        }
                                    }
                                }
                            }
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
            activeFocusOnTab: true      // Keyboard: Tab reaches it, Enter and Space open settings, with a focus ring
            Row {
                anchors.centerIn: parent
                spacing: 7
                Image {
                    id: settingsGlyph
                    anchors.verticalCenter: parent.verticalCenter
                    width: 16
                    height: 16
                    source: view.artBase + "glyph-settings.png"
                    sourceSize: Qt.size(32, 32)
                    fillMode: Image.PreserveAspectFit
                    smooth: true
                    mipmap: true
                    asynchronous: false
                    Accessible.ignored: true
                }
                Text { anchors.verticalCenter: parent.verticalCenter; text: "打开设置…"; color: view.ink; font.pixelSize: 13 }
            }
            Accessible.role: Accessible.Button
            Accessible.name: "打开设置"
            Accessible.focusable: true
            Accessible.onPressAction: view.settingsRequested()
            Keys.onReturnPressed: view.settingsRequested()
            Keys.onEnterPressed: view.settingsRequested()
            Keys.onSpacePressed: view.settingsRequested()
            MouseArea {
                id: settingsArea
                anchors.fill: parent
                hoverEnabled: true
                cursorShape: Qt.PointingHandCursor
                onClicked: view.settingsRequested()
            }
            Rectangle {
                objectName: "settingsFocusRing"
                anchors.fill: parent
                anchors.margins: -3
                radius: 11
                color: "transparent"
                border.width: 2
                border.color: view.ink
                visible: settingsButton.activeFocus
            }
        }
    }
}
