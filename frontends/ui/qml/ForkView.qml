// Fork view of the voice choice card (decision 0088): the places where the texts differ are gathered at the top, one column of readings each on a single
// track that never wraps and is looked at through a window as wide as the card (the camera: `camX`), the one
// committed by default on a common middle row and the others above and below it; the whole sentence runs underneath as ordinary text. Pointing at a
// column (anywhere in its lane) lights its place in the sentence; pressing on a reading and sweeping across picks one in each column and chains them. Keys are handled by the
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
    function wash(a) { return Qt.rgba(paper.r, paper.g, paper.b, a) }
    property bool interactive: true           // false while recognition is still going on: the readings only show, nothing is picked yet
    property string frameStyle: "blink"       // Settings `voice-fork-frame`: blink, slow, fast, steady or off
    property string frameColor: "yellow"      // Settings `voice-fork-frame-color`; yellow and green are the theme's
    readonly property color frameInk: ({ green: good, blue: "#4da3ff", red: "#ff5f57", white: paper })[frameColor] || warn
    property bool homophones: false           // Settings `voice-fork-homophone`: a click on a homophone picks it at the other unpicked places too
    property bool prechain: true              // Settings `voice-fork-prechain`: chain sure columns in advance, and hold trial cards
    property int minReadings: 1               // Rows kept free, so the panel does not jump while forks appear and go
    property bool reserve: false              // Keep the room for the columns even before there is any
    readonly property int maxShown: 5         // Readings per column; the rest are only in the row list
    // The highlighted item takes no part in the forks: its own text is shown, until a reading is picked
    readonly property string stray: !picked && choice && choice.out && choice.out.indexOf(choice.highlight) >= 0 ? choice.texts[choice.highlight] : ""
    property bool picked: false               // A reading was picked here since the forks or the highlight last changed
    property real motion: 1                   // The panel's animation factor; 0 is reduced motion and everything lands at once
    property string idleText                  // Shown with a waveform in the reserved room while there is no column
    property real clock: 0                    // Seconds; moves the waveform
    property real level: 0                    // Microphone volume, 0 to 1
    property bool entrance: true              // false when these columns were already on screen (live view handing over to the choice card)
    readonly property bool calm: motion <= 0
    function dur(ms) { return calm ? 0 : Math.round(ms * motion) }
    signal composed(string text)              // The sentence after a pick made with the mouse
    signal ticked()                           // The pointer moved onto another reading of a fork
    property string underReading: ""          // The reading last under the pointer, so resting on one ticks once
    function feel(n) {
        pointed = n ? { fork: n.fork, readingIndex: n.readingIndex } : null
        var key = n ? n.fork + ":" + n.readingIndex : ""
        if (key === underReading) return
        underReading = key
        if (n && interactive) view.ticked()
    }
    signal committed(string text)             // The button at the end of the chain was clicked, or a sweep was let go on it
    // Switches after the end button (decision 0090): [{ kind, on }]. Each is a column of two, the default on the chain's row. `set` holds what the user chose
    // (null: untouched). Letting go on the first button takes the defaults, and sweeping back past a column forgets what was chosen there.
    readonly property var options: (interactive && choice && choice.options) || []
    property var set: []
    readonly property bool allSet: {
        if (!ready || options.length === 0) return false
        for (var i = 0; i < options.length; ++i) if (set[i] !== true && set[i] !== false) return false
        return true
    }
    // For the bridge: 1 on, 0 off, -1 untouched
    function flag(kind) {
        for (var i = 0; i < options.length; ++i) if (options[i].kind === kind) return set[i] === true ? 1 : set[i] === false ? 0 : -1
        return -1
    }
    function labelOf(kind, on) { return kind === "suffix" ? (on ? "加尾巴" : "不加尾巴") : (on ? "翻译" : "不翻译") }
    readonly property real optionW: Math.ceil(fm.advanceWidth("不加尾巴")) + 18
    readonly property real optionGap: 16
    // Where the first button and the columns after it stand on the track
    readonly property real commitX: pad + cols.width + linkW
    function optionX(i) { return commitX + commitNode.width + linkW + i * (optionW + optionGap) }
    readonly property real optionsW: ready && options.length ? linkW + options.length * (optionW + optionGap) - optionGap + linkW + commitNode.width : 0
    function choose(i, on) {
        if (set[i] === on) return false
        var s = set.slice(); s[i] = on; set = s
        held = true
        Qt.callLater(chain.requestPaint)
        return true
    }
    // Forgets the columns that start at or right of `trackX`
    function forget(trackX) {
        var s = set.slice(), changed = false
        for (var i = 0; i < options.length; ++i)
            if (optionX(i) > trackX && (s[i] === true || s[i] === false)) { s[i] = null; changed = true }
        if (!changed) return false
        set = s
        Qt.callLater(chain.requestPaint)
        return true
    }
    function commitDefaults() { forget(-1); view.committed(view.sentence) }
    // The chain has its end button from the start: no column has to be visited first
    readonly property bool ready: interactive && !stray && columns.length > 0

    // Columns chained in advance (decision 0095): at every fork of the column the reading committed by default is at least `sureChance`
    // likely by the Gateway's model (`p`), or without a model holds `sureShare` of the weight. Only that reading is chained, so the sentence shown is still the one Enter and the countdown commit. Nothing is chained
    // once another row is highlighted or a sentence comes back, and on a trial card.
    readonly property real sureShare: 0.8
    readonly property real sureChance: 0.95
    // Every `trialEvery`-th card, by a hash of its readings, is a trial: nothing chained in advance and the readings in reverse order, to
    // measure how much the offer sways the pick (0: never)
    property int trialEvery: 10
    property bool trial: false
    // Whether the rule holds for each column, and the columns it actually chains
    readonly property var qualified: {
        var auto = choice ? choice.autoIndex : -1, no = {}
        var own = forks.map(function (f) {
            var at = auto >= 0 && auto < f.of.length ? f.of[auto] : -1, total = 0
            if (f.r[at] && f.r[at].p !== undefined) return f.r[at].p >= sureChance
            for (var i = 0; i < f.r.length; ++i) total += weightOf(f.r[i])
            return !!f.r[at] && total > 0 && weightOf(f.r[at]) >= sureShare * total - 1e-9
        })
        for (var i = 0; i < forks.length; ++i) if (!own[i]) no[forks[i].link] = true
        return forks.map(function (f) { return !no[f.link] })
    }
    readonly property var sure: {
        var on = prechain && interactive && !trial && !!choice && choice.highlight === choice.autoIndex && !choice.picks
        return qualified.map(function (q) { return on && q })
    }
    // Whether fork `f` is on the chain
    function linked(f) { return touched[f] === true || sure[f] === true }
    // Every column is chained: the chain reaches its end button
    readonly property bool chained: {
        if (!ready) return false
        for (var i = 0; i < columns.length; ++i) if (!linked(columns[i])) return false
        return true
    }
    readonly property real linkW: 24          // Length of the last stroke, from the last column to the button

    readonly property var forks: forksOf(choice)
    // One column per group of linked forks: the index of the group's first fork
    readonly property var columns: {
        var out = [], seen = {}
        for (var i = 0; i < forks.length; ++i) if (!seen[forks[i].link]) { seen[forks[i].link] = true; out.push(i) }
        return out
    }
    // Columns and their places in the sentence carry the same number, from three columns on; a digit key goes to the column
    function numberOf(link) {
        if (!interactive || columns.length < 3) return ""   // Two are told apart by pointing at them
        for (var c = 0; c < columns.length; ++c) if (forks[columns[c]] && forks[columns[c]].link === link) return String(c + 1)
        return ""
    }
    // The reading whose engines are named: the one pointed at, else the one picked in the column the arrow keys are on
    property var pointed: null
    readonly property var named: {
        var at = pointed
        if (!at && cursor >= 0 && cursor < columns.length) at = { fork: columns[cursor], readingIndex: picks[columns[cursor]] || 0 }
        var f = at && forks[at.fork]
        if (!f || !f.r[at.readingIndex]) return null
        var mark = numberOf(f.link)          // The chip stands where the column's number is, so it carries it
        return { fork: at.fork, text: (mark ? mark + "  " : "") + f.r[at.readingIndex].names.join(" · ") }
    }
    property int hoverLink: -1                // The reading or sentence word the pointer is on; that column's places in the sentence light up
    // The lane under the pointer, framed with a glow: { x, width, link } in view coordinates, or null (link -1: a switch). A lane takes half of the gap
    // to each neighbour, so there is no dead spot between two of them; the switches after the chain are lanes too.
    readonly property var lane: {
        if (!(area.containsMouse || area.pressed) || area.mouseX < 0 || area.mouseX > width || area.mouseY < 0 || area.mouseY >= lineH) return null
        var half = cols.spacing / 2, x = area.mouseX + camX
        var laid = cols.width                 // Read so the binding follows the layout
        for (var c = 0; laid >= 0 && c < cellRep.count; ++c) {
            var it = cellRep.itemAt(c)
            if (it && x >= pad + it.x - half && x < pad + it.x + it.width + half) return { x: pad + it.x - half - camX, width: it.width + half * 2, link: it.fork ? it.fork.link : -1 }
        }
        for (var o = 0; ready && o < options.length; ++o) {
            var left = optionX(o) - optionGap / 2
            if (x >= left && x < left + optionW + optionGap) return { x: left - camX, width: optionW + optionGap, link: -1 }
        }
        return null
    }
    readonly property int laneLink: lane ? lane.link : -1     // The framed lane's places in the sentence light up with it
    readonly property int cursorLink: cursor >= 0 && cursor < columns.length && forks[columns[cursor]] ? forks[columns[cursor]].link : -1
    function esc(t) { return t.replace(/&/g, "&amp;").replace(/</g, "&lt;").replace(/>/g, "&gt;") }
    property var landing: ({})                // Forks whose new word is still flying to the sentence
    // [start, length] of every fork in the sentence as drawn
    readonly property var spots: {
        var p = (choice && choice.forks) || [], at = 0, out = [], f = 0
        for (var i = 0; i < p.length; ++i) {
            if (typeof p[i] === "string") { at += p[i].length; continue }
            var n = (p[i].r[drawn[f] < p[i].r.length ? drawn[f] : 0].t || "·").length
            out.push([at, n]); at += n + numberOf(p[i].link).length; ++f
        }
        return out
    }
    readonly property string rich: {
        if (stray) return esc(stray)
        var p = (choice && choice.forks) || [], out = "", f = 0
        for (var i = 0; i < p.length; ++i) {
            if (typeof p[i] === "string") { out += esc(p[i].replace(/\n/g, " ")); continue }
            var r = p[i].r[drawn[f] < p[i].r.length ? drawn[f] : 0].t
            var lit = p[i].link === hoverLink || p[i].link === laneLink || p[i].link === cursorLink
            var changes = previewing && recommendedPicks[f] !== picks[f]     // What the recommended route would alter
            out += '<span style="color:' + (landing[f] ? "transparent" : lit || changes ? ink : linked(f) ? good : warn) + (changes ? ';background-color:' + good : lit ? ';background-color:' + warn : '') + '"><u>' + esc(r || "·") + '</u></span>'
            var mark = numberOf(p[i].link)
            if (mark) out += '<sup style="color:' + mute + '">' + mark + '</sup>'
            ++f
        }
        return out
    }
    readonly property int maxReadings: { var n = minReadings; for (var i = 0; i < forks.length; ++i) n = Math.max(n, Math.min(maxShown, forks[i].r.length)); return n }
    // The place in the column of the picked reading: one past the shown ones takes the last place
    function placeOf(f, i) { return Math.min(flipped(f, i), maxShown - 1) }
    // On a trial card the readings stand in reverse order; the same call turns a place back into a reading
    function flipped(f, i) {
        var n = forks[f] ? forks[f].r.length : 0
        return trial && n <= maxShown && i < n ? n - 1 - i : i
    }
    readonly property int above: Math.floor(maxReadings / 2)
    readonly property int below: Math.floor((maxReadings - 1) / 2)
    readonly property real nodeH: Math.round(textPx * 1.4) + 14
    readonly property real gap: 8
    readonly property real lead: 18         // Room above the readings for the column number, the engine names and the "×2" tag
    readonly property real lineH: lead + (above + below + 1) * (nodeH + gap)
    // Row of the i-th shown reading: the first on the middle row, then above, below, above...
    function rowOf(i) { return above + (i % 2 ? -(i + 1) / 2 : i / 2) }
    function yOf(i) { return lead + rowOf(i) * (nodeH + gap) }

    property var picks: []                    // Reading index per fork
    property var handPicked: []               // Whether the user picked it here (or in the sentence a reopened card brings back)
    property bool previewing: false           // The sentence shows the recommended route while its button is pointed at
    readonly property var drawn: previewing ? recommendedPicks : picks
    // Keyboard (decision 0088): the column the arrow keys are on, and the number of the last key applied
    property int cursor: -1
    property int seenKey: 0
    property var touched: []                  // Whether each fork was picked by the user
    property string seenForks: ""
    property int seenHighlight: -1
    readonly property string sentence: stray ? stray : sentenceOf(picks)
    // The recommended route: at every fork the reading with the most behind it (`w`, decision 0092: engines weighted by how often they were
    // picked, and the voiceprint vote). A tie goes to the one committed by default, else the first listed.
    // Forks picked by hand keep their reading.
    readonly property var recommendedPicks: forks.map(function (f, n) { return handPicked[n] === true ? picks[n] : suggestedAt(f) })
    function weightOf(r) { return r.w !== undefined ? r.w : r.names.length }
    function suggestedAt(f) {
        var auto = choice ? choice.autoIndex : -1
        var best = auto >= 0 && auto < f.of.length ? f.of[auto] : 0
        for (var i = 0; i < f.r.length; ++i) if (weightOf(f.r[i]) > weightOf(f.r[best]) + 1e-9) best = i
        return best
    }
    readonly property string recommended: sentenceOf(recommendedPicks)
    // The sentence with reading `at[n]` taken at the n-th fork
    function sentenceOf(at) { return walk(at).text }
    // Decision 0091: "start,length,byHand,flags;…" for every fork of that sentence, counted in Unicode characters. `flags` (decision 0095):
    // 1 measured, 2 not the suggested reading, 4 the rule holds (chained in advance unless 16), 8 not the reading first offered, 16 trial card
    function flagsOf(n, i) {
        var f = forks[n], auto = choice ? choice.autoIndex : -1
        if (!interactive || !f) return 0
        var offered = auto >= 0 && auto < f.of.length ? f.of[auto] : 0
        return 1 + (i !== suggestedAt(f) ? 2 : 0) + (qualified[n] === true ? 4 : 0) + (i !== offered ? 8 : 0) + (trial ? 16 : 0) + (f.r[offered] && f.r[offered].p !== undefined ? 32 : 0)
    }
    function marksOf(at) { return stray ? "" : walk(at).marks.join(";") }
    function walk(at) {
        var p = (choice && choice.forks) || [], out = "", f = 0, marks = []
        for (var i = 0; i < p.length; ++i) {
            var next = p[i], fork = typeof next !== "string"
            if (fork) next = next.r[at[f] < next.r.length ? at[f] : 0].t
            // Two English words must not run together when a reading is put where the base text had nothing.
            if (/[A-Za-z0-9]$/.test(out) && /^[A-Za-z0-9]/.test(next)) out += " "
            if (fork) { marks.push(Array.from(out).length + "," + Array.from(next).length + "," + (handPicked[f] === true ? 1 : 0) + "," + flagsOf(f, at[f] || 0)); ++f }
            out += next
        }
        return { text: out, marks: marks }
    }

    implicitHeight: (view.columns.length || view.reserve ? view.lineH + 6 : 0) + line.implicitHeight

    // ---- The camera over the track of columns ----
    property real camX: 0
    readonly property real pad: 4             // Room for the "×n" tag and the frame at both ends of the track
    readonly property real trackW: columns.length ? pad * 2 + cols.width + (interactive ? linkW + commitNode.width + optionsW : 0) : 0
    readonly property real maxCam: Math.max(0, trackW - width)
    readonly property real hintW: 80          // Width of the "还有 N 处" marks
    property bool follow: true                // While recognizing the camera stays with the newest column, until the user looks elsewhere
    property bool held: false                 // The countdown has already been told to stop
    function clampCam(x) { return Math.max(0, Math.min(maxCam, x)) }
    function moveCam(x, glide) {
        var to = clampCam(x)
        pan.stop()
        if (glide && !calm && visible) { pan.from = camX; pan.to = to; pan.start() }
        else camX = to
    }
    NumberAnimation { id: pan; target: view; property: "camX"; duration: view.dur(280); easing.type: Easing.OutQuint }
    // The user moves the camera: looking further along must not let the countdown commit meanwhile
    function look(x, glide) {
        if (maxCam <= 0) return
        hold()
        follow = clampCam(x) >= maxCam - 1
        moveCam(x, glide)
    }
    function hold() {
        if (!interactive || held) return
        held = true
        view.composed("")
    }
    function cellOf(f) {
        for (var c = 0; f >= 0 && f < forks.length && c < cellRep.count; ++c) {
            var it = cellRep.itemAt(c)
            if (it && it.fork && it.fork.link === forks[f].link) return it
        }
        return null
    }
    // Brings the column of fork `f` to the middle; the first and last ones stop at the ends of the track
    function show(f) {
        var cell = cellOf(f)
        if (cell) moveCam(pad + cell.x + cell.width / 2 - width / 2, true)
    }
    // The pointer draws the track along: moving right in the right half brings later columns toward the middle, moving left in the left half goes back.
    // Only movement does it, so a resting pointer holds still. A longer track goes faster, up to three times the pointer.
    function drag(x, dx) {
        if (maxCam <= 0 || !(dx > 0 ? x > width / 2 : x < width / 2)) return
        look(camX + dx * Math.max(1, Math.min(3, maxCam / (width * 0.35))), false)
    }
    // Takes over from another view of the same columns, then goes back to the start
    function arriveFrom(x) {
        pan.stop()
        camX = x
        Qt.callLater(function () { view.moveCam(0, true) })
    }
    function hiddenColumns(before) {
        var n = 0, total = cols.width          // Read so the binding follows the layout
        for (var i = 0; total >= 0 && i < cellRep.count; ++i) {
            var it = cellRep.itemAt(i)
            if (it && (before ? pad + it.x < camX - 1 : pad + it.x + it.width > camX + width + 1)) ++n
        }
        return n
    }
    onMaxCamChanged: {
        if (!visible) return
        if (!interactive && follow) moveCam(maxCam, true)
        else if (camX > maxCam) moveCam(maxCam, false)
    }
    onCamXChanged: chain.requestPaint()
    onChainedChanged: {
        chain.requestPaint()
        if (chained && picked && !area.sweeping) Qt.callLater(function () { view.moveCam(view.maxCam, true) })
    }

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
        // The key is the readings alone: a vote arriving later (decision 0092) must not undo what has been picked.
        var now = forksOf(choice), hl = choice ? choice.highlight : -1
        var key = JSON.stringify(now.map(function (f) { return [f.of, f.r.map(function (r) { return r.t })] }))
        if (now.length === 0) seenKey = 0
        if (key === seenForks && hl === seenHighlight) return
        var moved = []                        // Arrow keys: the forks whose reading changes send their word down
        if (key === seenForks && interactive)
            for (var m = 0; m < now.length; ++m) if (hl >= 0 && hl < now[m].of.length && now[m].of[hl] !== picks[m]) moved.push(m)
        if (key !== seenForks) landing = ({})
        seenForks = key; seenHighlight = hl
        var hash = 0
        for (var q = 0; q < key.length; ++q) hash = (hash * 31 + key.charCodeAt(q)) % 1000003
        trial = interactive && prechain && trialEvery > 0 && now.length > 0 && hash % trialEvery === 0
        held = false
        picked = false
        set = []
        if (now.length === 0) follow = true
        var back = interactive && choice && choice.picks && choice.picks.length === now.length ? choice.picks : null
        var p = [], t = [], h = []
        for (var i = 0; i < now.length; ++i) {
            p.push(back ? back[i] : hl >= 0 && hl < now[i].of.length ? now[i].of[hl] : 0)
            t.push(back !== null || (choice !== null && hl !== choice.autoIndex))
            h.push(back !== null)
        }
        if (back) picked = true
        cursor = -1
        pointed = null
        previewing = false
        picks = p; touched = t; handPicked = h
        syncColumns()
        for (var j = 0; j < moved.length; ++j) fly(moved[j])
        if (moved.length) Qt.callLater(function () { view.show(moved[0]) })
        Qt.callLater(chain.requestPaint)
    }
    // An arrow key from the frontend: left and right move between the columns, up and down take the reading above or below in that column.
    function applyKey() {
        var k = choice && choice.key
        if (!k || k[0] === seenKey) return
        seenKey = k[0]
        if (!interactive || columns.length === 0 || k[0] === 0) return
        if (k[1] === 5) {                   // A digit: to that column, or nowhere
            if (k[2] >= 1 && k[2] <= columns.length) {
                cursor = k[2] - 1
                var to = columns[cursor]
                Qt.callLater(function () { view.show(to) })
            }
            return
        }
        var left = k[1] === 1, sideways = left || k[1] === 2
        var fresh = cursor < 0              // The first arrow only shows where the keys are
        cursor = fresh ? 0 : sideways ? Math.max(0, Math.min(columns.length - 1, cursor + (left ? -1 : 1))) : cursor
        var f = columns[cursor], cell = cellOf(f)
        if (!cell) return
        if (!sideways && !fresh) {
            var n = Math.min(maxShown, forks[f].r.length), order = []   // Places from the top row down
            for (var i = n - 1; i >= 1; --i) if (i % 2) order.push(i)
            for (var j = 0; j < n; j += 2) order.push(j)
            var at = order.indexOf(placeOf(f, picks[f])) + (k[1] === 3 ? -1 : 1)
            pick(f, cell.readingAt(order[Math.max(0, Math.min(n - 1, at))]))
            view.composed(view.sentence)
        }
        Qt.callLater(function () { view.show(f) })
    }
    onChoiceChanged: { sync(); applyKey() }
    Component.onCompleted: sync()
    onImplicitHeightChanged: Qt.callLater(chain.requestPaint)
    onVisibleChanged: Qt.callLater(chain.requestPaint)

    // Picks reading `i` of fork `f`, and of every fork linked to it
    function pick(f, i) {
        if (picks[f] === i && touched[f]) return false
        var p = picks.slice(), t = touched.slice(), h = handPicked.slice()
        for (var g = 0; g < forks.length; ++g) if (forks[g].link === forks[f].link) { p[g] = i; t[g] = true; h[g] = true }
        picks = p; touched = t; handPicked = h
        picked = true
        held = true                           // A pick is followed by composed(), which stops the countdown
        for (var h = 0; h < forks.length; ++h) if (forks[h].link === forks[f].link) fly(h)
        Qt.callLater(chain.requestPaint)
        return true
    }
    // The sounds reading `r` of `fork` shares with another spelling: the character positions where the two differ
    function confused(fork, r) {
        var out = {}
        for (var i = 0; r.s && i < fork.r.length; ++i) {
            var o = fork.r[i]
            if (o.t === r.t || !o.s || o.s.join(" ") !== r.s.join(" ")) continue
            var a = Array.from(r.t), b = Array.from(o.t)
            for (var k = 0; k < a.length; ++k) if (a[k] !== b[k]) out[k] = true
        }
        return out
    }
    // A click on a homophone (她 rather than 他): every other fork not picked yet that is torn between spellings of the same sound takes the same
    // character. Forks already picked stay as they are, and so does one where not exactly one reading fits.
    function pickHomophones(f, i) {
        if (!homophones || !forks[f]) return
        var from = forks[f].r[i], want = {}, chars = Array.from(from.t)
        for (var k in confused(forks[f], from)) want[from.s[k]] = chars[k]
        var p = picks.slice(), t = touched.slice(), h = handPicked.slice(), moved = []
        for (var g = 0; g < forks.length; ++g) {
            if (t[g]) continue
            var fits = []
            for (var j = 0; j < forks[g].r.length; ++j) {
                var r = forks[g].r[j], at = Object.keys(confused(forks[g], r)), word = Array.from(r.t)
                if (at.length && at.every(function (n) { return want[r.s[n]] === word[n] })) fits.push(j)
            }
            if (fits.length !== 1) continue
            for (var l = 0; l < forks.length; ++l) if (forks[l].link === forks[g].link) { p[l] = fits[0]; t[l] = true; h[l] = true; moved.push(l) }
        }
        if (!moved.length) return
        picks = p; touched = t; handPicked = h
        for (var m = 0; m < moved.length; ++m) fly(moved[m])
        Qt.callLater(chain.requestPaint)
    }
    // The picked word leaves its column and lands on its place in the sentence
    function fly(f) {
        if (calm || !visible || stray) return
        var cell = cellOf(f)
        if (!cell || f >= spots.length) return
        var word = forks[f].r[picks[f] < forks[f].r.length ? picks[f] : 0].t
        if (!word) return
        var a = line.positionToRectangle(spots[f][0]), b = line.positionToRectangle(spots[f][0] + spots[f][1])
        var mid = b.y === a.y ? (a.x + b.x) / 2 : a.x + fm.advanceWidth(word) / 2
        var l = Object.assign({}, landing); l[f] = true; landing = l
        flyer.createObject(view, {
            word: word, fork: f,
            fromX: Math.max(0, Math.min(width, pad + cell.x - camX + cell.width / 2)), fromY: yOf(placeOf(f, picks[f])) + 3,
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
    function nodeAt(x, y, offscreen) {
        if (!offscreen && (x < 0 || x > width)) return null
        var cell = cols.childAt(x + camX - pad, y)
        if (!cell || !cell.fork) return null
        var ly = y - cell.y - lead, row = Math.floor(ly / (nodeH + gap))
        if (row < 0 || ly - row * (nodeH + gap) > nodeH) return null
        var d = row - above, place = d === 0 ? 0 : d < 0 ? -2 * d - 1 : 2 * d
        if (place >= Math.min(maxShown, cell.fork.r.length)) return null
        return { fork: cell.f, readingIndex: cell.readingAt(place) }
    }

    // The switch at (x, y): { index, on }, or null
    function optionAt(x, y, offscreen) {
        if (!ready || (!offscreen && (x < 0 || x > width))) return null
        for (var i = 0; i < options.length; ++i) {
            var left = optionX(i) - camX
            if (x < left || x > left + optionW) continue
            if (y >= yOf(0) && y <= yOf(0) + nodeH) return { index: i, on: options[i].on }
            if (y >= yOf(1) && y <= yOf(1) + nodeH) return { index: i, on: !options[i].on }
        }
        return null
    }

    // The fork whose word in the sentence is at (x, y), or -1
    function forkAt(x, y) {
        var ly = y - line.y
        if (ly < 0 || ly > line.height) return -1
        var at = line.positionAt(x, ly)
        for (var f = 0; f < spots.length; ++f) {
            if (at < spots[f][0] || at > spots[f][0] + spots[f][1]) continue
            var r = line.positionToRectangle(at)
            if (Math.abs(r.x - x) <= view.textPx && ly >= r.y && ly <= r.y + r.height) return f
        }
        return -1
    }

    FontMetrics { id: fm; font.family: view.family; font.pixelSize: view.textPx }

    Item {   // The window onto the track
    id: lens
    width: view.width
    height: view.lineH
    clip: true
    visible: view.columns.length > 0

    Row {
        id: cols
        x: view.pad - view.camX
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
                function readingAt(i) { return i === view.maxShown - 1 && view.picks[f] >= view.maxShown ? view.picks[f] : view.flipped(f, i) }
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
                Text {   // Its number, the same as after its word in the sentence
                    visible: view.numberOf(cell.fork ? cell.fork.link : -1) !== ""
                    anchors.horizontalCenter: parent.horizontalCenter
                    y: 1
                    text: view.numberOf(cell.fork ? cell.fork.link : -1)
                    color: view.cursor === cell.index ? view.paper : view.mute
                    font.family: view.family; font.pixelSize: 11; font.weight: Font.Bold
                }
                Rectangle {   // The column the arrow keys are on
                    visible: view.cursor === cell.index
                    z: -1
                    x: -6; y: view.lead - 4
                    width: cell.width + 12; height: cell.height - view.lead + 2
                    radius: 12
                    color: view.wash(0.1)
                }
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
                        readonly property bool on: shown && !view.stray && view.picks[cell.f] === readingIndex
                        readonly property bool taken: on && view.linked(cell.f)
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
                        color: taken ? Qt.tint(view.ink, Qt.rgba(view.good.r, view.good.g, view.good.b, 0.2)) : Qt.tint(view.ink, view.wash(0.07))
                        border.width: 1
                        border.color: view.wash(0.1)
                        Accessible.role: Accessible.RadioButton
                        Accessible.name: reading ? (reading.t || "不要这段") + "，" + reading.names.join("、") : ""
                        Accessible.checked: on
                        Accessible.ignored: !shown
                        Accessible.onPressAction: {
                            view.show(cell.f)
                            if (view.interactive && view.pick(cell.f, readingIndex)) view.composed(view.sentence)
                        }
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
                            border.width: 1; border.color: view.wash(0.16)
                            Text { id: tag; anchors.centerIn: parent; text: "×" + cell.places; color: view.mute; font.family: view.family; font.pixelSize: 9 }
                        }
                    }
                }
                // The frame of what would be committed slides between readings: paper color by default, green once picked by hand
                Rectangle {
                    visible: cell.fork !== null && !view.stray   // No frame while the sentence shown is not made of these readings
                    y: cell.slideY
                    width: cell.width; height: view.nodeH; radius: 10
                    color: "transparent"
                    border.width: 1.5
                    border.color: view.linked(cell.f) ? view.good : view.paper
                    Behavior on border.color { ColorAnimation { duration: view.dur(160) } }
                }
            }
        }
    }

    // The chain joins the picked readings from column to column; one stroke along the whole track
    Canvas {
        id: chain
        anchors.fill: parent
        // How far along the track the chain is drawn; it grows toward the last pick
        property real drawn: 0
        property real end: 0
        onDrawnChanged: requestPaint()
        onEndChanged: {
            if (view.calm || end < drawn) { grow.stop(); drawn = end }
            else { grow.to = end; grow.restart() }
        }
        NumberAnimation { id: grow; target: chain; property: "drawn"; duration: view.dur(320); easing.type: Easing.OutCubic }
        onPaint: {
            var c = getContext("2d")
            c.reset()
            c.clearRect(0, 0, width, height)
            c.translate(-view.camX, 0)
            c.strokeStyle = view.good
            c.lineWidth = 3
            c.lineCap = "round"
            c.globalAlpha = 0.75
            c.beginPath()
            c.rect(0, 0, chain.drawn, height)
            c.clip()
            var prev = null, last = 0
            for (var i = 0; i < cellRep.count; ++i) {
                var cell = cellRep.itemAt(i)
                if (!cell || !view.linked(cell.f)) continue
                var left = view.pad + cell.x
                var here = { x0: left, x1: left + cell.width, y: cell.slideY + view.nodeH / 2 }
                last = here.x0
                if (prev) {
                    var mid = (prev.x1 + here.x0) / 2
                    c.beginPath()
                    c.moveTo(prev.x1, prev.y)
                    c.bezierCurveTo(mid, prev.y, mid, here.y, here.x0, here.y)
                    c.stroke()
                }
                prev = here
            }
            if (view.ready && !view.chained) commitNode.y = view.yOf(0)
            if (view.chained && prev) {
                // With switches behind it the button stands on the default row, so a straight sweep through them keeps every default
                var by = view.options.length ? view.yOf(0) + view.nodeH / 2 : prev.y
                var join = function (x1, y1) {
                    var mid = (prev.x1 + x1) / 2
                    c.beginPath()
                    c.moveTo(prev.x1, prev.y)
                    c.bezierCurveTo(mid, prev.y, mid, y1, x1, y1)
                    c.stroke()
                }
                join(view.commitX, by)
                commitNode.y = by - view.nodeH / 2
                last = view.commitX
                prev = { x1: view.commitX + commitNode.width, y: by }
                for (var o = 0; o < view.options.length; ++o) {
                    var chosen = view.set[o]
                    if (chosen !== true && chosen !== false) continue
                    var ox = view.optionX(o)
                    var oy = view.yOf(chosen === view.options[o].on ? 0 : 1) + view.nodeH / 2
                    join(ox, oy)
                    last = ox
                    prev = { x1: ox + view.optionW, y: oy }
                }
                if (view.allSet) {
                    var end = view.optionX(view.options.length - 1) + view.optionW + view.linkW
                    join(end, view.yOf(0) + view.nodeH / 2)
                    last = end
                }
            }
            Qt.callLater(function () { chain.end = last })
        }
    }

    Rectangle {   // End of the chain: commits the sentence without a trip to the footer. The MouseArea below handles it, so a sweep can end here.
        id: commitNode
        objectName: "forkChainCommit"
        x: view.commitX - view.camX
        z: 2
        width: commitText.implicitWidth + 22
        height: view.nodeH
        radius: 10
        color: area.overFirst ? Qt.lighter(view.good, 1.15) : view.good
        opacity: view.ready ? 1 : 0
        visible: opacity > 0.01
        scale: !view.ready ? 0.7 : area.arming && area.overFirst ? 0.95 : 1
        Behavior on opacity { NumberAnimation { duration: view.dur(200) } }
        Behavior on scale { NumberAnimation { duration: view.dur(260); easing.type: Easing.OutBack } }
        Accessible.role: Accessible.Button
        Accessible.name: "上屏"
        Accessible.ignored: !view.ready
        Accessible.onPressAction: if (view.ready) view.commitDefaults()
        Text { id: commitText; anchors.centerIn: parent; text: "上屏"; color: view.ink; font.family: view.family; font.pixelSize: Math.round(view.textPx * 0.75); font.weight: Font.Bold }
    }

    Repeater {   // The switches after the first button
        model: view.ready ? view.options.length : 0
        delegate: Item {
            id: column
            required property int index
            readonly property var option: view.options[index] || ({ kind: "", on: false })
            objectName: "forkOption-" + option.kind
            x: view.optionX(index) - view.camX
            z: 2
            Repeater {
                model: 2
                delegate: Rectangle {
                    id: pill
                    required property int index                  // 0: the default, on the chain's row; 1: the other one
                    readonly property bool value: index === 0 ? column.option.on : !column.option.on
                    readonly property bool taken: view.set[column.index] === value
                    readonly property bool framed: taken || (index === 0 && view.set[column.index] !== !column.option.on)
                    y: view.yOf(index)
                    width: view.optionW; height: view.nodeH; radius: 10
                    color: taken ? Qt.tint(view.ink, Qt.rgba(view.good.r, view.good.g, view.good.b, 0.2)) : Qt.tint(view.ink, view.wash(0.07))
                    border.width: framed ? 1.5 : 1
                    border.color: taken ? view.good : framed ? view.paper : view.wash(0.1)
                    Accessible.role: Accessible.RadioButton
                    Accessible.name: view.labelOf(column.option.kind, value)
                    Accessible.checked: framed
                    Accessible.onPressAction: if (view.choose(column.index, value)) view.composed(view.sentence)
                    Text {
                        anchors.centerIn: parent
                        text: view.labelOf(column.option.kind, pill.value)
                        color: view.paper
                        font.family: view.family; font.pixelSize: Math.round(view.textPx * 0.75)
                    }
                }
            }
        }
    }

    Rectangle {   // After the last switch: commits with what was chosen
        id: finalNode
        objectName: "forkOptionCommit"
        visible: view.allSet
        x: view.options.length ? view.optionX(view.options.length - 1) + view.optionW + view.linkW - view.camX : 0
        y: view.yOf(0)
        z: 2
        width: commitNode.width; height: view.nodeH; radius: 10
        color: area.overFinal ? Qt.lighter(view.good, 1.15) : view.good
        Accessible.role: Accessible.Button
        Accessible.name: "按所选上屏"
        Accessible.onPressAction: view.committed(view.sentence)
        Text { anchors.centerIn: parent; text: "上屏"; color: view.ink; font.family: view.family; font.pixelSize: Math.round(view.textPx * 0.75); font.weight: Font.Bold }
    }

    }

    Rectangle {   // The whole lane under the pointer, framed by a light. Outside the clipped window so the glow is whole at both ends.
        id: laneFrame
        objectName: "forkLaneFrame"
        property real glow: 1
        visible: view.frameStyle !== "off" && view.lane !== null && view.columns.length > 0
        // A lane scrolled partly out of view is framed up to the side of the card
        x: view.lane ? Math.max(-4, view.lane.x + 2) : 0
        width: view.lane ? Math.max(0, Math.min(view.width + 4, view.lane.x + view.lane.width - 2) - x) : 0
        y: view.lead - 4
        height: view.lineH - y
        radius: 12
        color: "transparent"
        border.width: 2
        border.color: Qt.rgba(view.frameInk.r, view.frameInk.g, view.frameInk.b, 0.45 + 0.55 * glow)
        Repeater {   // The halo: wider and fainter rings around the frame
            model: 3
            delegate: Rectangle {
                required property int index
                anchors.fill: parent
                anchors.margins: -2 * (index + 1)
                radius: laneFrame.radius + 2 * (index + 1)
                color: "transparent"
                border.width: 2
                border.color: view.frameInk
                opacity: laneFrame.glow * [0.32, 0.18, 0.08][index]
            }
        }
        readonly property int half: view.dur(view.frameStyle === "slow" ? 1100 : view.frameStyle === "fast" ? 220 : 450)
        SequentialAnimation on glow {   // Steady when chosen, and with reduced motion
            running: laneFrame.visible && !view.calm && view.frameStyle !== "steady"
            loops: Animation.Infinite
            onRunningChanged: if (!running) laneFrame.glow = 1
            NumberAnimation { to: 0.15; duration: laneFrame.half; easing.type: Easing.InOutSine }
            NumberAnimation { to: 1; duration: laneFrame.half; easing.type: Easing.InOutSine }
        }
    }

    Column {   // No difference yet: the reserved room says so instead of staying empty
        objectName: "forkIdle"
        visible: view.reserve && view.choice !== null && view.columns.length === 0 && view.idleText !== ""
        width: view.width
        y: (view.lineH - height) / 2
        spacing: 12
        Row {
            anchors.horizontalCenter: parent.horizontalCenter
            height: 32
            spacing: 4
            Repeater {
                model: 24
                delegate: Rectangle {
                    required property int index
                    readonly property real env: 1 - 0.7 * Math.abs(index - 11.5) / 11.5
                    anchors.verticalCenter: parent.verticalCenter
                    width: 3; radius: 1.5
                    height: 4 + 26 * env * Math.max(0.25, view.level) * (view.calm ? 0.5 : 0.5 + 0.5 * Math.sin(view.clock * (3 + index % 5 * 0.37) + index * 0.9))
                    color: view.paper
                    opacity: 0.5
                }
            }
        }
        Text {
            width: parent.width
            horizontalAlignment: Text.AlignHCenter
            wrapMode: Text.Wrap
            text: view.idleText
            color: view.mute
            font.family: view.family; font.pixelSize: Math.round(view.textPx * 0.75)
        }
    }

    Rectangle {   // Which engines gave the reading pointed at, over its column's number
        id: chip
        objectName: "forkEngines"
        visible: view.interactive && view.named !== null && view.columns.length > 0
        readonly property real middle: {
            var moved = view.camX + cols.width       // Read so the binding follows the track
            var cell = view.named ? view.cellOf(view.named.fork) : null
            return cell && moved >= 0 ? view.pad + cell.x + cell.width / 2 - view.camX : 0
        }
        x: Math.max(0, Math.min(view.width - width, middle - width / 2))
        y: 0; z: 4
        width: chipText.implicitWidth + 12; height: 16; radius: 5
        color: view.ink
        border.width: 1; border.color: view.wash(0.24)
        Text { id: chipText; anchors.centerIn: parent; text: view.named ? view.named.text : ""; color: view.paper; font.family: view.family; font.pixelSize: 10 }
    }

    TextEdit {   // Everything recognized, as one ordinary sentence (a TextEdit only because it can tell where a character is)
        id: line
        y: view.columns.length || view.reserve ? view.lineH + 6 : 0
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

    MouseArea {
        id: area
        function inside(n, x, y) { return x >= n.x && x <= n.x + n.width && y >= n.y && y <= n.y + n.height }
        function onFirst(x, y) { return view.chained && inside(commitNode, x, y) }
        function onFinal(x, y) { return view.allSet && inside(finalNode, x, y) }
        function onCommit(x, y) { return onFirst(x, y) || onFinal(x, y) }
        readonly property bool overFirst: containsMouse && onFirst(mouseX, mouseY)
        readonly property bool overFinal: containsMouse && onFinal(mouseX, mouseY)
        readonly property bool overCommit: overFirst || overFinal
        // What a sweep does at (x, y): picks a reading or sets a switch, and forgets the switches it has gone back past
        function touch(x, y, offscreen) {
            var n = view.nodeAt(x, y, offscreen)
            view.feel(n)
            if (n) view.pick(n.fork, n.readingIndex)
            if (view.options.length === 0) return
            if (onFirst(x, y)) { view.forget(-1); return }
            view.forget(x + view.camX)
            var o = view.optionAt(x, y, offscreen)
            if (o) view.choose(o.index, o.on)
        }
        property bool arming: false              // Pressed on the end button
        anchors.fill: parent
        hoverEnabled: true              // Pointing works during recognition too; only picking waits for the choice card
        preventStealing: true
        cursorShape: panning ? Qt.ClosedHandCursor
            : (view.interactive && (overCommit || view.nodeAt(mouseX, mouseY) || view.optionAt(mouseX, mouseY))) || (view.maxCam > 0 && view.forkAt(mouseX, mouseY) >= 0) ? Qt.PointingHandCursor
            : view.maxCam > 0 && mouseY >= 0 && mouseY < view.lineH ? Qt.OpenHandCursor : Qt.ArrowCursor
        readonly property real edgeW: 48         // A sweep held this close to a side moves the camera
        property real pressX: 0
        property bool dragged: false             // The press has moved, so a press near a side does not scroll by itself
        // A press on the blank part of the track grabs it: dragging moves the columns with the pointer, left or right
        property bool panning: false
        property real panCam: 0                  // camX when the grab started
        onWheel: (e) => {
            if (view.maxCam <= 0) { e.accepted = false; return }
            var px = e.pixelDelta.x !== 0 || e.pixelDelta.y !== 0
            var dx = px ? e.pixelDelta.x : e.angleDelta.x * 0.6, dy = px ? e.pixelDelta.y : e.angleDelta.y * 0.6
            view.look(view.camX - (Math.abs(dx) > Math.abs(dy) ? dx : dy), false)
        }
        Timer {
            interval: 16; repeat: true
            running: area.sweeping && area.dragged && view.maxCam > 0 && !area.onCommit(area.mouseX, area.mouseY) && (area.mouseX < area.edgeW || area.mouseX > view.width - area.edgeW)
            onTriggered: {
                var depth = area.mouseX < area.edgeW ? area.mouseX - area.edgeW : area.mouseX - (view.width - area.edgeW)
                view.moveCam(view.camX + Math.max(-1, Math.min(1, depth / area.edgeW)) * 10, false)
                area.touch(Math.max(0, Math.min(view.width, area.mouseX)), area.mouseY)
            }
        }
        property real lastX: -1                  // Where the pointer was at the last event
        property real lastY: 0
        property bool sweeping: false
        onPressed: (e) => {
            arming = onCommit(e.x, e.y)
            if (arming) {
                // A sweep may start on the first button and go on into the switches
                if (onFirst(e.x, e.y) && view.options.length) { sweeping = true; dragged = false; pressX = e.x; lastX = e.x; lastY = e.y }
                return
            }
            pressX = e.x; lastX = e.x; lastY = e.y; dragged = false
            var f = view.forkAt(e.x, e.y)
            if (f >= 0) { view.hold(); view.follow = false; view.show(f); return }
            var n = view.nodeAt(e.x, e.y)
            view.feel(n)
            sweeping = view.interactive && (n !== null || view.optionAt(e.x, e.y) !== null)
            if (!sweeping) {
                panning = view.maxCam > 0 && e.y < view.lineH
                panCam = view.camX
                return
            }
            touch(e.x, e.y)
            view.composed(view.sentence)          // At once, so the countdown stops while the sweep goes on
        }
        onEntered: if (!pressed) lastX = mouseX
        onExited: { view.hoverLink = -1; if (!pressed) { lastX = -1; view.underReading = ""; view.pointed = null } }
        onPositionChanged: (e) => {
            var fromX = lastX < 0 ? e.x : lastX, fromY = lastX < 0 ? e.y : lastY, fromCam = view.camX
            lastX = e.x; lastY = e.y
            if (pressed && Math.abs(e.x - pressX) > 12) dragged = true
            if (panning) {
                if (dragged || Math.abs(e.x - pressX) > 4) view.look(panCam - (e.x - pressX), false)
                view.feel(null)
                view.hoverLink = -1
                return
            }
            // A press that has not moved yet is a click: the columns hold still under it
            if (!arming && (!pressed || dragged) && e.y < view.lineH) view.drag(e.x, e.x - fromX)
            var under = view.nodeAt(e.x, e.y)
            var word = under ? -1 : view.forkAt(e.x, e.y)
            view.hoverLink = under ? view.forks[under.fork].link : word >= 0 ? view.forks[word].link : -1
            if (!sweeping) { view.feel(under); return }
            // Sample along the movement so a fast sweep cannot jump over a fork
            var dx = e.x + view.camX - fromX - fromCam, dy = e.y - fromY      // Measured on the track, so a column the camera carried past counts too
            var steps = Math.ceil(Math.hypot(dx, dy) / 6)
            for (var i = 1; i <= steps; ++i) {
                touch(fromX + fromCam + dx * i / steps - view.camX, fromY + dy * i / steps, true)
            }
        }
        onReleased: (e) => {
            var commit = (arming || sweeping) && onCommit(e.x, e.y), first = onFirst(e.x, e.y), swept = sweeping
            arming = false; panning = false
            if (commit && first) view.commitDefaults()
            else if (commit) view.committed(view.sentence)
            else if (swept) {
                var n = dragged ? null : view.nodeAt(e.x, e.y)     // A plain click, not a sweep
                if (n) view.pickHomophones(n.fork, n.readingIndex)
                view.composed(view.sentence)
                // Only a sweep carries the camera on to the end button; after a click the columns stay where they are
                if (view.chained && dragged) view.moveCam(view.maxCam, true)
            }
            sweeping = false                     // Last, so a click that completes the chain does not glide it away either
        }
        onCanceled: { arming = false; sweeping = false; panning = false }
    }

    component Edge: Item {   // Columns out of view on one side: a fade, their number, and a click to page over to them
        id: edge
        property bool before: false
        readonly property int count: view.hiddenColumns(before)
        visible: count > 0
        width: view.hintW
        height: view.lineH
        x: before ? 0 : view.width - width
        Rectangle {
            anchors.fill: parent
            gradient: Gradient {
                orientation: Gradient.Horizontal
                GradientStop { position: edge.before ? 1 : 0; color: Qt.rgba(view.ink.r, view.ink.g, view.ink.b, 0) }
                GradientStop { position: edge.before ? 0 : 1; color: view.ink }
            }
        }
        Rectangle {
            x: edge.before ? 0 : edge.width - width
            y: view.yOf(0) + (view.nodeH - height) / 2
            width: more.implicitWidth + 16
            height: 24
            radius: 12
            color: Qt.tint(view.ink, view.wash(pageArea.containsMouse ? 0.2 : 0.12))
            Accessible.role: Accessible.Button
            Accessible.name: (edge.before ? "左边" : "右边") + more.text
            Accessible.onPressAction: pageArea.page()
            Text { id: more; anchors.centerIn: parent; text: "还有 " + edge.count + " 处"; color: view.paper; font.family: view.family; font.pixelSize: 11; font.features: { "tnum": 1 } }
            MouseArea {
                id: pageArea
                anchors.fill: parent
                hoverEnabled: true
                cursorShape: Qt.PointingHandCursor
                function page() { view.look(view.camX + (edge.before ? -1 : 1) * (view.width - 2 * view.hintW), true) }
                onClicked: page()
                onWheel: (e) => e.accepted = false
            }
        }
    }
    Edge { objectName: "forkMoreBefore"; before: true }
    Edge { objectName: "forkMoreAfter" }
}
