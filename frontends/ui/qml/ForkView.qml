// Fork view of the voice choice card (decision 0088): the places where the texts differ are gathered at the top, one column of readings each, the one
// committed by default on a common middle row and the others above and below it; the whole sentence runs underneath as ordinary text. Pointing at a
// column lights its place in the sentence; pressing on a reading and sweeping across picks one in each column and chains them. Keys are handled by the
// frontend; a moved highlight arrives as a new `choice` and shows that item's readings.
import QtQuick

Item {
    id: view

    property var choice: null                 // ui.voiceChoice as an object; `forks` is described in view.rs
    property string family
    property real textPx: 20
    property color ink
    property color paper
    property color mute
    property color good
    property color warn
    property bool interactive: true           // false while recognition is still going on: the readings only show, nothing is picked yet
    property int minReadings: 1               // Rows kept free, so the panel does not jump while forks appear and go
    property bool reserve: false              // Keep the room for the columns even before there is any
    readonly property int maxShown: 5         // Readings per column; the rest are only in the row list
    // The highlighted item shares too little with the others: its own text is shown, without forks
    readonly property string stray: choice && choice.out && choice.out.indexOf(choice.highlight) >= 0 ? choice.texts[choice.highlight] : ""
    property real motion: 1                   // The panel's animation factor; 0 is reduced motion and everything lands at once
    property bool entrance: true              // false when these columns were already on screen (live view handing over to the choice card)
    readonly property bool calm: motion <= 0
    function dur(ms) { return calm ? 0 : Math.round(ms * motion) }
    signal composed(string text)              // The sentence after a pick made with the mouse
    signal committed(string text)             // The button at the end of the chain was clicked, or a sweep was let go on it
    // Every column is chained: the chain gets its end button
    readonly property bool chained: {
        if (!interactive || stray || columns.length === 0) return false
        for (var i = 0; i < columns.length; ++i) if (touched[columns[i]] !== true) return false
        return true
    }
    onChainedChanged: Qt.callLater(chain.requestPaint)
    readonly property real linkW: 24          // Length of the last stroke, from the last column to the button

    readonly property var forks: forksOf(choice)
    // One column per group of linked forks: the index of the group's first fork
    readonly property var columns: {
        var out = [], seen = {}
        for (var i = 0; i < forks.length; ++i) if (!seen[forks[i].link]) { seen[forks[i].link] = true; out.push(i) }
        return out
    }
    property int hoverLink: -1                // The column the pointer is on; its places in the sentence light up
    function esc(t) { return t.replace(/&/g, "&amp;").replace(/</g, "&lt;").replace(/>/g, "&gt;") }
    property var landing: ({})                // Forks whose new word is still flying to the sentence
    // [start, length] of every fork in the sentence as drawn
    readonly property var spots: {
        var p = (choice && choice.forks) || [], at = 0, out = [], f = 0
        for (var i = 0; i < p.length; ++i) {
            if (typeof p[i] === "string") { at += p[i].length; continue }
            var n = (p[i].r[picks[f] < p[i].r.length ? picks[f] : 0].t || "·").length
            out.push([at, n]); at += n; ++f
        }
        return out
    }
    readonly property string rich: {
        if (stray) return esc(stray)
        var p = (choice && choice.forks) || [], out = "", f = 0
        for (var i = 0; i < p.length; ++i) {
            if (typeof p[i] === "string") { out += esc(p[i].replace(/\n/g, " ")); continue }
            var r = p[i].r[picks[f] < p[i].r.length ? picks[f] : 0].t
            var lit = p[i].link === hoverLink
            out += '<span style="color:' + (landing[f] ? "transparent" : lit ? ink : touched[f] ? good : warn) + (lit ? ';background-color:' + warn : '') + '"><u>' + esc(r || "·") + '</u></span>'
            ++f
        }
        return out
    }
    readonly property int maxReadings: { var n = minReadings; for (var i = 0; i < forks.length; ++i) n = Math.max(n, Math.min(maxShown, forks[i].r.length)); return n }
    // The place in the column of the picked reading: one past the shown ones takes the last place
    function placeOf(f, i) { return Math.min(i, maxShown - 1) }
    readonly property int above: Math.floor(maxReadings / 2)
    readonly property int below: Math.floor((maxReadings - 1) / 2)
    readonly property real nodeH: Math.round(textPx * 1.4) + 14
    readonly property real gap: 8
    readonly property real lead: 6          // Room above the readings for the "×2" tag
    readonly property real lineH: lead + (above + below + 1) * (nodeH + gap)
    // Row of the i-th shown reading: the first on the middle row, then above, below, above...
    function rowOf(i) { return above + (i % 2 ? -(i + 1) / 2 : i / 2) }
    function yOf(i) { return lead + rowOf(i) * (nodeH + gap) }

    property var picks: []                    // Reading index per fork
    property var touched: []                  // Whether each fork was picked by the user
    property string seenForks: ""
    property int seenHighlight: -1
    readonly property string sentence: {
        if (stray) return stray
        var p = (choice && choice.forks) || [], out = "", f = 0
        for (var i = 0; i < p.length; ++i) {
            var next = p[i]
            if (typeof next !== "string") { next = next.r[picks[f] < next.r.length ? picks[f] : 0].t; ++f }
            // Two English words must not run together when a reading is put where the base text had nothing.
            if (/[A-Za-z0-9]$/.test(out) && /^[A-Za-z0-9]/.test(next)) out += " "
            out += next
        }
        return out
    }

    implicitHeight: (view.columns.length || view.reserve ? Math.max(flow.implicitHeight, view.reserve ? view.lineH : 0) + 6 : 0) + line.implicitHeight

    function forksOf(c) {
        var out = [], p = (c && c.forks) || []
        for (var i = 0; i < p.length; ++i) if (typeof p[i] !== "string") out.push(p[i])
        return out
    }
    // Rows are appended and removed, never rebuilt, so a column that stays keeps its place and animates instead of blinking
    ListModel { id: colModel }
    property bool settled: false              // The first columns are placed, so later moves may glide
    function syncColumns() {
        var seen = {}, n = 0, now = forksOf(choice)
        for (var i = 0; i < now.length; ++i) if (!seen[now[i].link]) { seen[now[i].link] = true; ++n }
        while (colModel.count < n) colModel.append({})
        if (colModel.count > n) colModel.remove(n, colModel.count - n)
        if (n === 0) settled = false
        else Qt.callLater(function () { view.settled = true })
    }
    function sync() {
        // Read from `choice` itself: the `forks` binding may not have caught up when the change handler runs
        var now = forksOf(choice), key = JSON.stringify(now), hl = choice ? choice.highlight : -1
        if (key === seenForks && hl === seenHighlight) return
        var moved = []                        // Arrow keys: the forks whose reading changes send their word down
        if (key === seenForks && interactive)
            for (var m = 0; m < now.length; ++m) if (hl >= 0 && hl < now[m].of.length && now[m].of[hl] !== picks[m]) moved.push(m)
        if (key !== seenForks) landing = ({})
        seenForks = key; seenHighlight = hl
        var p = [], t = []
        for (var i = 0; i < now.length; ++i) {
            p.push(hl >= 0 && hl < now[i].of.length ? now[i].of[hl] : 0)
            t.push(choice !== null && hl !== choice.autoIndex)
        }
        picks = p; touched = t
        syncColumns()
        for (var j = 0; j < moved.length; ++j) fly(moved[j])
        Qt.callLater(chain.requestPaint)
    }
    onChoiceChanged: sync()
    Component.onCompleted: sync()
    onImplicitHeightChanged: Qt.callLater(chain.requestPaint)
    onVisibleChanged: Qt.callLater(chain.requestPaint)

    // Picks reading `i` of fork `f`, and of every fork linked to it
    function pick(f, i) {
        if (picks[f] === i && touched[f]) return false
        var p = picks.slice(), t = touched.slice()
        for (var g = 0; g < forks.length; ++g) if (forks[g].link === forks[f].link) { p[g] = i; t[g] = true }
        picks = p; touched = t
        for (var h = 0; h < forks.length; ++h) if (forks[h].link === forks[f].link) fly(h)
        Qt.callLater(chain.requestPaint)
        return true
    }
    // The picked word leaves its column and lands on its place in the sentence
    function fly(f) {
        if (calm || !visible || stray) return
        var link = forks[f].link, cell = null
        for (var c = 0; c < cellRep.count; ++c) {
            var it = cellRep.itemAt(c)
            if (it && it.fork && it.fork.link === link) cell = it
        }
        if (!cell || f >= spots.length) return
        var word = forks[f].r[picks[f] < forks[f].r.length ? picks[f] : 0].t
        if (!word) return
        var a = line.positionToRectangle(spots[f][0]), b = line.positionToRectangle(spots[f][0] + spots[f][1])
        var mid = b.y === a.y ? (a.x + b.x) / 2 : a.x + fm.advanceWidth(word) / 2
        var l = Object.assign({}, landing); l[f] = true; landing = l
        flyer.createObject(view, {
            word: word, fork: f,
            fromX: cell.x + cell.width / 2, fromY: cell.y + yOf(placeOf(f, picks[f])) + 3,
            toX: mid, toY: line.y + a.y + (a.height - fm.height) / 2
        })
    }
    Component {
        id: flyer
        Item {
            id: fl
            property string word
            property int fork
            property real fromX
            property real fromY
            property real toX
            property real toY
            property real t: 0
            property real glow: 0
            z: 3
            Rectangle {                 // Where it landed, lit for a moment
                x: fl.toX - width / 2; y: fl.toY - 2
                width: ghost.width + 10; height: ghost.height + 4; radius: 6
                color: view.good
                opacity: fl.glow * 0.3
                scale: 1 + (1 - fl.glow) * 0.25
            }
            Text {
                id: ghost
                text: fl.word
                textFormat: Text.PlainText
                color: view.good
                font.family: view.family; font.pixelSize: view.textPx
                x: fl.fromX + (fl.toX - fl.fromX) * fl.t - width / 2
                y: fl.fromY + (fl.toY - fl.fromY) * fl.t
                scale: 1 + 0.18 * Math.sin(Math.PI * fl.t)
                visible: fl.t < 1
            }
            SequentialAnimation {
                running: true
                NumberAnimation { target: fl; property: "t"; from: 0; to: 1; duration: view.dur(300); easing.type: Easing.InOutCubic }
                ScriptAction { script: { var l = Object.assign({}, view.landing); delete l[fl.fork]; view.landing = l; fl.glow = 1 } }
                NumberAnimation { target: fl; property: "glow"; to: 0; duration: view.dur(340); easing.type: Easing.OutCubic }
                ScriptAction { script: fl.destroy() }
            }
        }
    }
    function nodeAt(x, y) {
        var cell = flow.childAt(x, y)
        if (!cell || !cell.fork) return null
        var ly = y - cell.y - lead, row = Math.floor(ly / (nodeH + gap))
        if (row < 0 || ly - row * (nodeH + gap) > nodeH) return null
        var d = row - above, place = d === 0 ? 0 : d < 0 ? -2 * d - 1 : 2 * d
        if (place >= Math.min(maxShown, cell.fork.r.length)) return null
        return { fork: cell.f, readingIndex: cell.readingAt(place) }
    }

    FontMetrics { id: fm; font.family: view.family; font.pixelSize: view.textPx }

    Flow {
        id: flow
        width: view.width - commitNode.width - view.linkW    // Room kept after the last column for the end button
        spacing: 16
        move: Transition { NumberAnimation { properties: "x,y"; duration: view.dur(240); easing.type: Easing.OutQuint } }
        Repeater {
            id: cellRep
            model: colModel
            delegate: Item {
                id: cell
                required property int index
                readonly property int f: index >= 0 && index < view.columns.length ? view.columns[index] : -1
                readonly property var fork: f >= 0 && f < view.forks.length ? view.forks[f] : null
                // The reading standing in the i-th place; a pick past the shown ones takes the last place
                function readingAt(i) { return i === view.maxShown - 1 && view.picks[f] >= view.maxShown ? view.picks[f] : i }
                readonly property real selY: view.yOf(view.placeOf(f, view.picks[f] || 0))
                property real slideY: selY
                Behavior on slideY { enabled: cell.settled; NumberAnimation { duration: view.dur(240); easing.type: Easing.OutBack; easing.overshoot: 1.2 } }
                onSlideYChanged: chain.requestPaint()
                onXChanged: chain.requestPaint()
                onYChanged: chain.requestPaint()
                // Columns come in one after another, left to right
                property bool settled: false       // Readings only animate once the column stands; a column handed over is simply there
                Component.onCompleted: {
                    if (cell.enter === 0) intro.start()
                    Qt.callLater(function () { if (cell) cell.settled = true })
                }
                property real enter: view.calm || !view.entrance ? 1 : 0
                opacity: enter
                transform: Translate { y: (1 - cell.enter) * 12 }
                SequentialAnimation {
                    id: intro
                    PauseAnimation { duration: view.dur(Math.max(0, Math.min(cell.index, 8)) * 45) }
                    NumberAnimation { target: cell; property: "enter"; to: 1; duration: view.dur(280); easing.type: Easing.OutQuint }
                }
                readonly property int places: {
                    var n = 0
                    for (var i = 0; fork && i < view.forks.length; ++i) if (view.forks[i].link === fork.link) ++n
                    return n
                }
                width: {
                    var w = 2 * view.textPx
                    for (var i = 0; fork && i < fork.r.length; ++i) w = Math.max(w, fm.advanceWidth(fork.r[i].t || "不要") + 18, fork.r[i].colors.length * 8 + 12)
                    return Math.ceil(w)
                }
                height: view.lineH
                Behavior on width { enabled: cell.settled; NumberAnimation { duration: view.dur(200); easing.type: Easing.OutQuint } }

                Repeater {
                    model: view.maxShown
                    delegate: Rectangle {
                        id: node
                        required property int index
                        readonly property bool shown: cell.fork !== null && index < Math.min(view.maxShown, cell.fork.r.length)
                        readonly property int readingIndex: shown ? cell.readingAt(index) : -1
                        readonly property var reading: shown && readingIndex < cell.fork.r.length ? cell.fork.r[readingIndex] : ({ t: "", names: [], colors: [] })
                        readonly property string word: reading ? reading.t : ""
                        readonly property bool on: shown && view.picks[cell.f] === readingIndex
                        readonly property bool taken: on && view.touched[cell.f] === true
                        x: 0
                        y: view.yOf(index)
                        opacity: shown ? 1 : 0
                        visible: opacity > 0.01
                        scale: shown ? 1 : 0.8
                        Behavior on opacity { enabled: cell.settled; NumberAnimation { duration: view.dur(180) } }
                        Behavior on scale { enabled: cell.settled; NumberAnimation { duration: view.dur(260); easing.type: Easing.OutQuint } }
                        Behavior on color { ColorAnimation { duration: view.dur(160) } }
                        width: cell.width; height: view.nodeH
                        radius: 10
                        color: taken ? Qt.tint(view.ink, Qt.rgba(view.good.r, view.good.g, view.good.b, 0.2)) : Qt.tint(view.ink, Qt.rgba(1, 1, 1, 0.07))
                        border.width: 1
                        border.color: Qt.rgba(1, 1, 1, 0.1)
                        Accessible.role: Accessible.RadioButton
                        Accessible.name: reading ? (reading.t || "不要这段") + "，" + reading.names.join("、") : ""
                        Accessible.checked: on
                        Accessible.ignored: !shown
                        Accessible.onPressAction: if (view.interactive && view.pick(cell.f, readingIndex)) view.composed(view.sentence)
                        Text {
                            anchors.horizontalCenter: parent.horizontalCenter
                            y: 3
                            // A reading that changes while recognition goes on pops, so the eye finds it
                            property real pop: 1
                            scale: pop
                            onTextChanged: if (node.shown && cell.settled && !view.calm) popIn.restart()
                            NumberAnimation on pop { id: popIn; running: false; from: 1.3; to: 1; duration: view.dur(260); easing.type: Easing.OutQuint }
                            text: node.word || "不要"
                            textFormat: Text.PlainText
                            color: node.word ? view.paper : view.mute
                            font.family: view.family; font.pixelSize: node.word ? view.textPx : Math.round(view.textPx * 0.7)
                        }
                        Row {   // One dot per engine that read it this way
                            anchors.horizontalCenter: parent.horizontalCenter
                            anchors.bottom: parent.bottom
                            anchors.bottomMargin: 4
                            spacing: 2
                            Repeater {
                                model: node.reading ? node.reading.colors : []
                                delegate: Rectangle {
                                    required property string modelData
                                    width: 6; height: 6; radius: 3
                                    color: modelData
                                }
                            }
                        }
                        Rectangle {
                            visible: cell.places > 1 && node.index === 0
                            z: 2
                            x: parent.width - width + 4; y: -6
                            width: tag.implicitWidth + 6; height: 12; radius: 4
                            color: view.ink
                            border.width: 1; border.color: Qt.rgba(1, 1, 1, 0.16)
                            Text { id: tag; anchors.centerIn: parent; text: "×" + cell.places; color: view.mute; font.family: view.family; font.pixelSize: 9 }
                        }
                    }
                }
                // The frame of what would be committed slides between readings: paper color by default, green once picked by hand
                Rectangle {
                    visible: cell.fork !== null
                    y: cell.slideY
                    width: cell.width; height: view.nodeH; radius: 10
                    color: "transparent"
                    border.width: 1.5
                    border.color: view.touched[cell.f] === true ? view.good : view.paper
                    Behavior on border.color { ColorAnimation { duration: view.dur(160) } }
                }
            }
        }
    }

    TextEdit {   // Everything recognized, as one ordinary sentence (a TextEdit only because it can tell where a character is)
        id: line
        y: view.columns.length || view.reserve ? Math.max(flow.implicitHeight, view.reserve ? view.lineH : 0) + 6 : 0
        width: view.width
        text: '<p style="white-space: pre-wrap; line-height: 130%; margin: 0">' + view.rich + '</p>'
        textFormat: TextEdit.RichText
        wrapMode: TextEdit.Wrap
        readOnly: true
        enabled: false
        color: view.paper
        font.family: view.family; font.pixelSize: view.textPx
        Behavior on y { enabled: !view.calm && view.settled; NumberAnimation { duration: view.dur(240); easing.type: Easing.OutQuint } }
    }

    // The chain joins the picked readings from column to column; a wrapped line of columns starts a new stroke
    Canvas {
        id: chain
        anchors.fill: parent
        // How far the chain is drawn, as (line of columns) * width + x; it grows toward the last pick
        property real reveal: 0
        property real end: 0
        onRevealChanged: requestPaint()
        onEndChanged: {
            if (view.calm || end < reveal) { grow.stop(); reveal = end }
            else { grow.to = end; grow.restart() }
        }
        NumberAnimation { id: grow; target: chain; property: "reveal"; duration: view.dur(320); easing.type: Easing.OutCubic }
        onPaint: {
            var c = getContext("2d")
            c.reset()
            c.clearRect(0, 0, width, height)
            c.strokeStyle = view.good
            c.lineWidth = 3
            c.lineCap = "round"
            c.globalAlpha = 0.75
            var prev = null, lines = -1, lastLine = null, last = 0
            for (var i = 0; i < cellRep.count; ++i) {
                var cell = cellRep.itemAt(i)
                if (!cell || view.touched[cell.f] !== true) continue
                var here = { x0: cell.x, x1: cell.x + cell.width, y: cell.y + cell.slideY + view.nodeH / 2, line: cell.y }
                if (here.line !== lastLine) { lastLine = here.line; ++lines }
                last = lines * width + here.x0
                if (prev && prev.line === here.line) {
                    var mid = (prev.x1 + here.x0) / 2
                    c.save()
                    c.beginPath()
                    c.rect(0, 0, Math.max(0, reveal - lines * width), height)
                    c.clip()
                    c.beginPath()
                    c.moveTo(prev.x1, prev.y)
                    c.bezierCurveTo(mid, prev.y, mid, here.y, here.x0, here.y)
                    c.stroke()
                    c.restore()
                }
                prev = here
            }
            if (view.chained && prev) {
                commitNode.x = prev.x1 + view.linkW
                commitNode.y = prev.y - view.nodeH / 2
                last = lines * width + commitNode.x
                c.save()
                c.beginPath()
                c.rect(0, 0, Math.max(0, reveal - lines * width), height)
                c.clip()
                c.beginPath()
                c.moveTo(prev.x1, prev.y)
                c.lineTo(commitNode.x, prev.y)
                c.stroke()
                c.restore()
            }
            Qt.callLater(function () { chain.end = last })
        }
    }

    Rectangle {   // End of the chain: commits the sentence without a trip to the footer. The MouseArea below handles it, so a sweep can end here.
        id: commitNode
        objectName: "forkChainCommit"
        z: 2
        width: commitText.implicitWidth + 22
        height: view.nodeH
        radius: 10
        color: area.overCommit ? Qt.lighter(view.good, 1.15) : view.good
        opacity: view.chained ? 1 : 0
        visible: opacity > 0.01
        scale: !view.chained ? 0.7 : area.arming && area.overCommit ? 0.95 : 1
        Behavior on opacity { NumberAnimation { duration: view.dur(200) } }
        Behavior on scale { NumberAnimation { duration: view.dur(260); easing.type: Easing.OutBack } }
        Accessible.role: Accessible.Button
        Accessible.name: "上屏"
        Accessible.ignored: !view.chained
        Accessible.onPressAction: if (view.chained) view.committed(view.sentence)
        Text { id: commitText; anchors.centerIn: parent; text: "上屏"; color: view.ink; font.family: view.family; font.pixelSize: Math.round(view.textPx * 0.75); font.weight: Font.Bold }
    }

    MouseArea {
        id: area
        function onCommit(x, y) { return view.chained && x >= commitNode.x && x <= commitNode.x + commitNode.width && y >= commitNode.y && y <= commitNode.y + commitNode.height }
        readonly property bool overCommit: containsMouse && onCommit(mouseX, mouseY)
        property bool arming: false              // Pressed on the end button
        anchors.fill: parent
        hoverEnabled: true              // Pointing works during recognition too; only picking waits for the choice card
        preventStealing: true
        cursorShape: view.interactive && (overCommit || view.nodeAt(mouseX, mouseY)) ? Qt.PointingHandCursor : Qt.ArrowCursor
        property real lastX: 0
        property real lastY: 0
        property bool sweeping: false
        onPressed: (e) => {
            arming = onCommit(e.x, e.y)
            if (arming) return
            var n = view.nodeAt(e.x, e.y)
            sweeping = view.interactive && n !== null
            if (!sweeping) return
            lastX = e.x; lastY = e.y
            view.pick(n.fork, n.readingIndex)
            view.composed(view.sentence)          // At once, so the countdown stops while the sweep goes on
        }
        onExited: view.hoverLink = -1
        onPositionChanged: (e) => {
            var under = view.nodeAt(e.x, e.y)
            view.hoverLink = under ? view.forks[under.fork].link : -1
            if (!sweeping) return
            // Sample along the movement so a fast sweep cannot jump over a fork
            var steps = Math.ceil(Math.hypot(e.x - lastX, e.y - lastY) / 6)
            for (var i = 1; i <= steps; ++i) {
                var n = view.nodeAt(lastX + (e.x - lastX) * i / steps, lastY + (e.y - lastY) * i / steps)
                if (n) view.pick(n.fork, n.readingIndex)
            }
            lastX = e.x; lastY = e.y
        }
        onReleased: (e) => {
            var commit = (arming || sweeping) && onCommit(e.x, e.y), swept = sweeping
            arming = false; sweeping = false
            if (commit) view.committed(view.sentence)
            else if (swept) view.composed(view.sentence)
        }
        onCanceled: { arming = false; sweeping = false }
    }
}
